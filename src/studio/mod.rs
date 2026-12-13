pub(crate) mod multitrack;
mod playback;
mod recording;
mod script;
mod timeline;
use crate::{
    audio::{Track, peak_stride, processed},
    breath::{BreathAnalysis, BreathPreset, analyze_track},
    edit::{Plan, Span, stamp, time_span},
};
use anyhow::{Result, anyhow};
use eframe::egui::{self, Color32, Context, FontFamily, Frame, RichText, Stroke, Ui, vec2};
use playback::Playback;
use std::{
    path::PathBuf,
    sync::{Arc, mpsc},
    time::Duration,
};
use timeline::{Gesture, Overview, Timeline, zoom_hint, zoom_window};

fn audio_file_dialog(title: &str) -> rfd::FileDialog {
    rfd::FileDialog::new()
        .set_title(title)
        .add_filter("音频", &["wav", "mp3", "flac", "m4a", "aac", "ogg", "aiff"])
        .add_filter("所有文件", &["*"])
}

pub fn run_studio(path: Option<PathBuf>) -> std::process::ExitCode {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1110.0, 720.0])
            .with_min_inner_size([840.0, 600.0])
            .with_drag_and_drop(true),
        ..Default::default()
    };
    match eframe::run_native(
        "声剪 · 播客编辑器",
        options,
        Box::new(move |cc| Ok(Box::new(Studio::new(cc, path)))),
    ) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            rfd::MessageDialog::new()
                .set_title("声剪启动失败")
                .set_description(error.to_string())
                .set_level(rfd::MessageLevel::Error)
                .show();
            std::process::ExitCode::FAILURE
        }
    }
}

const BASE: Color32 = Color32::from_rgb(20, 28, 35);
const PANEL: Color32 = Color32::from_rgb(26, 36, 44);
const PLOT: Color32 = Color32::from_rgb(14, 22, 29);
const LINE: Color32 = Color32::from_rgb(50, 65, 74);
const MUTED: Color32 = Color32::from_rgb(158, 177, 185);
const ACCENT: Color32 = Color32::from_rgb(119, 223, 191);
const CUT: Color32 = Color32::from_rgb(247, 164, 136);

struct View {
    plan: Plan,
    window: Span,
    indexed_peaks: Vec<(i16, i16)>,
    index_stride: u64,
    peaks: Vec<(i16, i16)>,
    overview_peaks: Vec<(i16, i16)>,
}
impl View {
    fn new(track: &Track, plan: Plan) -> Result<Self> {
        let full = 0..plan.frames;
        let index_stride = peak_stride(plan.frames).min(256);
        let indexed_peaks = track.waveform_range(&plan, full.clone(), index_stride)?;
        let mut view = Self {
            plan,
            window: 0..0,
            indexed_peaks,
            index_stride,
            peaks: Vec::new(),
            overview_peaks: Vec::new(),
        };
        view.set_window(track, full)?;
        view.overview_peaks = view.peaks.clone();
        Ok(view)
    }

    fn set_window(&mut self, track: &Track, range: Span) -> Result<()> {
        if range == self.window {
            return Ok(());
        }
        let stride = peak_stride(range.end - range.start);
        // Wide views use the precomputed index. At finer scales read only the visible PCM.
        self.peaks = if stride < self.index_stride {
            track.waveform_range(&self.plan, range.clone(), stride)?
        } else {
            range
                .clone()
                .step_by(stride as usize)
                .map(|start| {
                    let first = (start / self.index_stride) as usize;
                    let end =
                        ((start + stride).min(range.end)).div_ceil(self.index_stride) as usize;
                    self.indexed_peaks[first..end]
                        .iter()
                        .fold((0i16, 0i16), |(lo, hi), &(a, b)| (lo.min(a), hi.max(b)))
                })
                .collect()
        };
        self.window = range;
        Ok(())
    }

    fn reveal(&mut self, track: &Track, mark: &Span) -> Result<()> {
        if mark.start >= self.window.start && mark.end <= self.window.end {
            return Ok(());
        }
        let mark_len = mark.end - mark.start;
        let width = (self.window.end - self.window.start).max(mark_len);
        let start = mark
            .start
            .saturating_sub((width - mark_len) / 2)
            .min(self.plan.frames - width);
        self.set_window(track, start..start + width)
    }
}

