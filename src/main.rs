use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand, ValueEnum};
use podcast_editor::{
    audio::{Track, processed},
    breath::{BreathPreset, analyze_track},
    edit::{stamp, time_span},
    mix_script::{compile_file, render_file_to_wav},
};
use std::{fs::File, io::BufWriter, path::PathBuf};

#[derive(Clone, Copy, ValueEnum)]
enum PresetArg {
    /// 句间留 0.35s，段落留 0.65s，长段转场留 0.90s（推荐默认）
    Natural,
    /// 句间留 0.45s，段落留 0.80s，长段转场留 1.10s（慢节奏/故事播客）
    Relaxed,
    /// 句间留 0.24s，段落留 0.48s，长段转场留 0.68s（高信息密度口播）
    Compact,
}

impl From<PresetArg> for BreathPreset {
    fn from(value: PresetArg) -> Self {
        match value {
            PresetArg::Natural => BreathPreset::Natural,
            PresetArg::Relaxed => BreathPreset::Relaxed,
            PresetArg::Compact => BreathPreset::Compact,
        }
    }
}

#[derive(Parser)]
#[command(
    version,
    about = "声剪 · 播客剪辑编辑器",
    after_help = "双击或不带参数运行即可打开桌面编辑器。"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// 查看完整音轨的时长、采样率、声道数和帧数
    Info { input: PathBuf },
    /// 删除原时间轴上的所有剪辑标记并导出 WAV
    Cut {
        input: PathBuf,
        /// 原音轨上的 开始~结束，可重复传入
        #[arg(long = "cut", required = true, value_name = "START~END")]
        marks: Vec<String>,
        /// 输出文件名，以 .wav 结尾
        #[arg(short, long)]
        output: PathBuf,
        /// 允许替换已有的输出文件
        #[arg(long)]
        overwrite: bool,
    },
    /// 智能检测并剪除冗余气口与长停顿，按停顿层级保留自然呼吸感并导出 WAV
    SmartCut {
        input: PathBuf,
        /// 节奏预设：natural（自然呼吸）、relaxed（舒缓叙事）、compact（紧凑干练）
        #[arg(long, value_enum, default_value_t = PresetArg::Natural)]
        preset: PresetArg,
        /// 触发剪辑的最小停顿时长（秒），短于该值不剪
        #[arg(long)]
        min_pause: Option<f64>,
        /// 普通句间气口的目标留白（秒）
        #[arg(long)]
        keep_breath: Option<f64>,
        /// 段落停顿的目标留白（秒）
        #[arg(long)]
        keep_paragraph: Option<f64>,
        /// 长段/章节转场停顿的目标留白（秒）
        #[arg(long)]
        keep_section: Option<f64>,
        /// 接缝余弦交叉淡化时长（毫秒），设为 0 则直接硬切
        #[arg(long)]
        crossfade_ms: Option<u32>,
        /// 导出逐段剪辑清单（文本表格）
        #[arg(long)]
        report: Option<PathBuf>,
        /// 仅分析并输出统计，不写入音频文件
        #[arg(long)]
        dry_run: bool,
        /// 输出文件名，以 .wav 结尾（非 --dry-run 时必填）
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// 允许替换已有的输出文件
        #[arg(long)]
        overwrite: bool,
    },
    /// 校验并预览多轨配乐编排清单（.mix.json），输出静音吸附与成片时间轴摘要
    MixPlan {
        /// 编排 JSON 文件路径
        script: PathBuf,
    },
    /// 按多轨配乐编排清单（.mix.json）自动切开口播、铺底渐强淡出并导出 WAV
    Mix {
        /// 编排 JSON 文件路径
        script: PathBuf,
        /// 输出文件名，以 .wav 结尾
        #[arg(short, long)]
        output: PathBuf,
        /// 允许替换已有的输出文件
        #[arg(long)]
        overwrite: bool,
    },
}

