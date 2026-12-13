use crate::{
    edit::{Plan, Span, stamp, time_frame, time_span},
    studio::multitrack::{
        asset::{AudioAsset, FRAME_BYTES, PROJECT_RATE},
        mixer::{MixPlan, export_mix},
        model::{Clip, FadeCurve, MAX_GAIN, Project, TrackLane, VolumePoint},
    },
};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{
    collections::HashMap,
    fmt::Write as _,
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Debug, Clone, Deserialize)]
pub struct MixScript {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub options: MixOptions,
    pub voice: VoiceSpec,
    #[serde(default)]
    pub bgm_sections: Vec<BgmSection>,
    #[serde(default)]
    pub direct_inserts: Vec<DirectInsert>,
}

fn default_version() -> u32 {
    1
}

#[derive(Debug, Clone, Deserialize)]
pub struct MixOptions {
    /// Search window (+/- ms) around each split point to snap to the quietest silence valley.
    #[serde(default = "default_snap_silence_ms")]
    pub snap_silence_ms: u32,
    /// Micro fade-in/out (ms) on cut voice edges to prevent clicks.
    #[serde(default = "default_voice_crossfade_ms")]
    pub voice_crossfade_ms: u32,
    /// Crossfade duration (seconds) when two BGM sections are adjacent/connected.
    #[serde(default = "default_bgm_crossfade_s")]
    pub bgm_crossfade_s: f64,
}

impl Default for MixOptions {
    fn default() -> Self {
        Self {
            snap_silence_ms: default_snap_silence_ms(),
            voice_crossfade_ms: default_voice_crossfade_ms(),
            bgm_crossfade_s: default_bgm_crossfade_s(),
        }
    }
}

fn default_snap_silence_ms() -> u32 {
    400
}
fn default_voice_crossfade_ms() -> u32 {
    15
}
fn default_bgm_crossfade_s() -> f64 {
    2.0
}