struct Document {
    track: Arc<Track>,
    original: View,
    result: Option<View>,
    show_result: bool,
    pan_mode: bool,
    marks: Vec<Span>,
    breath_preset: BreathPreset,
    smooth_export: bool,
    start: String,
    end: String,
    cursor: u64,
}

impl Document {
    fn open(path: PathBuf) -> Result<Self> {
        let track = Arc::new(Track::open(&path)?);
        let original = View::new(&track, track.original())?;
        Ok(Self {
            track,
            original,
            result: None,
            show_result: false,
            pan_mode: false,
            marks: Vec::new(),
            breath_preset: BreathPreset::Natural,
            smooth_export: false,
            start: "00:00.000".into(),
            end: String::new(),
            cursor: 0,
        })
    }
    fn view(&self) -> &View {
        if self.show_result
            && let Some(result) = &self.result
        {
            return result;
        }
        &self.original
    }
    fn selection(&self) -> Result<Span> {
        time_span(&self.start, &self.end, self.track.rate, self.track.frames)
    }
    fn select(&mut self, range: Span) {
        self.show_result = false;
        self.cursor = range.start;
        self.start = stamp(range.start, self.track.rate);
        self.end = stamp(range.end, self.track.rate);
    }
}

enum Finished {
    Imported(Document),
    SmartDetected(BreathAnalysis),
    Processed(View),
    Exported(PathBuf),
}
enum Action {
    Pick,
    Import(PathBuf),
    Mark,
    SmartDetect,
    ClearMarks,
    Remove(usize),
    Recall(usize),
    Process,
    Export,
    Play,
    Audition,
    Seek(u64),
    Window(Span),
    Select(Span),
    Switch(bool),
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Audio,
    Edit,
    Script,
    Recording,
}

pub struct Studio {
    script: script::Script,
    queued_script_events: Vec<egui::Event>,
    mode: Mode,
    multitrack: multitrack::Multitrack,
    recording: recording::Recording,
    doc: Option<Document>,
    worker: Option<mpsc::Receiver<Result<Finished>>>,
    player: Option<Playback>,
    status: String,
    error: bool,
    close_after_work: bool,
}

impl Studio {
    pub fn new(cc: &eframe::CreationContext<'_>, path: Option<PathBuf>) -> Self {
        theme(&cc.egui_ctx);
        let mut app = Self {
            script: script::Script::default(),
            queued_script_events: Vec::new(),
            mode: Mode::Audio,
            multitrack: multitrack::Multitrack::default(),
            recording: Default::default(),
            doc: None,
            worker: None,
            player: None,
            status: "就绪".into(),
            error: false,
            close_after_work: false,
        };
        if let Some(path) = path {
            if script::is_script(&path) {
                app.mode = Mode::Script;
                app.script.open(&cc.egui_ctx, path);
            } else if crate::mix_script::is_mix_script_path(&path) {
                app.mode = Mode::Edit;
                app.multitrack.import_mix_script(&cc.egui_ctx, path);
            } else {
                app.import(&cc.egui_ctx, path);
            }
        }
        app
    }

    fn switch_mode(&mut self, mode: Mode) {
        if mode == self.mode || self.recording.working() || self.multitrack.working() {
            return;
        }
        if self.mode == Mode::Edit {
            self.multitrack.stop_playback();
        }
        if mode == Mode::Edit {
            self.player = None;
        }
        if mode == Mode::Recording {
            if !self.recording.load(self.script.reading_copy()) {
                return;
            }
            self.player = None;
        } else if self.mode == Mode::Recording {
            self.recording.stop();
        }
        self.mode = mode;
    }

    fn confirm_close(&mut self) -> bool {
        self.recording.stop();
        self.multitrack.stop_playback();
        self.script.confirm_leave() && self.recording.confirm_leave()
    }