fn run(command: Command) -> Result<()> {
    match command {
        Command::Info { input } => {
            let track = Track::open(&input)?;
            println!(
                "{}  |  {} Hz  |  {} 声道  |  {} 帧",
                stamp(track.frames, track.rate),
                track.rate,
                track.channels,
                track.frames
            );
        }
        Command::Cut {
            input,
            marks,
            output,
            overwrite,
        } => {
            let track = Track::open(&input)?;
            let spans = marks
                .iter()
                .map(|arg| {
                    let (start, end) = arg
                        .split_once('~')
                        .context("剪辑标记需要用 ~ 分隔开始和结束时间")?;
                    time_span(start, end, track.rate, track.frames)
                        .with_context(|| format!("无效标记 {arg}"))
                })
                .collect::<Result<Vec<_>>>()?;
            let plan = processed(track.frames, &spans)?;
            track.export(&plan, &output, overwrite)?;
            println!(
                "已处理 {} 个标记，剪去 {}，保留 {}（{} 帧）\n{}",
                spans.len(),
                stamp(track.frames - plan.frames, track.rate),
                stamp(plan.frames, track.rate),
                plan.frames,
                output.display()
            );
        }
        Command::SmartCut {
            input,
            preset,
            min_pause,
            keep_breath,
            keep_paragraph,
            keep_section,
            crossfade_ms,
            report,
            dry_run,
            output,
            overwrite,
        } => {
            ensure!(dry_run || output.is_some(), "请通过 -o/--output 指定输出 WAV 路径，或使用 --dry-run 仅预览分析结果");
            let preset: BreathPreset = preset.into();
            let mut cfg = preset.config();
            if let Some(v) = min_pause {
                cfg.min_pause_s = v;
            }
            if let Some(v) = keep_breath {
                cfg.keep_breath_s = v;
            }
            if let Some(v) = keep_paragraph {
                cfg.keep_paragraph_s = v;
            }
            if let Some(v) = keep_section {
                cfg.keep_section_s = v;
            }
            if let Some(v) = crossfade_ms {
                cfg.crossfade_ms = v;
            }
            cfg.validate()?;

            let track = Track::open(&input)?;
            let analysis = analyze_track(&track, &cfg)?;
            let stats = &analysis.stats;
            println!(
                "智能剪气口 [{} | {}]\n原始时长: {}  |  剪后时长: {}  |  节省: {} (-{:.1}%)\n共 {} 处剪辑（普通气口 {}、段落停顿 {}、长段转场 {}、首尾 {}），过滤停顿杂音 {} 处",
                preset.label(),
                preset.cli_name(),
                stamp(stats.total_frames, track.rate),
                stamp(stats.kept_frames(), track.rate),
                stamp(stats.removed_frames, track.rate),
                stats.saved_percent(),
                analysis.cuts.len(),
                stats.breath_cuts,
                stats.paragraph_cuts,
                stats.section_cuts,
                stats.lead_trail_cuts,
                stats.rejected_noise_islands,
            );

            if let Some(report_path) = &report {
                let file = File::create(report_path)
                    .with_context(|| format!("无法创建清单文件 {}", report_path.display()))?;
                analysis.write_report(
                    BufWriter::new(file),
                    &input.display().to_string(),
                    preset.label(),
                    &cfg,
                )?;
                println!("清单已写入: {}", report_path.display());
            }

            if !dry_run
                && let Some(output) = output
            {
                let marks = analysis.marks();
                let plan = if marks.is_empty() {
                    track.original()
                } else {
                    processed(track.frames, &marks)?
                };
                track.export_with_crossfade(&plan, &output, overwrite, cfg.crossfade_ms)?;
                println!(
                    "已导出 WAV（{} 帧，接缝淡化 {} ms）: {}",
                    plan.frames,
                    cfg.crossfade_ms,
                    output.display()
                );
            }
        }
        Command::MixPlan { script } => {
            let compiled = compile_file(&script)?;
            print!("{}", compiled.report.format_text());
        }
        Command::Mix {
            script,
            output,
            overwrite,
        } => {
            let report = render_file_to_wav(&script, &output, overwrite)?;
            print!("{}", report.format_text());
            println!("\n已导出多轨混音 WAV: {}", output.display());
        }
    }
    Ok(())
}

fn main() -> std::process::ExitCode {
    let Some(command) = Cli::parse().command else {
        // Explorer creates a console for this binary. Release it before opening the GUI.
        #[cfg(windows)]
        unsafe {
            windows_sys::Win32::System::Console::FreeConsole();
        }
        return podcast_editor::run_studio(None);
    };
    match run(command) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("错误：{error:#}");
            std::process::ExitCode::FAILURE
        }
    }
}