#[derive(Debug, Clone, Deserialize)]
pub struct VoiceSpec {
    pub file: String,
    #[serde(default = "default_one")]
    pub volume: f32,
    #[serde(default)]
    pub cuts: Vec<VoiceCut>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct VoiceCut {
    pub start: String,
    pub end: String,
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CurveKind {
    #[default]
    Smooth,
    Linear,
}

impl From<CurveKind> for FadeCurve {
    fn from(value: CurveKind) -> Self {
        match value {
            CurveKind::Smooth => FadeCurve::Smooth,
            CurveKind::Linear => FadeCurve::Linear,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwellEndMode {
    FadeOut,
    ReturnBgm,
}

#[derive(Debug, Clone, Deserialize)]
pub struct BgmSection {
    #[serde(default)]
    pub id: Option<String>,
    /// Start position in original voice audio.
    pub start: String,
    /// End position in original voice audio.
    pub end: String,
    /// Music file path (relative to .mix.json or absolute).
    pub music: String,
    /// Optional explicit start offset in music file. When omitted and a swell specifies
    /// `music_start`, the BGM start is automatically reverse-anchored from the swell!
    #[serde(default)]
    pub music_start: Option<String>,
    #[serde(default = "default_bgm_vol")]
    pub volume: f32,
    #[serde(default = "default_bgm_fade_in")]
    pub fade_in: f64,
    #[serde(default = "default_bgm_fade_out")]
    pub fade_out: f64,
    #[serde(default)]
    pub curve: CurveKind,
    #[serde(default)]
    pub note: Option<String>,
    /// Nested `<插乐>` points inside `<BGM插乐> ... </BGM插乐>` that smoothly swell up
    /// from the BGM volume to showcase volume and fade out or return to BGM.
    #[serde(default)]
    pub swells: Vec<BgmSwell>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct BgmSwell {
    #[serde(default)]
    pub id: Option<String>,
    /// Split point in original voice audio where voice opens up and music swells.
    pub at: String,
    #[serde(default)]
    pub music_start: Option<String>,
    #[serde(default)]
    pub music_end: Option<String>,
    /// Showcase duration in seconds when `music_end` is not provided.
    #[serde(default)]
    pub duration: Option<f64>,
    #[serde(default = "default_one")]
    pub volume: f32,
    #[serde(default = "default_swell_in")]
    pub swell_in: f64,
    #[serde(default = "default_swell_fade_out")]
    pub fade_out: f64,
    #[serde(default)]
    pub end_mode: Option<SwellEndMode>,
    /// Optional seconds of the fade-out tail that overlap under the resuming voice.
    #[serde(default)]
    pub tail_under_voice: f64,
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DirectInsert {
    #[serde(default)]
    pub id: Option<String>,
    /// Split point in original voice audio.
    pub at: String,
    pub music: String,
    #[serde(default)]
    pub music_start: Option<String>,
    #[serde(default)]
    pub music_end: Option<String>,
    #[serde(default)]
    pub duration: Option<f64>,
    #[serde(default = "default_one")]
    pub volume: f32,
    #[serde(default = "default_direct_fade_in")]
    pub fade_in: f64,
    #[serde(default = "default_swell_fade_out")]
    pub fade_out: f64,
    #[serde(default)]
    pub tail_under_voice: f64,
    #[serde(default)]
    pub curve: CurveKind,
    #[serde(default)]
    pub note: Option<String>,
}

fn default_one() -> f32 {
    1.0
}
fn default_bgm_vol() -> f32 {
    0.20
}
fn default_bgm_fade_in() -> f64 {
    2.0
}
fn default_bgm_fade_out() -> f64 {
    2.5
}
fn default_swell_in() -> f64 {
    2.0
}
fn default_swell_fade_out() -> f64 {
    3.0
}
fn default_direct_fade_in() -> f64 {
    1.5
}

#[derive(Debug, Clone)]
pub struct SplitSummary {
    pub label: String,
    pub orig_at: u64,
    pub snapped_at: u64,
    pub timeline_start: u64,
    pub gap_frames: u64,
    pub note: Option<String>,
}

#[derive(Debug, Clone)]
pub struct BgmSummary {
    pub label: String,
    pub music_name: String,
    pub track_name: String,
    pub timeline_start: u64,
    pub timeline_end: u64,
    pub bgm_volume: f32,
    pub crossfaded_from_prev: bool,
    pub swell_count: usize,
}

#[derive(Debug, Clone)]
pub struct MixReport {
    pub voice_name: String,
    pub voice_orig_frames: u64,
    pub voice_cut_frames: u64,
    pub final_frames: u64,
    pub splits: Vec<SplitSummary>,
    pub bgms: Vec<BgmSummary>,
    pub direct_count: usize,
    pub warnings: Vec<String>,
}

impl MixReport {
    pub fn format_text(&self) -> String {
        let mut s = String::new();
        let _ = writeln!(s, "=== 声剪多轨配乐编排计划 ===");
        let _ = writeln!(
            s,
            "口播原轨: {}  |  原时长: {}  |  剪后口播: {}  |  成片总时长: {}",
            self.voice_name,
            stamp(self.voice_orig_frames, PROJECT_RATE),
            stamp(self.voice_cut_frames, PROJECT_RATE),
            stamp(self.final_frames, PROJECT_RATE),
        );
        if !self.splits.is_empty() {
            let _ = writeln!(s, "\n[口播切开与插乐点] 共 {} 处:", self.splits.len());
            for (i, sp) in self.splits.iter().enumerate() {
                let delta_ms = (sp.snapped_at as i64 - sp.orig_at as i64) * 1000
                    / i64::from(PROJECT_RATE);
                let snap_str = if delta_ms == 0 {
                    "未偏移".to_owned()
                } else {
                    format!("静音吸附 {delta_ms:+}ms")
                };
                let note = sp
                    .note
                    .as_deref()
                    .map(|n| format!("  // {n}"))
                    .unwrap_or_default();
                let _ = writeln!(
                    s,
                    "  {}. {}  原 {} → {} ({})  → 成片 {} 空出 {}{}",
                    i + 1,
                    sp.label,
                    stamp(sp.orig_at, PROJECT_RATE),
                    stamp(sp.snapped_at, PROJECT_RATE),
                    snap_str,
                    stamp(sp.timeline_start, PROJECT_RATE),
                    stamp(sp.gap_frames, PROJECT_RATE),
                    note,
                );
            }
        }
        if !self.bgms.is_empty() {
            let _ = writeln!(s, "\n[BGM 配乐段落] 共 {} 段:", self.bgms.len());
            for (i, b) in self.bgms.iter().enumerate() {
                let xfade = if b.crossfaded_from_prev {
                    "  [与上段平滑交叉切换]"
                } else {
                    ""
                };
                let _ = writeln!(
                    s,
                    "  {}. {} ({})  轨: {}  成片 {} ~ {}  底噪音量 {:.0}%  内含拔高 {} 次{}",
                    i + 1,
                    b.label,
                    b.music_name,
                    b.track_name,
                    stamp(b.timeline_start, PROJECT_RATE),
                    stamp(b.timeline_end, PROJECT_RATE),
                    b.bgm_volume * 100.0,
                    b.swell_count,
                    xfade,
                );
            }
        }
        if self.direct_count > 0 {
            let _ = writeln!(s, "\n[独立直接插乐] 共 {} 段", self.direct_count);
        }
        if !self.warnings.is_empty() {
            let _ = writeln!(s, "\n[提示 / 警告]");
            for w in &self.warnings {
                let _ = writeln!(s, "  - {w}");
            }
        }
        s
    }
}

pub struct CompiledMix {
    pub project: Project,
    pub report: MixReport,
}

pub fn is_mix_script_path(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("json"))
}

pub fn load_script(path: &Path) -> Result<MixScript> {
    let raw = fs::read_to_string(path)
        .with_context(|| format!("无法读取编排文件 {}", path.display()))?;
    let script: MixScript = serde_json::from_str(&raw)
        .with_context(|| format!("解析编排 JSON 失败: {}", path.display()))?;
    ensure!(script.version == 1, "不支持的编排文件版本 {}", script.version);
    Ok(script)
}

pub fn compile_file(path: &Path) -> Result<CompiledMix> {
    let script = load_script(path)?;
    let base_dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    compile_script(&script, base_dir)
}

pub fn render_file_to_wav(script_path: &Path, output: &Path, overwrite: bool) -> Result<MixReport> {
    let compiled = compile_file(script_path)?;
    let total = compiled.project.total_frames();
    let plan = MixPlan::build(&compiled.project, 0, total)?;
    export_mix(plan, output, overwrite)?;
    Ok(compiled.report)
}

fn resolve_path(base_dir: &Path, raw: &str) -> PathBuf {
    let p = PathBuf::from(raw);
    if p.is_absolute() {
        p
    } else {
        base_dir.join(p)
    }
}

fn secs_to_frames(secs: f64) -> u64 {
    if !secs.is_finite() || secs <= 0.0 {
        0
    } else {
        (secs * f64::from(PROJECT_RATE)).round() as u64
    }
}

fn ms_to_frames(ms: u32) -> u64 {
    (u64::from(ms) * u64::from(PROJECT_RATE) + 500) / 1000
}

/// Scans `[target - radius .. target + radius]` clamped to `bounds` on `asset`
/// and returns the center frame of the quietest 10ms RMS window.
pub(crate) fn snap_to_silence_valley(
    asset: &AudioAsset,
    target: u64,
    radius_frames: u64,
    bounds: Span,
) -> Result<u64> {
    if radius_frames == 0 || bounds.is_empty() {
        return Ok(target.clamp(bounds.start, bounds.end));
    }
    let win_len: usize = (PROJECT_RATE as usize) / 100; // 10 ms = 480 frames
    let hop: usize = win_len / 2; // 5 ms = 240 frames
    let scan_start = target.saturating_sub(radius_frames).max(bounds.start);
    let scan_end = target.saturating_add(radius_frames).min(bounds.end).min(asset.frames);
    if scan_end <= scan_start + win_len as u64 {
        return Ok(target.clamp(bounds.start, bounds.end));
    }
    let total_frames = (scan_end - scan_start) as usize;
    let mut reader = asset.open_pcm_reader(scan_start)?;
    let mut buf = vec![0u8; total_frames * FRAME_BYTES as usize];
    reader.read_exact(&mut buf)?;

    let mut energies = Vec::with_capacity(total_frames);
    for frame in buf.chunks_exact(4) {
        let l = f32::from(i16::from_le_bytes([frame[0], frame[1]])) / 32768.0;
        let r = f32::from(i16::from_le_bytes([frame[2], frame[3]])) / 32768.0;
        energies.push(0.5 * (l * l + r * r));
    }

    let mut best_frame = target.clamp(scan_start, scan_end);
    let mut best_score = f64::INFINITY;
    let mut off = 0usize;
    while off + win_len <= total_frames {
        let mean_sq: f64 = energies[off..off + win_len]
            .iter()
            .map(|&e| f64::from(e))
            .sum::<f64>()
            / win_len as f64;
        let rms = mean_sq.sqrt();
        let center = scan_start + (off + win_len / 2) as u64;
        // Tiny distance tie-breaker so among equally silent frames we stay close to target.
        let dist_frac = center.abs_diff(target) as f64 / radius_frames.max(1) as f64;
        let score = rms + dist_frac * 1e-4;
        if score < best_score {
            best_score = score;
            best_frame = center;
        }
        off += hop;
    }
    Ok(best_frame)
}

#[derive(Clone, Debug)]
struct SplitEvent {
    label: String,
    orig_at: u64,
    snapped_at: u64,
    kept_at: u64,
    gap_frames: u64,
    note: Option<String>,
}

struct AssetCache {
    by_path: HashMap<PathBuf, Arc<AudioAsset>>,
}

impl AssetCache {
    fn new() -> Self {
        Self {
            by_path: HashMap::new(),
        }
    }

    fn load(&mut self, project: &mut Project, path: &Path) -> Result<Arc<AudioAsset>> {
        let key = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        if let Some(existing) = self.by_path.get(&key) {
            return Ok(existing.clone());
        }
        let id = project.alloc_id();
        let asset = Arc::new(AudioAsset::open(id, path)?);
        project.assets.insert(id, asset.clone());
        self.by_path.insert(key, asset.clone());
        Ok(asset)
    }
}

fn orig_to_kept(keep: &[Span], orig: u64) -> u64 {
    let mut acc = 0u64;
    for sp in keep {
        if orig <= sp.start {
            return acc;
        }
        if orig < sp.end {
            return acc + (orig - sp.start);
        }
        acc += sp.end - sp.start;
    }
    acc
}

fn enclosing_kept_span(keep: &[Span], orig: u64) -> Span {
    for sp in keep {
        if orig >= sp.start && orig <= sp.end {
            return sp.clone();
        }
    }
    // Nearest span fallback
    keep.iter()
        .min_by_key(|sp| {
            if orig < sp.start {
                sp.start - orig
            } else {
                orig.saturating_sub(sp.end)
            }
        })
        .cloned()
        .unwrap_or(0..0)
}

fn parse_music_span(
    asset: &AudioAsset,
    start_str: Option<&str>,
    end_str: Option<&str>,
    duration_s: Option<f64>,
    context_label: &str,
) -> Result<(Option<u64>, u64)> {
    let parsed_start = match start_str {
        Some(s) => Some(
            time_frame(s, PROJECT_RATE, asset.frames)
                .with_context(|| format!("{context_label}: 无效的 music_start '{s}'"))?,
        ),
        None => None,
    };
    let duration = if let Some(e) = end_str {
        let start = parsed_start.unwrap_or(0);
        let end = time_frame(e, PROJECT_RATE, asset.frames)
            .with_context(|| format!("{context_label}: 无效的 music_end '{e}'"))?;
        ensure!(end > start, "{context_label}: music_end 必须晚于 music_start");
        end - start
    } else if let Some(dur) = duration_s {
        let d = secs_to_frames(dur);
        ensure!(d > 0, "{context_label}: duration 必须大于 0");
        let start = parsed_start.unwrap_or(0);
        d.min(asset.frames.saturating_sub(start))
    } else {
        let start = parsed_start.unwrap_or(0);
        asset.frames.saturating_sub(start)
    };
    ensure!(duration > 0, "{context_label}: 音频片段时长为 0");
    Ok((parsed_start, duration))
}

pub fn compile_script(script: &MixScript, base_dir: &Path) -> Result<CompiledMix> {
    let mut project = Project::new();
    project.tracks.clear();

    let voice_track_id = project.alloc_id();
    let bgm_track_a = project.alloc_id();
    let bgm_track_b = project.alloc_id();
    project.tracks.push(TrackLane::new(voice_track_id, "人声轨", 0));
    project.tracks.push(TrackLane::new(bgm_track_a, "配乐轨 1", 1));
    project.tracks.push(TrackLane::new(bgm_track_b, "配乐轨 2", 2));
    project.active_track = voice_track_id;

    let mut cache = AssetCache::new();
    let voice_path = resolve_path(base_dir, &script.voice.file);
    let voice_asset = cache
        .load(&mut project, &voice_path)
        .with_context(|| format!("无法导入口播音频 {}", voice_path.display()))?;

    let mut warnings = Vec::new();

    // 1. Apply optional voice cuts
    let mut cut_spans = Vec::new();
    for cut in &script.voice.cuts {
        let sp = time_span(&cut.start, &cut.end, PROJECT_RATE, voice_asset.frames)
            .with_context(|| format!("口播剪辑区间无效: {} ~ {}", cut.start, cut.end))?;
        cut_spans.push(sp);
    }
    let voice_plan = if cut_spans.is_empty() {
        Plan {
            keep: vec![0..voice_asset.frames],
            frames: voice_asset.frames,
        }
    } else {
        Plan::from_marks(voice_asset.frames, &cut_spans)?
    };
    ensure!(voice_plan.frames > 0, "口播剪辑后没有剩余音频");

    let snap_radius = ms_to_frames(script.options.snap_silence_ms);
    let voice_xfade = ms_to_frames(script.options.voice_crossfade_ms);

    // 2. Load music assets & parse all split events (nested swells + direct inserts)
    let mut bgm_assets: Vec<Arc<AudioAsset>> = Vec::with_capacity(script.bgm_sections.len());
    let mut split_events: Vec<SplitEvent> = Vec::new();

    struct ParsedSwell {
        sec_idx: usize,
        kept_at: u64,
        music_start: Option<u64>,
        showcase_frames: u64,
        volume: f32,
        swell_in: u64,
        fade_out: u64,
        end_mode: SwellEndMode,
        label: String,
    }
    let mut parsed_swells: Vec<ParsedSwell> = Vec::new();

    for (sec_idx, sec) in script.bgm_sections.iter().enumerate() {
        let sec_label = sec
            .id
            .clone()
            .unwrap_or_else(|| format!("BGM#{}", sec_idx + 1));
        let mpath = resolve_path(base_dir, &sec.music);
        let masset = cache
            .load(&mut project, &mpath)
            .with_context(|| format!("{sec_label}: 无法导入配乐 {}", mpath.display()))?;
        let sec_start_orig = time_frame(&sec.start, PROJECT_RATE, voice_asset.frames)
            .with_context(|| format!("{sec_label}: 无效的 start '{}'", sec.start))?;
        let sec_end_orig = time_frame(&sec.end, PROJECT_RATE, voice_asset.frames)
            .with_context(|| format!("{sec_label}: 无效的 end '{}'", sec.end))?;
        ensure!(
            sec_end_orig >= sec_start_orig,
            "{sec_label}: end 不能早于 start"
        );

        for (swell_idx, sw) in sec.swells.iter().enumerate() {
            let sw_label = sw
                .id
                .clone()
                .unwrap_or_else(|| format!("{sec_label}/拔高#{}", swell_idx + 1));
            let orig_at = time_frame(&sw.at, PROJECT_RATE, voice_asset.frames)
                .with_context(|| format!("{sw_label}: 无效的 at '{}'", sw.at))?;
            ensure!(
                orig_at >= sec_start_orig && orig_at <= sec_end_orig,
                "{sw_label}: 拔高时间 {} 必须落在所属 BGM 段落 {} ~ {} 内",
                sw.at,
                sec.start,
                sec.end
            );
            let bounds = enclosing_kept_span(&voice_plan.keep, orig_at);
            let snapped_at = snap_to_silence_valley(&voice_asset, orig_at, snap_radius, bounds)?;
            let kept_at = orig_to_kept(&voice_plan.keep, snapped_at);

            let (m_start, showcase_frames) = parse_music_span(
                &masset,
                sw.music_start.as_deref(),
                sw.music_end.as_deref(),
                sw.duration,
                &sw_label,
            )?;
            let tail = secs_to_frames(sw.tail_under_voice).min(showcase_frames / 2);
            let gap_frames = showcase_frames.saturating_sub(tail);
            let remaining_speech_after = sec_end_orig.saturating_sub(snapped_at);
            let end_mode = sw.end_mode.unwrap_or_else(|| {
                if remaining_speech_after <= u64::from(PROJECT_RATE) / 2
                    && swell_idx + 1 == sec.swells.len()
                {
                    SwellEndMode::FadeOut
                } else {
                    SwellEndMode::ReturnBgm
                }
            });

            split_events.push(SplitEvent {
                label: sw_label.clone(),
                orig_at,
                snapped_at,
                kept_at,
                gap_frames,
                note: sw.note.clone(),
            });
            parsed_swells.push(ParsedSwell {
                sec_idx,
                kept_at,
                music_start: m_start,
                showcase_frames,
                volume: sw.volume.clamp(0.0, MAX_GAIN),
                swell_in: secs_to_frames(sw.swell_in),
                fade_out: secs_to_frames(sw.fade_out),
                end_mode,
                label: sw_label,
            });
        }
        bgm_assets.push(masset);
    }

    struct ParsedDirect {
        asset: Arc<AudioAsset>,
        kept_at: u64,
        music_start: u64,
        showcase_frames: u64,
        volume: f32,
        fade_in: u64,
        fade_out: u64,
        curve: FadeCurve,
        label: String,
    }
    let mut parsed_directs: Vec<ParsedDirect> = Vec::new();
    for (idx, ins) in script.direct_inserts.iter().enumerate() {
        let label = ins
            .id
            .clone()
            .unwrap_or_else(|| format!("直接插乐#{}", idx + 1));
        let mpath = resolve_path(base_dir, &ins.music);
        let masset = cache
            .load(&mut project, &mpath)
            .with_context(|| format!("{label}: 无法导入音频 {}", mpath.display()))?;
        let orig_at = time_frame(&ins.at, PROJECT_RATE, voice_asset.frames)
            .with_context(|| format!("{label}: 无效的 at '{}'", ins.at))?;
        let bounds = enclosing_kept_span(&voice_plan.keep, orig_at);
        let snapped_at = snap_to_silence_valley(&voice_asset, orig_at, snap_radius, bounds)?;
        let kept_at = orig_to_kept(&voice_plan.keep, snapped_at);
        let (m_start, showcase_frames) = parse_music_span(
            &masset,
            ins.music_start.as_deref(),
            ins.music_end.as_deref(),
            ins.duration,
            &label,
        )?;
        let tail = secs_to_frames(ins.tail_under_voice).min(showcase_frames / 2);
        let gap_frames = showcase_frames.saturating_sub(tail);
        split_events.push(SplitEvent {
            label: label.clone(),
            orig_at,
            snapped_at,
            kept_at,
            gap_frames,
            note: ins.note.clone(),
        });
        parsed_directs.push(ParsedDirect {
            asset: masset,
            kept_at,
            music_start: m_start.unwrap_or(0),
            showcase_frames,
            volume: ins.volume.clamp(0.0, MAX_GAIN),
            fade_in: secs_to_frames(ins.fade_in),
            fade_out: secs_to_frames(ins.fade_out),
            curve: ins.curve.into(),
            label,
        });
    }

    split_events.sort_by_key(|ev| ev.kept_at);

    // Helper: map kept-voice frame to expanded timeline frame
    let kept_to_timeline = |kept: u64, after_gap_at_exact: bool| -> u64 {
        let mut shift = 0u64;
        for ev in &split_events {
            if ev.kept_at < kept || (after_gap_at_exact && ev.kept_at == kept) {
                shift = shift.saturating_add(ev.gap_frames);
            }
        }
        kept.saturating_add(shift)
    };

    // 3. Build Voice Track clips (splitting at cuts and split_events, applying micro fades)
    let mut voice_clips = Vec::new();
    let mut kept_cursor = 0u64;
    for (span_idx, sp) in voice_plan.keep.iter().enumerate() {
        let sp_len = sp.end - sp.start;
        let sp_kept_start = kept_cursor;
        let sp_kept_end = kept_cursor + sp_len;

        // Gather split points strictly inside this kept span
        let mut cuts_in_span: Vec<u64> = split_events
            .iter()
            .filter(|ev| ev.kept_at > sp_kept_start && ev.kept_at < sp_kept_end)
            .map(|ev| ev.kept_at)
            .collect();
        cuts_in_span.dedup();

        let mut piece_start_kept = sp_kept_start;
        let boundaries = cuts_in_span
            .into_iter()
            .chain(std::iter::once(sp_kept_end));
        for piece_end_kept in boundaries {
            let piece_len = piece_end_kept - piece_start_kept;
            if piece_len > 0 {
                let src_start = sp.start + (piece_start_kept - sp_kept_start);
                let tl_start = kept_to_timeline(piece_start_kept, true);
                let mut clip = Clip::new(project.alloc_id(), &voice_asset, tl_start);
                clip.source_start = src_start;
                clip.length = piece_len;
                clip.volume = script.voice.volume.clamp(0.0, MAX_GAIN);
                clip.fade_curve = FadeCurve::Smooth;
                let starts_after_boundary = piece_start_kept > 0
                    && (piece_start_kept > sp_kept_start || span_idx > 0);
                let ends_before_boundary = piece_end_kept < voice_plan.frames;
                if starts_after_boundary {
                    clip.fade_in_frames = voice_xfade.min(piece_len / 4);
                }
                if ends_before_boundary {
                    clip.fade_out_frames = voice_xfade.min(piece_len / 4);
                }
                voice_clips.push(clip);
            }
            piece_start_kept = piece_end_kept;
        }
        kept_cursor = sp_kept_end;
    }
    project.track_mut(voice_track_id).unwrap().clips = voice_clips;

    // Build split timeline report entries
    let mut split_summaries = Vec::with_capacity(split_events.len());
    for ev in &split_events {
        let tl_start = kept_to_timeline(ev.kept_at, false);
        split_summaries.push(SplitSummary {
            label: ev.label.clone(),
            orig_at: ev.orig_at,
            snapped_at: ev.snapped_at,
            timeline_start: tl_start,
            gap_frames: ev.gap_frames,
            note: ev.note.clone(),
        });
    }

    // 4. Compile BGM sections (with nested swells & automatic adjacent BGM smooth crossfades)
    struct ResolvedBgm {
        sec_idx: usize,
        label: String,
        asset: Arc<AudioAsset>,
        tl_start: u64,
        tl_end: u64,
        explicit_music_start: Option<u64>,
        volume: f32,
        fade_in: u64,
        fade_out: u64,
        curve: FadeCurve,
        swells: Vec<ResolvedSwell>,
        crossfaded_from_prev: bool,
    }
    struct ResolvedSwell {
        tl_start: u64,
        tl_end: u64,
        music_start: Option<u64>,
        showcase_frames: u64,
        volume: f32,
        swell_in: u64,
        fade_out: u64,
        end_mode: SwellEndMode,
        label: String,
    }

    let mut resolved_bgms: Vec<ResolvedBgm> = Vec::with_capacity(script.bgm_sections.len());
    for (sec_idx, sec) in script.bgm_sections.iter().enumerate() {
        let label = sec
            .id
            .clone()
            .unwrap_or_else(|| format!("BGM#{}", sec_idx + 1));
        let asset = bgm_assets[sec_idx].clone();
        let sec_start_orig = time_frame(&sec.start, PROJECT_RATE, voice_asset.frames)?;
        let sec_end_orig = time_frame(&sec.end, PROJECT_RATE, voice_asset.frames)?;
        let start_kept = orig_to_kept(&voice_plan.keep, sec_start_orig);
        let end_kept = orig_to_kept(&voice_plan.keep, sec_end_orig);

        let tl_start = kept_to_timeline(start_kept, true);
        let mut tl_end = kept_to_timeline(end_kept, false);

        let mut swells = Vec::new();
        for sw in parsed_swells.iter().filter(|s| s.sec_idx == sec_idx) {
            let sw_tl_start = kept_to_timeline(sw.kept_at, false);
            let sw_tl_end = sw_tl_start.saturating_add(sw.showcase_frames);
            if sw_tl_end > tl_end {
                tl_end = sw_tl_end;
            }
            swells.push(ResolvedSwell {
                tl_start: sw_tl_start,
                tl_end: sw_tl_end,
                music_start: sw.music_start,
                showcase_frames: sw.showcase_frames,
                volume: sw.volume,
                swell_in: sw.swell_in,
                fade_out: sw.fade_out,
                end_mode: sw.end_mode,
                label: sw.label.clone(),
            });
        }
        swells.sort_by_key(|s| s.tl_start);

        // If the last swell fades out to silence right at/after speech end, end the BGM there.
        if let Some(last_sw) = swells.last()
            && last_sw.end_mode == SwellEndMode::FadeOut
            && tl_end.saturating_sub(last_sw.tl_end) <= u64::from(PROJECT_RATE) / 2
        {
            tl_end = last_sw.tl_end;
        }

        let explicit_music_start = match sec.music_start.as_deref() {
            Some(s) => Some(time_frame(s, PROJECT_RATE, asset.frames)?),
            None => None,
        };

        resolved_bgms.push(ResolvedBgm {
            sec_idx,
            label,
            asset,
            tl_start,
            tl_end: tl_end.max(tl_start + 1),
            explicit_music_start,
            volume: sec.volume.clamp(0.0, MAX_GAIN),
            fade_in: secs_to_frames(sec.fade_in),
            fade_out: secs_to_frames(sec.fade_out),
            curve: sec.curve.into(),
            swells,
            crossfaded_from_prev: false,
        });
    }
    resolved_bgms.sort_by_key(|b| (b.tl_start, b.sec_idx));

    // Smooth crossfade between adjacent/connected BGM sections!
    let bgm_xfade = secs_to_frames(script.options.bgm_crossfade_s);
    let adjacency_tol = u64::from(PROJECT_RATE) / 2; // <= 0.5s gap counts as connected
    for i in 1..resolved_bgms.len() {
        let prev_end = resolved_bgms[i - 1].tl_end;
        let curr_start = resolved_bgms[i].tl_start;
        let prev_ended_with_silence_swell = resolved_bgms[i - 1]
            .swells
            .last()
            .is_some_and(|s| s.end_mode == SwellEndMode::FadeOut && s.tl_end == prev_end);
        if bgm_xfade > 0 && curr_start <= prev_end.saturating_add(adjacency_tol) {
            let prev_len = prev_end.saturating_sub(resolved_bgms[i - 1].tl_start);
            let curr_len = resolved_bgms[i].tl_end.saturating_sub(curr_start);
            let xfade = bgm_xfade.min(prev_len / 2).min(curr_len / 2);
            if xfade > 0 {
                let half = xfade / 2;
                if prev_ended_with_silence_swell {
                    // Previous song already faded out cleanly at prev_end; gently bring next BGM in
                    // overlapping the tail of the fade-out so transition stays seamless!
                    let overlap = half.min(resolved_bgms[i - 1].swells.last().unwrap().fade_out / 2);
                    resolved_bgms[i].tl_start = curr_start.saturating_sub(overlap);
                    resolved_bgms[i].fade_in = resolved_bgms[i].fade_in.max(xfade);
                } else {
                    // Classic radio crossfade between two connected BGMs!
                    let join = (prev_end + curr_start) / 2;
                    resolved_bgms[i - 1].tl_end = join.saturating_add(half);
                    resolved_bgms[i - 1].fade_out = resolved_bgms[i - 1].fade_out.max(xfade);
                    resolved_bgms[i].tl_start = join.saturating_sub(half);
                    resolved_bgms[i].fade_in = resolved_bgms[i].fade_in.max(xfade);
                }
                resolved_bgms[i].crossfaded_from_prev = true;
            }
        }
    }

    let mut bgm_summaries = Vec::with_capacity(resolved_bgms.len());
    for (idx, bgm) in resolved_bgms.iter().enumerate() {
        let primary_track = if idx % 2 == 0 { bgm_track_a } else { bgm_track_b };
        let alt_track = if idx % 2 == 0 { bgm_track_b } else { bgm_track_a };
        let track_name = project
            .track(primary_track)
            .map(|t| t.name.clone())
            .unwrap_or_default();

        // Check whether a single continuous clip can satisfy all swells seamlessly,
        // or if we need an explicit crossfade to a specific chorus offset.
        let mut clip_tl_start = bgm.tl_start;
        let clip_tl_end = bgm.tl_end;
        let mut clip_src_start = bgm.explicit_music_start.unwrap_or(0);
        let mut single_continuous = true;

        if let Some(first_sw) = bgm.swells.first() {
            if let Some(sw_src) = first_sw.music_start {
                let lead_in = first_sw.tl_start.saturating_sub(clip_tl_start);
                if bgm.explicit_music_start.is_none() {
                    // Reverse-anchor so the music arrives at `sw_src` on the exact frame `first_sw.tl_start`!
                    if sw_src >= lead_in {
                        clip_src_start = sw_src - lead_in;
                    } else {
                        clip_src_start = 0;
                        clip_tl_start = first_sw.tl_start - sw_src;
                        warnings.push(format!(
                            "{}: 前置口播 {} 长于歌曲前奏 {}，已自动推迟 BGM 入点以精准踩中拔高点",
                            bgm.label,
                            stamp(lead_in, PROJECT_RATE),
                            stamp(sw_src, PROJECT_RATE)
                        ));
                    }
                } else {
                    let expected_pos = clip_src_start.saturating_add(lead_in);
                    if expected_pos.abs_diff(sw_src) > u64::from(PROJECT_RATE) / 5 {
                        single_continuous = false;
                    }
                }
            }
            // Verify any subsequent swells also align if they specify explicit music_start
            if single_continuous {
                for sw in bgm.swells.iter().skip(1) {
                    if let Some(sw_src) = sw.music_start {
                        let expected = clip_src_start
                            .saturating_add(sw.tl_start.saturating_sub(clip_tl_start));
                        if expected.abs_diff(sw_src) > u64::from(PROJECT_RATE) / 5 {
                            single_continuous = false;
                            break;
                        }
                    }
                }
            }
        }

        if single_continuous {
            let max_avail = bgm.asset.frames.saturating_sub(clip_src_start);
            let desired_len = clip_tl_end.saturating_sub(clip_tl_start);
            let actual_len = desired_len.min(max_avail);
            if actual_len < desired_len {
                warnings.push(format!(
                    "{}: 配乐剩余长度 {} 短于段落时长 {}，已在歌曲末尾自动结束",
                    bgm.label,
                    stamp(max_avail, PROJECT_RATE),
                    stamp(desired_len, PROJECT_RATE)
                ));
            }
            if actual_len > 0 {
                let mut clip = Clip::new(project.alloc_id(), &bgm.asset, clip_tl_start);
                clip.name = format!("{} · {}", bgm.label, bgm.asset.name);
                clip.source_start = clip_src_start;
                clip.length = actual_len;
                clip.volume = bgm.volume;
                clip.fade_curve = bgm.curve;
                clip.fade_in_frames = bgm.fade_in.min(actual_len / 2);
                clip.fade_in_start_gain = 0.0;

                let mut ended_with_swell_fade = false;
                if !bgm.swells.is_empty() {
                    let mut env = vec![VolumePoint {
                        offset: 0,
                        gain: bgm.volume,
                    }];
                    let mut cur_level = bgm.volume;
                    for sw in &bgm.swells {
                        let rel_s = sw.tl_start.saturating_sub(clip_tl_start).min(actual_len);
                        let rel_e = sw.tl_end.saturating_sub(clip_tl_start).min(actual_len);
                        if rel_e <= rel_s {
                            continue;
                        }
                        let span = rel_e - rel_s;
                        let sw_in = sw.swell_in.min(span / 2);
                        let sw_fo = sw.fade_out.min(span.saturating_sub(sw_in));
                        let peak_s = rel_s + sw_in;
                        let peak_e = rel_e - sw_fo;
                        let end_level = match sw.end_mode {
                            SwellEndMode::FadeOut => 0.0,
                            SwellEndMode::ReturnBgm => bgm.volume,
                        };
                        env.push(VolumePoint {
                            offset: rel_s,
                            gain: cur_level,
                        });
                        env.push(VolumePoint {
                            offset: peak_s,
                            gain: sw.volume,
                        });
                        if peak_e > peak_s {
                            env.push(VolumePoint {
                                offset: peak_e,
                                gain: sw.volume,
                            });
                        }
                        env.push(VolumePoint {
                            offset: rel_e,
                            gain: end_level,
                        });
                        cur_level = end_level;
                        if sw.end_mode == SwellEndMode::FadeOut
                            && actual_len.saturating_sub(rel_e) <= u64::from(PROJECT_RATE) / 5
                        {
                            ended_with_swell_fade = true;
                        }
                    }
                    clip.envelope = env;
                    clip.normalize_envelope();
                }

                if ended_with_swell_fade {
                    clip.fade_out_frames = 0;
                } else {
                    clip.fade_out_frames = bgm.fade_out.min(actual_len / 2);
                    clip.fade_out_end_gain = 0.0;
                }

                project.track_mut(primary_track).unwrap().clips.push(clip);
            }
        } else {
            // Non-contiguous chorus jump: smoothly crossfade background track out while
            // bringing the specified chorus clip in on the companion track!
            let mut bg_cursor_tl = clip_tl_start;
            let mut bg_cursor_src = clip_src_start;
            for sw in &bgm.swells {
                let sw_in = sw.swell_in.min(sw.showcase_frames / 2);
                let sw_fo = sw.fade_out.min(sw.showcase_frames.saturating_sub(sw_in));

                // 1) Background segment up to swell_start + sw_in (fading out over sw_in)
                let bg_end = sw.tl_start.saturating_add(sw_in).min(clip_tl_end);
                if bg_end > bg_cursor_tl && bg_cursor_src < bgm.asset.frames {
                    let len = (bg_end - bg_cursor_tl).min(bgm.asset.frames - bg_cursor_src);
                    let mut bg_clip = Clip::new(project.alloc_id(), &bgm.asset, bg_cursor_tl);
                    bg_clip.name = format!("{} · BGM", bgm.label);
                    bg_clip.source_start = bg_cursor_src;
                    bg_clip.length = len;
                    bg_clip.volume = bgm.volume;
                    bg_clip.fade_curve = bgm.curve;
                    if bg_cursor_tl == clip_tl_start {
                        bg_clip.fade_in_frames = bgm.fade_in.min(len / 2);
                    } else {
                        bg_clip.fade_in_frames = sw_fo.min(len / 2);
                    }
                    bg_clip.fade_out_frames = sw_in.min(len / 2);
                    project.track_mut(primary_track).unwrap().clips.push(bg_clip);
                    bg_cursor_src = bg_cursor_src.saturating_add(len);
                }

                // 2) Showcase clip on alt_track from sw.music_start
                let sh_src = sw.music_start.unwrap_or(0);
                let sh_len = sw
                    .showcase_frames
                    .min(bgm.asset.frames.saturating_sub(sh_src));
                if sh_len > 0 {
                    let mut sh_clip = Clip::new(project.alloc_id(), &bgm.asset, sw.tl_start);
                    sh_clip.name = format!("{} · {}", sw.label, bgm.asset.name);
                    sh_clip.source_start = sh_src;
                    sh_clip.length = sh_len;
                    sh_clip.volume = sw.volume;
                    sh_clip.fade_curve = bgm.curve;
                    sh_clip.fade_in_frames = sw_in.min(sh_len / 2);
                    sh_clip.fade_in_start_gain = 0.0;
                    sh_clip.fade_out_frames = sw_fo.min(sh_len / 2);
                    sh_clip.fade_out_end_gain = 0.0;
                    project.track_mut(alt_track).unwrap().clips.push(sh_clip);
                }

                if sw.end_mode == SwellEndMode::ReturnBgm {
                    bg_cursor_tl = sw.tl_end.saturating_sub(sw_fo);
                } else {
                    bg_cursor_tl = clip_tl_end;
                }
            }
            if bg_cursor_tl < clip_tl_end && bg_cursor_src < bgm.asset.frames {
                let len = (clip_tl_end - bg_cursor_tl).min(bgm.asset.frames - bg_cursor_src);
                let mut tail_clip = Clip::new(project.alloc_id(), &bgm.asset, bg_cursor_tl);
                tail_clip.name = format!("{} · BGM", bgm.label);
                tail_clip.source_start = bg_cursor_src;
                tail_clip.length = len;
                tail_clip.volume = bgm.volume;
                tail_clip.fade_curve = bgm.curve;
                tail_clip.fade_in_frames = secs_to_frames(1.5).min(len / 2);
                tail_clip.fade_out_frames = bgm.fade_out.min(len / 2);
                project.track_mut(primary_track).unwrap().clips.push(tail_clip);
            }
        }

        bgm_summaries.push(BgmSummary {
            label: bgm.label.clone(),
            music_name: bgm.asset.name.clone(),
            track_name,
            timeline_start: clip_tl_start,
            timeline_end: clip_tl_end,
            bgm_volume: bgm.volume,
            crossfaded_from_prev: bgm.crossfaded_from_prev,
            swell_count: bgm.swells.len(),
        });
    }

    // 5. Compile standalone direct inserts
    if !parsed_directs.is_empty() {
        let direct_track_id = project.alloc_id();
        project
            .tracks
            .push(TrackLane::new(direct_track_id, "独立插乐轨", 3));
        for ins in &parsed_directs {
            let tl_start = kept_to_timeline(ins.kept_at, false);
            let mut clip = Clip::new(project.alloc_id(), &ins.asset, tl_start);
            clip.name = format!("{} · {}", ins.label, ins.asset.name);
            clip.source_start = ins.music_start;
            clip.length = ins.showcase_frames;
            clip.volume = ins.volume;
            clip.fade_curve = ins.curve;
            clip.fade_in_frames = ins.fade_in.min(ins.showcase_frames / 2);
            clip.fade_out_frames = ins.fade_out.min(ins.showcase_frames / 2);
            project.track_mut(direct_track_id).unwrap().clips.push(clip);
        }
    }

    for track in &mut project.tracks {
        track.sort_clips();
    }
    // Select first clip if any
    project.selected_clip = project
        .tracks
        .iter()
        .find_map(|t| t.clips.first().map(|c| (t.id, c.id)))
        .map(|(track_id, clip_id)| crate::studio::multitrack::model::ClipRef { track_id, clip_id });

    let report = MixReport {
        voice_name: voice_asset.name.clone(),
        voice_orig_frames: voice_asset.frames,
        voice_cut_frames: voice_plan.frames,
        final_frames: project.total_frames(),
        splits: split_summaries,
        bgms: bgm_summaries,
        direct_count: parsed_directs.len(),
        warnings,
    };

    Ok(CompiledMix { project, report })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::studio::multitrack::{asset::PROJECT_CHANNELS, mixer::MixRenderer};
    use tempfile::TempDir;

    fn write_wav(
        dir: &TempDir,
        name: &str,
        frames: usize,
        sample_fn: impl Fn(usize) -> i16,
    ) -> PathBuf {
        let path = dir.path().join(name);
        let spec = hound::WavSpec {
            channels: PROJECT_CHANNELS,
            sample_rate: PROJECT_RATE,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut w = hound::WavWriter::create(&path, spec).unwrap();
        for f in 0..frames {
            let s = sample_fn(f);
            w.write_sample(s).unwrap();
            w.write_sample(s).unwrap();
        }
        w.finalize().unwrap();
        path
    }

    #[test]
    fn silence_valley_snapping_finds_quiet_gap_between_sentences() {
        let dir = TempDir::new().unwrap();
        // 3s voice: loud (0..1.10s), quiet valley (1.10s..1.25s), loud (1.25s..3.0s)
        let r = PROJECT_RATE as usize;
        let vpath = write_wav(&dir, "voice.wav", 3 * r, |f| {
            if f >= (110 * r / 100) && f < (125 * r / 100) {
                0
            } else {
                12_000
            }
        });
        let asset = AudioAsset::open(1, &vpath).unwrap();
        // Target is slightly early at 1.00s, radius 400ms -> must snap inside 1.10s..1.25s!
        let snapped = snap_to_silence_valley(&asset, r as u64, ms_to_frames(400), 0..asset.frames).unwrap();
        assert!(
            snapped >= (110 * r / 100) as u64 && snapped <= (125 * r / 100) as u64,
            "snapped={snapped}"
        );
    }

    #[test]
    fn bgm_section_with_nested_swell_and_adjacent_bgm_crossfade() {
        let dir = TempDir::new().unwrap();
        let r = PROJECT_RATE as usize;
        // 10s continuous voice (constant 10000), 20s song1 (constant 10000), 20s song2 (constant 8000)
        write_wav(&dir, "voice.wav", 10 * r, |_| 10_000);
        write_wav(&dir, "song1.wav", 20 * r, |_| 10_000);
        write_wav(&dir, "song2.wav", 20 * r, |_| 8_000);

        let json = r#"{
          "version": 1,
          "options": {
            "snap_silence_ms": 0,
            "voice_crossfade_ms": 0,
            "bgm_crossfade_s": 2.0
          },
          "voice": { "file": "voice.wav", "volume": 1.0 },
          "bgm_sections": [
            {
              "id": "bgm1",
              "start": "00:01.000",
              "end": "00:06.000",
              "music": "song1.wav",
              "volume": 0.20,
              "fade_in": 1.0,
              "fade_out": 1.0,
              "swells": [
                {
                  "id": "chorus1",
                  "at": "00:03.000",
                  "music_start": "00:05.000",
                  "music_end": "00:09.000",
                  "volume": 1.0,
                  "swell_in": 1.0,
                  "fade_out": 1.0,
                  "end_mode": "return_bgm"
                }
              ]
            },
            {
              "id": "bgm2",
              "start": "00:06.000",
              "end": "00:10.000",
              "music": "song2.wav",
              "volume": 0.20,
              "fade_in": 1.0,
              "fade_out": 1.0
            }
          ]
        }"#;
        let script_path = dir.path().join("ep1.mix.json");
        fs::write(&script_path, json).unwrap();

        let compiled = compile_file(&script_path).unwrap();
        // Voice was 10s + 4s swell gap = 14s total!
        assert_eq!(compiled.project.total_frames(), 14 * r as u64);
        // Second BGM is marked crossfaded from previous and placed on alternating track!
        assert_eq!(compiled.report.bgms.len(), 2);
        assert!(compiled.report.bgms[1].crossfaded_from_prev);
        assert_ne!(
            compiled.report.bgms[0].track_name,
            compiled.report.bgms[1].track_name
        );
        // Check song1 reverse-anchored to 00:05.000 - 2.0s lead_in = 00:03.000!
        let bgm1_clip = &compiled.project.tracks[1].clips[0];
        assert_eq!(bgm1_clip.source_start, 3 * r as u64);

        // Render and verify audio levels at key milestones:
        let plan = MixPlan::build(&compiled.project, 0, compiled.project.total_frames()).unwrap();
        let samples = MixRenderer::new(plan).render_all().unwrap();
        // 2.5s: voice (10000) + 20% song1 (2000) = 12000
        assert_eq!(samples[25 * r / 10].0, 12_000);
        // 3.0s: voice paused, song1 starts smooth swell from 20% (2000)
        assert_eq!(samples[3 * r].0, 2_000);
        // 3.5s: mid-swell ~60% (6000)
        assert!((samples[35 * r / 10].0 - 6_000).abs() <= 100);
        // 5.0s: full showcase 100% (10000)
        assert_eq!(samples[5 * r].0, 10_000);
        // 7.0s: returned to BGM 20% (2000) + voice resumes (10000) = 12000
        assert_eq!(samples[7 * r].0, 12_000);
        // 10.0s (join between bgm1 and bgm2 with 2s crossfade):
        // voice (10000) + ~50% of bgm1 (1000) + ~50% of bgm2 (800) = ~11800
        assert!((samples[10 * r].0 - 11_800).abs() <= 120);
        // 12.0s: voice (10000) + 20% song2 (1600) = 11600
        assert_eq!(samples[12 * r].0, 11_600);

        // Also test full CLI WAV export function
        let out_wav = dir.path().join("final.wav");
        render_file_to_wav(&script_path, &out_wav, false).unwrap();
        let reader = hound::WavReader::open(&out_wav).unwrap();
        assert_eq!(reader.duration(), 14 * PROJECT_RATE);
    }

    #[test]
    fn bgm_swell_fade_out_at_section_end_and_direct_insert() {
        let dir = TempDir::new().unwrap();
        let r = PROJECT_RATE as usize;
        write_wav(&dir, "voice.wav", 8 * r, |_| 10_000);
        write_wav(&dir, "song.wav", 15 * r, |_| 10_000);
        write_wav(&dir, "ost.wav", 10 * r, |_| 9_000);

        let json = r#"{
          "version": 1,
          "options": { "snap_silence_ms": 0, "voice_crossfade_ms": 0 },
          "voice": { "file": "voice.wav" },
          "bgm_sections": [
            {
              "start": "00:00.000",
              "end": "00:02.000",
              "music": "song.wav",
              "volume": 0.20,
              "fade_in": 0.5,
              "swells": [
                {
                  "at": "00:02.000",
                  "music_start": "00:04.000",
                  "music_end": "00:08.000",
                  "volume": 1.0,
                  "swell_in": 1.0,
                  "fade_out": 1.0
                }
              ]
            }
          ],
          "direct_inserts": [
            {
              "at": "00:06.000",
              "music": "ost.wav",
              "music_start": "00:01.000",
              "music_end": "00:04.000",
              "volume": 1.0,
              "fade_in": 0.5,
              "fade_out": 0.5
            }
          ]
        }"#;
        let script_path = dir.path().join("ep2.mix.json");
        fs::write(&script_path, json).unwrap();
        let compiled = compile_file(&script_path).unwrap();
        // Voice 8s + 4s swell + 3s direct insert = 15s
        assert_eq!(compiled.project.total_frames(), 15 * r as u64);
        assert_eq!(compiled.report.direct_count, 1);

        let plan = MixPlan::build(&compiled.project, 0, compiled.project.total_frames()).unwrap();
        let samples = MixRenderer::new(plan).render_all().unwrap();
        // 4.0s: song showcase at 100% (10000)
        assert_eq!(samples[4 * r].0, 10_000);
        // 6.5s: song faded out to 0%, voice alone (10000)
        assert_eq!(samples[65 * r / 10].0, 10_000);
        // 11.5s (direct insert occupies 10.0s..13.0s): ost alone at 100% (9000)
        assert_eq!(samples[115 * r / 10].0, 9_000);
    }
}