    fn work(
        &mut self,
        ctx: &Context,
        message: &str,
        task: impl FnOnce() -> Result<Finished> + Send + 'static,
    ) {
        let (tx, rx) = mpsc::channel();
        self.worker = Some(rx);
        self.player = None;
        self.status = message.to_owned();
        self.error = false;
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(task());
            ctx.request_repaint();
        });
    }

    fn import(&mut self, ctx: &Context, path: PathBuf) {
        self.work(ctx, "正在读取音频并生成波形…", move || {
            Ok(Finished::Imported(Document::open(path)?))
        });
    }

    fn poll(&mut self) {
        let Some(rx) = &self.worker else {
            return;
        };
        let result = match rx.try_recv() {
            Ok(value) => value,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err(anyhow!("后台任务意外结束")),
        };
        self.worker = None;
        match result {
            Ok(Finished::Imported(doc)) => {
                self.doc = Some(doc);
                self.status = "音频已导入".into();
            }
            Ok(Finished::SmartDetected(analysis)) => {
                let stats = &analysis.stats;
                let count = analysis.cuts.len();
                if let Some(doc) = &mut self.doc {
                    doc.marks = analysis.marks();
                    doc.result = None;
                    doc.show_result = false;
                    doc.smooth_export = true;
                }
                if count == 0 {
                    self.status = "未检测到需要剪除的冗余气口".into();
                } else {
                    self.status = format!(
                        "已检测 {} 处气口（普通 {} / 段落 {} / 转场 {}），预计节省 {}（-{:.1}%）",
                        count,
                        stats.breath_cuts,
                        stats.paragraph_cuts,
                        stats.section_cuts,
                        clock(stats.removed_frames, stats.rate),
                        stats.saved_percent(),
                    );
                }
            }
            Ok(Finished::Processed(view)) => {
                if let Some(doc) = &mut self.doc {
                    doc.result = Some(view);
                    doc.show_result = true;
                    doc.cursor = 0;
                }
                self.status = "标记已处理，可试听并导出结果".into();
            }
            Ok(Finished::Exported(path)) => self.status = format!("已导出到 {}", path.display()),
            Err(e) => {
                self.error = true;
                self.status = format!("{e:#}");
            }
        }
    }

    fn act(&mut self, ctx: &Context, action: Action) -> Result<()> {
        if self.worker.is_some() {
            return Ok(());
        }
        self.error = false;
        match action {
            Action::Pick => {
                if let Some(path) = audio_file_dialog("导入播客音频").pick_file() {
                    self.import(ctx, path);
                }
                return Ok(());
            }
            Action::Import(path) => {
                self.import(ctx, path);
                return Ok(());
            }
            _ => {}
        }
        let Some(doc) = &mut self.doc else {
            return Ok(());
        };
        match action {
            Action::Mark => {
                let range = doc.selection()?;
                if doc.marks.contains(&range) {
                    return Err(anyhow!("这个范围已有剪辑标记"));
                }
                doc.marks.push(range);
                doc.marks.sort_by_key(|r| r.start);
                doc.result = None;
                self.status = format!("已添加剪辑标记，共 {} 个", doc.marks.len());
            }
            Action::SmartDetect => {
                let track = doc.track.clone();
                let preset = doc.breath_preset;
                let cfg = preset.config();
                self.work(
                    ctx,
                    &format!("正在按「{}」智能检测气口…", preset.label()),
                    move || Ok(Finished::SmartDetected(analyze_track(&track, &cfg)?)),
                );
            }
            Action::ClearMarks => {
                doc.marks.clear();
                doc.result = None;
                doc.show_result = false;
                doc.cursor = 0;
                self.player = None;
                self.status = "已清空全部剪辑标记".into();
            }
            Action::Remove(i) => {
                if doc.show_result {
                    doc.cursor = 0;
                }
                doc.marks.remove(i);
                doc.result = None;
                doc.show_result = false;
                self.player = None;
                self.status = "已移除标记".into();
            }
            Action::Recall(i) => {
                doc.original.reveal(&doc.track, &doc.marks[i])?;
                self.player = None;
                doc.select(doc.marks[i].clone());
            }
            Action::Select(range) => {
                self.player = None;
                doc.select(range);
            }
            Action::Seek(frame) => {
                self.player = None;
                doc.cursor = frame;
            }
            Action::Window(range) => {
                let view = if doc.show_result {
                    doc.result.as_mut().expect("result view exists")
                } else {
                    &mut doc.original
                };
                view.set_window(&doc.track, range)?;
            }
            Action::Switch(result) => {
                self.player = None;
                doc.show_result = result;
                doc.cursor = doc.view().window.start;
            }
            Action::Play => {
                if self.player.take().is_none() {
                    let plan = &doc.view().plan;
                    let from = if doc.cursor >= plan.frames {
                        0
                    } else {
                        doc.cursor
                    };
                    self.player = Some(Playback::play(&doc.track, plan, from, plan.frames)?);
                }
            }
            Action::Audition => {
                let range = doc.selection()?;
                doc.original.reveal(&doc.track, &range)?;
                self.player = None;
                doc.show_result = false;
                doc.cursor = range.start;
                self.player = Some(Playback::play(
                    &doc.track,
                    &doc.original.plan,
                    range.start,
                    range.end,
                )?);
            }
            Action::Process => {
                let plan = processed(doc.track.frames, &doc.marks)?;
                let track = doc.track.clone();
                self.work(ctx, "正在处理剪辑标记…", move || {
                    Ok(Finished::Processed(View::new(&track, plan)?))
                });
            }
            Action::Export => {
                let Some(view) = &doc.result else {
                    return Ok(());
                };
                let stem = doc
                    .track
                    .path
                    .file_stem()
                    .unwrap_or_default()
                    .to_string_lossy();
                let Some(mut path) = rfd::FileDialog::new()
                    .set_title("导出剪辑结果")
                    .add_filter("WAV 音频", &["wav"])
                    .set_file_name(format!("{stem}-剪辑.wav"))
                    .save_file()
                else {
                    return Ok(());
                };
                let overwrite = path.extension().is_some() && path.try_exists()?;
                if path.extension().is_none() {
                    path.set_extension("wav");
                }
                let track = doc.track.clone();
                let plan = view.plan.clone();
                let crossfade_ms = if doc.smooth_export {
                    doc.breath_preset.config().crossfade_ms
                } else {
                    0
                };
                self.work(ctx, "正在写入 WAV 文件…", move || {
                    track.export_with_crossfade(&plan, &path, overwrite, crossfade_ms)?;
                    Ok(Finished::Exported(path))
                });
            }
            Action::Pick | Action::Import(_) => unreachable!(),
        }
        Ok(())
    }
}

#[cfg(not(target_os = "macos"))]
fn cjk_font(bold: bool) -> Option<egui::FontData> {
    let win = std::env::var_os("WINDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("C:/Windows"));
    let paths = if bold {
        vec![
            win.join("Fonts/msyhbd.ttc"),
            PathBuf::from("/usr/share/fonts/opentype/noto/NotoSansCJK-Bold.ttc"),
        ]
    } else {
        vec![
            win.join("Fonts/msyh.ttc"),
            win.join("Fonts/simhei.ttf"),
            PathBuf::from("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc"),
        ]
    };
    paths
        .iter()
        .find_map(|p| std::fs::read(p).ok())
        .map(egui::FontData::from_owned)
}

#[cfg(target_os = "macos")]
fn cjk_font(bold: bool) -> Option<egui::FontData> {
    // Core Text resolves system font assets even when their filesystem location changes.
    let names = if bold {
        [
            "PingFangSC-Semibold",
            "STHeitiSC-Medium",
            "STSongti-SC-Bold",
        ]
    } else {
        [
            "PingFangSC-Regular",
            "STHeitiSC-Light",
            "STSongti-SC-Regular",
        ]
    };
    names.iter().find_map(|name| {
        let font = core_text::font::new_from_name(name, 17.).ok()?;
        let path = font.url()?.to_path()?;
        let bytes = std::fs::read(path).ok()?;
        let count = ttf_parser::fonts_in_collection(&bytes).unwrap_or(1);
        let index = (0..count).find(|&i| {
            ttf_parser::Face::parse(&bytes, i).is_ok_and(|face| {
                face.glyph_index('稿').is_some()
                    && face.names().into_iter().any(|n| {
                        n.name_id == ttf_parser::name_id::POST_SCRIPT_NAME
                            && n.to_string().as_deref() == Some(*name)
                    })
            })
        })?;
        Some(egui::FontData {
            index,
            ..egui::FontData::from_owned(bytes)
        })
    })
}

fn theme(ctx: &Context) {
    let mut fonts = egui::FontDefinitions::default();
    if let Some(data) = cjk_font(false) {
        fonts.font_data.insert("cjk".into(), data.into());
        for family in [FontFamily::Proportional, FontFamily::Monospace] {
            fonts.families.entry(family).or_default().push("cjk".into());
        }
    }
    let mut bold_family = fonts.families[&FontFamily::Proportional].clone();
    if let Some(data) = cjk_font(true) {
        fonts.font_data.insert("cjk-bold".into(), data.into());
        bold_family.insert(0, "cjk-bold".into());
    }
    fonts
        .families
        .insert(FontFamily::Name("script-bold".into()), bold_family);
    ctx.set_fonts(fonts);
    let mut style = (*ctx.style()).clone();
    let mut v = egui::Visuals::dark();
    v.panel_fill = BASE;
    v.window_fill = PANEL;
    v.extreme_bg_color = PLOT;
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, LINE);
    v.widgets.inactive.bg_fill = LINE;
    v.widgets.inactive.weak_bg_fill = LINE;
    v.widgets.hovered.weak_bg_fill = Color32::from_rgb(63, 85, 94);
    v.selection.bg_fill = Color32::from_rgb(47, 97, 93);
    v.override_text_color = Some(Color32::from_rgb(230, 238, 239));
    style.visuals = v;
    style.spacing.item_spacing = vec2(8.0, 7.0);
    style.spacing.button_padding = vec2(12.0, 6.0);
    ctx.set_style(style);
}

fn title(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).size(19.0).strong());
}
fn hint(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).size(12.0).color(MUTED));
}
fn panel(color: Color32, padding: i8) -> Frame {
    Frame::new().fill(color).inner_margin(padding)
}
fn clock(frames: u64, rate: u32) -> String {
    let t = stamp(frames, rate);
    t.split_once('.')
        .map(|(a, b)| format!("{a}.{}", &b[..b.len().min(3)]))
        .unwrap_or(t)
}
fn logo(ui: &mut Ui) {
    let (r, _) = ui.allocate_exact_size(vec2(34.0, 34.0), egui::Sense::hover());
    let p = ui.painter();
    p.rect_filled(r, 9, ACCENT);
    for (i, height) in [5., 12., 19., 9., 15.].iter().enumerate() {
        p.vline(
            r.left() + 7.0 + i as f32 * 5.0,
            (r.center().y - height * 0.5)..=(r.center().y + height * 0.5),
            Stroke::new(2.5_f32, PLOT),
        );
    }
}

fn controls(ui: &mut Ui, doc: &mut Document, action: &mut Option<Action>) {
    let rate = doc.track.rate;
    let width = ui.available_width();
    title(ui, "范围选择");
    hint(ui, "在原音轨上拖选，或输入起止时间");
    ui.add_space(8.0);
    ui.add_enabled_ui(!doc.show_result, |ui| {
        for (name, value) in [("开始时间", &mut doc.start), ("结束时间", &mut doc.end)] {
            hint(ui, name);
            ui.add(
                egui::TextEdit::singleline(value)
                    .font(egui::TextStyle::Monospace)
                    .hint_text("分:秒.毫秒")
                    .desired_width(f32::INFINITY)
                    .margin(vec2(9.0, 7.0)),
            );
        }
        let sel = doc.selection();
        if let Ok(span) = &sel {
            hint(
                ui,
                &format!("选区时长   {}", clock(span.end - span.start, rate)),
            );
        } else if !doc.end.is_empty() {
            ui.label(
                RichText::new(sel.as_ref().unwrap_err().to_string())
                    .size(12.0)
                    .color(CUT),
            );
        } else {
            hint(ui, "选区时长   —");
        }
        if ui
            .add_enabled(
                sel.is_ok(),
                egui::Button::new("试听选区").min_size(vec2(width, 27.0)),
            )
            .clicked()
        {
            *action = Some(Action::Audition);
        }
        if ui
            .add_enabled(
                sel.is_ok(),
                egui::Button::new(RichText::new("＋  添加剪辑标记").color(CUT))
                    .min_size(vec2(width, 31.0)),
            )
            .clicked()
        {
            *action = Some(Action::Mark);
        }
    });
    ui.add_space(12.0);
    ui.separator();
    ui.add_space(7.0);
    title(ui, "智能剪气口");
    hint(ui, doc.breath_preset.summary());
    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        for preset in BreathPreset::ALL {
            ui.selectable_value(&mut doc.breath_preset, preset, preset.label())
                .on_hover_text(preset.summary());
        }
    });
    ui.add_space(4.0);
    if ui
        .add(egui::Button::new("智能检测气口").min_size(vec2(width, 30.0)))
        .on_hover_text("自动识别长停顿与气口，按句间/段落/长段保留自然呼吸节奏")
        .clicked()
    {
        *action = Some(Action::SmartDetect);
    }
    if ui
        .add_enabled(
            !doc.marks.is_empty(),
            egui::Button::new("清空全部标记").min_size(vec2(width, 26.0)),
        )
        .clicked()
    {
        *action = Some(Action::ClearMarks);
    }
    ui.add_space(10.0);
    ui.separator();
    ui.add_space(7.0);
    title(ui, "剪辑汇总");
    let keep = Plan::from_marks(doc.track.frames, &doc.marks)
        .expect("validated marks")
        .frames;
    for (name, frames, color) in [
        ("原始时长", doc.track.frames, MUTED),
        ("剪去时长", doc.track.frames - keep, CUT),
        ("保留时长", keep, ACCENT),
    ] {
        ui.horizontal(|ui| {
            hint(ui, name);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(RichText::new(clock(frames, rate)).monospace().color(color));
            });
        });
    }
    ui.add_space(4.0);
    ui.checkbox(&mut doc.smooth_export, "导出接缝平滑淡化")
        .on_hover_text("在每处剪辑接缝做 20~25ms 余弦交叉淡化，避免咔哒声或生硬断层");
    ui.add_space(4.0);
    if ui
        .add_enabled(
            !doc.marks.is_empty() && doc.result.is_none(),
            egui::Button::new(
                RichText::new(if doc.result.is_some() {
                    "标记已处理"
                } else {
                    "处理所有标记"
                })
                .color(PLOT)
                .strong(),
            )
            .fill(ACCENT)
            .min_size(vec2(width, 37.0)),
        )
        .clicked()
    {
        *action = Some(Action::Process);
    }
}

fn editor(ui: &mut Ui, doc: &mut Document, playing: bool, action: &mut Option<Action>) {
    let rate = doc.track.rate;
    let name = doc
        .track
        .path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    ui.add(egui::Label::new(RichText::new(name.as_ref()).size(22.0).strong()).truncate())
        .on_hover_text(doc.track.path.display().to_string());
    hint(
        ui,
        &format!("{} Hz    /    {} 声道", rate, doc.track.channels),
    );
    ui.add_space(5.0);
    let view = doc.view();
    let view_frames = view.plan.frames;
    let view_window = view.window.clone();
    ui.horizontal_wrapped(|ui| {
        if ui.selectable_label(!doc.show_result, "原始音轨").clicked() && doc.show_result {
            *action = Some(Action::Switch(false));
        }
        if ui
            .add_enabled(
                doc.result.is_some(),
                egui::SelectableLabel::new(doc.show_result, "剪辑结果"),
            )
            .clicked()
            && !doc.show_result
        {
            *action = Some(Action::Switch(true));
        }
        if !doc.show_result {
            ui.separator();
            ui.selectable_value(&mut doc.pan_mode, false, "拖选")
                .on_hover_text("在波形上按住拖选范围");
            ui.selectable_value(&mut doc.pan_mode, true, "拖动")
                .on_hover_text("在波形上按住拖拽滑动音轨定位");
        }
        ui.separator();
        hint(ui, zoom_hint(ui.ctx()));
        let anchor = if (view_window.start..=view_window.end).contains(&doc.cursor)
            && !view_window.is_empty()
        {
            (doc.cursor - view_window.start) as f64 / (view_window.end - view_window.start) as f64
        } else {
            0.5
        };
        if ui
            .small_button("＋")
            .on_hover_text("放大波形")
            .clicked()
        {
            *action = Some(Action::Window(zoom_window(
                &view_window,
                view_frames,
                rate,
                anchor,
                1.5,
            )));
        }
        if ui
            .add_enabled(
                view_window != (0..view_frames),
                egui::Button::new("－").small(),
            )
            .on_hover_text("缩小波形")
            .clicked()
        {
            *action = Some(Action::Window(zoom_window(
                &view_window,
                view_frames,
                rate,
                anchor,
                -1.5,
            )));
        }
        if view_window != (0..view_frames) && ui.small_button("显示全轨").clicked() {
            *action = Some(Action::Window(0..view_frames));
        }
    });
    let view = doc.view();
    let marks: &[Span] = if doc.show_result { &[] } else { &doc.marks };
    let selection = if doc.show_result {
        None
    } else {
        doc.selection().ok()
    };
    let wave = Timeline {
        peaks: &view.peaks,
        frames: view.plan.frames,
        window: &view.window,
        rate,
        marks,
        selection: selection.clone(),
        cursor: doc.cursor,
        editable: !doc.show_result,
    };
    if let Some(gesture) =
        wave.draw_interactive(ui, 162.0, egui::Color32::WHITE, doc.pan_mode || doc.show_result)
    {
        *action = Some(match gesture {
            Gesture::Seek(f) => Action::Seek(f),
            Gesture::Zoom(range) => Action::Window(range),
            Gesture::Select(r) => Action::Select(r),
        });
    }
    ui.add_space(4.0);
    let overview = Overview {
        peaks: &view.overview_peaks,
        frames: view.plan.frames,
        window: &view.window,
        rate,
        marks,
        selection,
        cursor: doc.cursor,
        interactive: true,
    };
    if let Some(range) = overview.draw(ui, 32.0, egui::Color32::WHITE) {
        *action = Some(Action::Window(range));
    }
    ui.horizontal(|ui| {
        if ui
            .button(if playing { "暂停" } else { "播放" })
            .on_hover_text("空格键播放或暂停")
            .clicked()
        {
            *action = Some(Action::Play);
        }
        ui.label(
            RichText::new(format!(
                "{}  /  {}",
                clock(doc.cursor, rate),
                clock(view.plan.frames, rate)
            ))
            .monospace()
            .size(13.0),
        );
    });
    ui.add_space(9.0);
    ui.separator();
    ui.add_space(5.0);
    ui.horizontal(|ui| {
        title(ui, "剪辑标记");
        hint(ui, &format!("{} 段", doc.marks.len()));
    });
    if doc.marks.is_empty() {
        hint(ui, "尚无标记。选中要删除的片段后，点击「添加剪辑标记」。");
        return;
    }
    egui::ScrollArea::vertical()
        .auto_shrink([false, true])
        .show_rows(ui, 36.0, doc.marks.len(), |ui, row_range| {
            for i in row_range {
                let mark = &doc.marks[i];
                ui.allocate_ui_with_layout(
                    vec2(ui.available_width(), 30.0),
                    egui::Layout::right_to_left(egui::Align::Center),
                    |ui| {
                        if ui.small_button("移除").clicked() {
                            *action = Some(Action::Remove(i));
                        }
                        ui.with_layout(egui::Layout::top_down_justified(egui::Align::Min), |ui| {
                            let selected = wave.selection.as_ref() == Some(mark);
                            ui.visuals_mut().selection.bg_fill = Color32::from_rgb(47, 82, 109);
                            let dur_s = (mark.end - mark.start) as f64 / f64::from(rate);
                            let range = format!(
                                "剪辑  {} – {}  ({:.2}s)",
                                clock(mark.start, rate),
                                clock(mark.end, rate),
                                dur_s
                            );
                            let text = RichText::new(range).monospace();
                            let text = if selected {
                                text.strong().color(Color32::LIGHT_BLUE)
                            } else {
                                text
                            };
                            if ui
                                .selectable_label(selected, text)
                                .on_hover_text("在原始音轨中选中此范围")
                                .clicked()
                            {
                                *action = Some(Action::Recall(i));
                            }
                        });
                    },
                );
                ui.separator();
            }
        });
}

impl eframe::App for Studio {
    fn raw_input_hook(&mut self, ctx: &Context, input: &mut egui::RawInput) {
        if self.mode == Mode::Script || !self.queued_script_events.is_empty() {
            script::order_history_input(input, &mut self.queued_script_events);
            if !self.queued_script_events.is_empty() {
                ctx.request_repaint();
            }
        }
    }

    fn update(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        self.poll();
        self.recording.poll();
        self.multitrack.poll();
        let busy = self.worker.is_some();
        let wait_to_close = busy || self.recording.working() || self.multitrack.working();
        if let Some(player) = &self.player
            && let Some(doc) = &mut self.doc
        {
            doc.cursor = player.position();
            if player.finished() {
                self.player = None;
            }
            ctx.request_repaint_after(Duration::from_millis(35));
        }
        if wait_to_close && ctx.input(|i| i.viewport().close_requested()) {
            self.recording.stop();
            self.close_after_work = true;
            self.status = "当前任务完成后将关闭窗口…".into();
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        } else if !wait_to_close && self.close_after_work {
            self.close_after_work = false;
            if self.confirm_close() {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            return;
        } else if ctx.input(|i| i.viewport().close_requested()) && !self.confirm_close() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        }
        let mut action = None;
        if !self.recording.working()
            && !self.multitrack.working()
            && let Some(path) =
                ctx.input(|i| i.raw.dropped_files.iter().find_map(|f| f.path.clone()))
        {
            if script::is_script(&path) {
                self.switch_mode(Mode::Script);
                self.script.open(ctx, path);
            } else if crate::mix_script::is_mix_script_path(&path) {
                self.switch_mode(Mode::Edit);
                self.multitrack.import_mix_script(ctx, path);
            } else if self.mode == Mode::Edit {
                let target = Some(self.multitrack.project.active_track);
                self.multitrack.import_file(ctx, path, target);
            } else if !busy {
                self.switch_mode(Mode::Audio);
                action = Some(Action::Import(path));
            }
        }
        let mut requested = self.mode;
        egui::TopBottomPanel::top("header")
            .frame(panel(PANEL, 14))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    logo(ui);
                    ui.label(RichText::new("声剪").size(23.0).strong());
                    ui.separator();
                    ui.add_enabled_ui(!self.recording.working() && !self.multitrack.working(), |ui| {
                        ui.selectable_value(&mut requested, Mode::Audio, "音频剪辑");
                        ui.selectable_value(&mut requested, Mode::Edit, "剪辑模式");
                        ui.selectable_value(&mut requested, Mode::Script, "讲稿编辑");
                        ui.selectable_value(&mut requested, Mode::Recording, "录音模式");
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if self.mode == Mode::Edit {
                            self.multitrack.header(ctx, ui);
                            return;
                        }
                        if self.mode == Mode::Script {
                            if self.script.header(ui) {
                                requested = Mode::Recording;
                            }
                            return;
                        }
                        if self.mode == Mode::Recording {
                            return;
                        }
                        if ui
                            .add_enabled(
                                !busy && self.doc.as_ref().is_some_and(|d| d.result.is_some()),
                                egui::Button::new("导出 WAV…"),
                            )
                            .clicked()
                        {
                            action = Some(Action::Export);
                        }
                        if ui
                            .add_enabled(!busy, egui::Button::new("导入音频…"))
                            .clicked()
                        {
                            action = Some(Action::Pick);
                        }
                    });
                });
            });
        self.switch_mode(requested);
        if self.mode == Mode::Edit {
            self.multitrack.show(ctx);
            return;
        }
        if self.mode == Mode::Recording {
            self.recording.show(ctx);
            return;
        }
        if self.mode == Mode::Script {
            self.script.show(ctx);
            return;
        }
        egui::TopBottomPanel::bottom("status")
            .frame(panel(PLOT, 8))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if busy {
                        ui.spinner();
                    }
                    ui.label(RichText::new(&self.status).size(12.0).color(if self.error {
                        CUT
                    } else {
                        MUTED
                    }));
                });
            });
        if let Some(doc) = &mut self.doc {
            egui::SidePanel::right("controls")
                .resizable(false)
                .exact_width(276.0)
                .frame(panel(PANEL, 16))
                .show(ctx, |ui| {
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.add_enabled_ui(!busy, |ui| controls(ui, doc, &mut action));
                        });
                });
            egui::CentralPanel::default()
                .frame(panel(BASE, 18))
                .show(ctx, |ui| {
                    ui.add_enabled_ui(!busy, |ui| {
                        editor(ui, doc, self.player.is_some(), &mut action)
                    });
                });
        } else {
            egui::CentralPanel::default()
                .frame(panel(BASE, 24))
                .show(ctx, |ui| {
                    ui.add_space((ui.available_height() * 0.32).max(0.0));
                    ui.vertical_centered(|ui| {
                        ui.label(RichText::new("导入第一条音轨").size(30.0).strong());
                        hint(ui, "将录音拖到这里，或从本机选择音频文件");
                        ui.add_space(12.0);
                        if ui
                            .add_enabled(
                                !busy,
                                egui::Button::new(RichText::new("选择音频文件…").color(PLOT))
                                    .fill(ACCENT)
                                    .min_size(vec2(156.0, 36.0)),
                            )
                            .clicked()
                        {
                            action = Some(Action::Pick);
                        }
                        hint(ui, "WAV  /  MP3  /  FLAC  /  M4A  /  OGG");
                    });
                });
        }
        if !busy
            && self.doc.is_some()
            && !ctx.wants_keyboard_input()
            && ctx.input(|i| i.key_pressed(egui::Key::Space))
        {
            action = Some(Action::Play);
        }
        if let Some(action) = action {
            if let Err(e) = self.act(ctx, action) {
                self.status = format!("{e:#}");
                self.error = true;
            }
            ctx.request_repaint();
        }
    }
}
