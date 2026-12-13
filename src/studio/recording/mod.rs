mod input;
mod intro;
#[cfg(target_os = "macos")]
mod permission;
#[cfg(test)]
mod tests;

use super::{
    ACCENT, BASE, CUT, LINE, MUTED, PANEL, PLOT, audio_file_dialog, clock, hint, panel,
    playback::Playback,
    timeline::{Gesture, Overview, Timeline, zoom_hint, zoom_window},
};
use crate::{
    audio::Track,
    edit::{Plan, Span},
};
use anyhow::{Context as _, Result, anyhow};
use eframe::egui::{
    self, Align2, Color32, Context, Event, FontId, Key, Modifiers, RichText, Stroke,
    text::LayoutJob, vec2,
};
use input::{Capture, Draft};
use std::{
    path::PathBuf,
    sync::{Arc, mpsc},
    time::Duration,
};

type Manuscript = (PathBuf, LayoutJob);

enum Finished {
    IntroLoaded(Track),
    Exported(PathBuf),
}

#[derive(Default)]
pub(super) struct Recording {
    script: Option<Manuscript>,
    offset: f32,
    reset_scroll: bool,
    draft: Option<Draft>,
    intro: Option<Arc<Track>>,
    capture: Option<Capture>,
    worker: Option<mpsc::Receiver<Result<Finished>>>,
    status: String,
    error: bool,
    permission: Option<mpsc::Receiver<bool>>,
    #[cfg(target_os = "macos")]
    pending_insert_at: Option<u64>,
    player: Option<Playback>,
    cursor: u64,
    selection: Option<Span>,
    window: Span,
    zoom_width: Option<u64>,
    pan_mode: bool,
    peaks: Vec<(i16, i16)>,
    overview_peaks: Vec<(i16, i16)>,
    peaks_version: u64,
    cached_peaks_key: (u64, Span, u64),
    cached_overview_key: (u64, u64),
}

impl Recording {
    fn has_audio(&self) -> bool {
        self.draft
            .as_ref()
            .is_some_and(|d| d.live_frames(self.capture.as_ref()) > 0)
    }

    pub fn working(&self) -> bool {
        self.worker.is_some()
    }

    fn invalidate_peaks(&mut self) {
        self.peaks_version = self.peaks_version.wrapping_add(1);
    }

    fn clear_session(&mut self) {
        self.draft = None;
        self.intro = None;
        self.player = None;
        self.cursor = 0;
        self.selection = None;
        self.window = 0..0;
        self.zoom_width = None;
        self.peaks.clear();
        self.overview_peaks.clear();
        self.invalidate_peaks();
        self.cached_peaks_key = (0, 0..0, 0);
        self.cached_overview_key = (0, 0);
    }

    fn set_window(&mut self, range: Span, total_frames: u64) {
        self.window = range;
        let width = self.window.end.saturating_sub(self.window.start);
        self.zoom_width = (width > 0 && width < total_frames).then_some(width);
    }

    pub fn load(&mut self, script: Option<Manuscript>) -> bool {
        let changed = self.script.as_ref().map(|s| &s.0) != script.as_ref().map(|s| &s.0);
        if changed && !self.confirm_leave() {
            return false;
        }
        if changed {
            self.reset_scroll = true;
            self.status.clear();
            self.error = false;
        }
        self.script = script.map(|(path, mut job)| {
            for section in &mut job.sections {
                section.format.font_id.size *= 1.22;
            }
            (path, job)
        });
        true
    }

    fn problem(&mut self, error: impl std::fmt::Display) {
        self.status = format!("{error:#}");
        self.error = true;
    }

    fn toggle(&mut self) {
        if self.capture.is_some() {
            self.stop();
            return;
        }
        let end = self.draft.as_ref().map_or(0, Draft::frames);
        self.begin_record(end);
    }

    fn begin_record(&mut self, insert_at: u64) {
        self.player = None;
        self.selection = None;
        #[cfg(target_os = "macos")]
        match permission::request() {
            Ok(Some(rx)) => {
                self.permission = Some(rx);
                self.pending_insert_at = Some(insert_at);
                self.status = "等待系统麦克风授权…".into();
                self.error = false;
                return;
            }
            Ok(None) => {}
            Err(e) => {
                self.problem(e);
                return;
            }
        }
        self.start_at(insert_at);
    }

    fn start_at(&mut self, insert_at: u64) {
        self.player = None;
        self.selection = None;
        match Capture::start(self.draft.as_ref(), insert_at) {
            Ok((capture, created)) => {
                if let Some(draft) = created {
                    self.draft = Some(draft);
                }
                self.cursor = capture.insert_at;
                self.capture = Some(capture);
                self.invalidate_peaks();
                self.status.clear();
                self.error = false;
            }
            Err(e) => self.problem(e),
        }
    }

    pub fn stop(&mut self) {
        self.player = None;
        #[cfg(target_os = "macos")]
        {
            self.pending_insert_at = None;
        }
        if self.permission.take().is_some() {
            self.status.clear();
        }
        if let Some(capture) = self.capture.take() {
            let insert_at = capture.insert_at;
            let result = match &mut self.draft {
                Some(draft) => capture.stop(draft),
                None => Ok(0),
            };
            self.invalidate_peaks();
            if let Some(draft) = &self.draft {
                let frames = draft.frames();
                if let Ok(added) = result
                    && added > 0
                {
                    self.cursor = (insert_at + added).min(frames);
                } else {
                    self.cursor = self.cursor.min(frames);
                }
                self.window =
                    follow_cursor_window(&self.window, self.zoom_width, self.cursor, frames);
            }
            match result {
                Err(e) => self.problem(e),
                Ok(_) if !self.has_audio() => {
                    self.problem("没有收到麦克风音频，请检查输入设备和系统麦克风权限")
                }
                Ok(_) => {
                    self.status = "已停止，可试听、删除选区或继续录制".into();
                    self.error = false;
                }
            }
        }
    }

    fn play_range(&mut self, start: u64, end: u64) {
        if self.capture.is_some() {
            return;
        }
        let Some(draft) = &self.draft else {
            return;
        };
        let plan = draft.plan();
        if start >= end || end > plan.frames {
            return;
        }
        self.player = None;
        match draft
            .reader(&plan, start)
            .and_then(|reader| Playback::play_reader(reader, draft.rate, draft.channels, start, end))
        {
            Ok(player) => {
                self.cursor = start;
                self.player = Some(player);
                self.error = false;
            }
            Err(e) => self.problem(e),
        }
    }

    fn toggle_play(&mut self) {
        if self.capture.is_some() {
            return;
        }
        if self.player.take().is_some() {
            return;
        }
        let Some(draft) = &self.draft else {
            return;
        };
        let frames = draft.frames();
        if frames == 0 {
            return;
        }
        let from = if self.cursor >= frames { 0 } else { self.cursor };
        self.play_range(from, frames);
    }

    fn audition_selection(&mut self) {
        if self.capture.is_some() {
            return;
        }
        let Some(range) = self.selection.clone() else {
            return;
        };
        self.play_range(range.start, range.end);
    }

    fn seek(&mut self, frame: u64) {
        if self.capture.is_some() {
            return;
        }
        let frames = self.draft.as_ref().map_or(0, Draft::frames);
        let target = frame.min(frames);
        self.selection = None;
        self.cursor = target;
        if self.player.take().is_some() && target < frames {
            self.play_range(target, frames);
        }
    }

    fn select(&mut self, range: Span) {
        if self.capture.is_some() {
            return;
        }
        self.player = None;
        let frames = self.draft.as_ref().map_or(0, Draft::frames);
        let start = range.start.min(frames);
        let end = range.end.min(frames);
        self.cursor = start;
        self.selection = (start < end).then_some(start..end);
    }

    fn delete_selection(&mut self) {
        if self.capture.is_some() {
            return;
        }
        let Some(range) = self.selection.take() else {
            return;
        };
        let Some(draft) = &mut self.draft else {
            return;
        };
        self.player = None;
        let rate = draft.rate;
        if let Err(e) = draft.delete_range(range.clone()) {
            self.problem(e);
            return;
        }
        let new_frames = draft.frames();
        self.cursor = range.start.min(new_frames);
        self.window = if new_frames == 0 {
            0..0
        } else if let Some(preferred) = self.zoom_width {
            let width = preferred.min(new_frames);
            if width >= new_frames {
                0..new_frames
            } else if self.cursor >= new_frames {
                (new_frames - width)..new_frames
            } else {
                let start = self
                    .cursor
                    .saturating_sub(width / 2)
                    .min(new_frames - width);
                start..start + width
            }
        } else {
            0..new_frames
        };
        self.invalidate_peaks();
        self.status = format!(
            "已删除 {} – {}（可撤销）",
            clock(range.start, rate),
            clock(range.end, rate)
        );
        self.error = false;
    }

    fn undo_delete(&mut self) {
        if self.capture.is_some() {
            return;
        }
        let Some(draft) = &mut self.draft else {
            return;
        };
        if !draft.can_undo() {
            return;
        }
        self.player = None;
        self.selection = None;
        if draft.undo() {
            let frames = draft.frames();
            self.cursor = self.cursor.min(frames);
            self.window =
                follow_cursor_window(&self.window, self.zoom_width, self.cursor, frames);
            self.invalidate_peaks();
            self.status = "已撤销上一次删除".into();
            self.error = false;
        }
    }

    fn sync_track_view(&mut self) -> Option<(Plan, u32, u64)> {
        let draft = self.draft.as_ref()?;
        let plan = draft.live_plan(self.capture.as_ref());
        let rate = draft.rate;
        let frames = plan.frames;
        if frames == 0 {
            self.window = 0..0;
            self.cursor = 0;
            self.selection = None;
            self.peaks.clear();
            self.overview_peaks.clear();
            self.cached_peaks_key = (self.peaks_version, 0..0, 0);
            self.cached_overview_key = (self.peaks_version, 0);
            return Some((plan, rate, 0));
        }
        if let Some(capture) = &self.capture {
            self.cursor = (capture.insert_at + capture.recorded_frames(draft)).min(frames);
            self.window = follow_cursor_window(&self.window, self.zoom_width, self.cursor, frames);
            self.selection = None;
        } else {
            self.cursor = self.cursor.min(frames);
            if self.window.is_empty() || self.window.end > frames {
                self.window =
                    follow_cursor_window(&self.window, self.zoom_width, self.cursor, frames);
            } else if self.player.is_some()
                && self.zoom_width.is_some()
                && (self.cursor < self.window.start || self.cursor > self.window.end)
            {
                let width = self.window.end - self.window.start;
                let start = self.cursor.min(frames - width);
                self.window = start..start + width;
            }
            if let Some(sel) = &self.selection
                && (sel.is_empty() || sel.end > frames)
            {
                self.selection = None;
            }
        }
        let key = (self.peaks_version, self.window.clone(), frames);
        let peaks_res = if self.cached_peaks_key != key {
            Some(draft.waveform_range(&plan, self.window.clone()))
        } else {
            None
        };
        let overview_key = (self.peaks_version, frames);
        let overview_res = if self.cached_overview_key != overview_key && self.window != (0..frames)
        {
            Some(draft.waveform_range(&plan, 0..frames))
        } else {
            None
        };
        if let Some(res) = peaks_res {
            match res {
                Ok(peaks) => {
                    self.peaks = peaks;
                    self.cached_peaks_key = key;
                }
                Err(e) => self.problem(e),
            }
        }
        if self.cached_overview_key != overview_key {
            if self.window == (0..frames) {
                self.overview_peaks = self.peaks.clone();
                self.cached_overview_key = overview_key;
            } else if let Some(res) = overview_res {
                match res {
                    Ok(peaks) => {
                        self.overview_peaks = peaks;
                        self.cached_overview_key = overview_key;
                    }
                    Err(e) => self.problem(e),
                }
            }
        }
        Some((plan, rate, frames))
    }

    fn destination(&self) -> Option<(PathBuf, bool)> {
        let stem = self
            .script
            .as_ref()
            .and_then(|(p, _)| p.file_stem())
            .and_then(|s| s.to_str())
            .unwrap_or("播客");
        let mut path = rfd::FileDialog::new()
            .set_title("导出录音")
            .add_filter("WAV 音频", &["wav"])
            .set_file_name(format!("{stem}-录音.wav"))
            .save_file()?;
        let overwrite = path.extension().is_some() && path.exists();
        if path.extension().is_none() {
            path.set_extension("wav");
        }
        Some((path, overwrite))
    }

    // A close or manuscript replacement needs a definite outcome before proceeding.
    pub fn confirm_leave(&mut self) -> bool {
        self.stop();
        if !self.has_audio() {
            self.clear_session();
            return true;
        }
        match rfd::MessageDialog::new()
            .set_title("导出本次录音？")
            .set_description(
                "本次录音尚未导出。选择“是”保存 WAV，选择“否”放弃录音，或取消以保留本次录音。",
            )
            .set_buttons(rfd::MessageButtons::YesNoCancel)
            .show()
        {
            rfd::MessageDialogResult::Yes => {
                let Some((path, overwrite)) = self.destination() else {
                    return false;
                };
                if let Err(e) =
                    self.draft
                        .as_ref()
                        .unwrap()
                        .export(&path, overwrite, self.intro.as_deref())
                {
                    self.problem(&e);
                    rfd::MessageDialog::new()
                        .set_title("录音导出失败")
                        .set_description(&self.status)
                        .show();
                    return false;
                }
            }
            rfd::MessageDialogResult::No => {}
            _ => return false,
        }
        self.clear_session();
        true
    }

    fn work(
        &mut self,
        ctx: &Context,
        status: &str,
        task: impl FnOnce() -> Result<Finished> + Send + 'static,
    ) {
        let (tx, rx) = mpsc::channel();
        self.worker = Some(rx);
        self.player = None;
        self.status = status.into();
        self.error = false;
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(task());
            ctx.request_repaint();
        });
    }

    fn load_intro(&mut self, ctx: &Context, path: PathBuf) {
        self.work(ctx, "正在读取开场音频…", move || {
            Ok(Finished::IntroLoaded(
                Track::open(&path).context("读取开场音频失败")?,
            ))
        });
    }

    fn finish(
        &mut self,
        ctx: &Context,
        destination: impl FnOnce(&Self) -> Option<(PathBuf, bool)>,
    ) {
        self.stop();
        if !self.has_audio() {
            return;
        }
        let Some((path, overwrite)) = destination(self) else {
            return;
        };
        let snapshot = self.draft.as_ref().unwrap().snapshot();
        let intro = self.intro.clone();
        self.work(ctx, "正在导出 WAV…", move || {
            snapshot.export(&path, overwrite, intro.as_deref())?;
            Ok(Finished::Exported(path))
        });
    }

    pub fn poll(&mut self) {
        if let Some(player) = &self.player {
            self.cursor = player.position();
            if player.finished() {
                self.player = None;
            }
        }
        #[cfg(target_os = "macos")]
        if let Some(rx) = &self.permission {
            match rx.try_recv() {
                Ok(true) => {
                    self.permission = None;
                    let insert_at = self
                        .pending_insert_at
                        .take()
                        .unwrap_or_else(|| self.draft.as_ref().map_or(0, Draft::frames));
                    self.start_at(insert_at);
                }
                Err(mpsc::TryRecvError::Empty) => {}
                _ => {
                    self.permission = None;
                    self.pending_insert_at = None;
                    self.problem(permission::DENIED);
                }
            }
        }
        if let Some(rx) = &self.worker {
            let result = match rx.try_recv() {
                Ok(r) => r,
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => Err(anyhow!("录音后台任务意外中断")),
            };
            self.worker = None;
            match result {
                Ok(Finished::IntroLoaded(track)) => {
                    self.intro = Some(Arc::new(track));
                    self.status.clear();
                    self.error = false;
                }
                Ok(Finished::Exported(path)) => {
                    self.clear_session();
                    self.status = format!("录音已导出到 {}", path.display());
                    self.error = false;
                }
                Err(e) => self.problem(e),
            }
        }
        if let Some(capture) = &self.capture {
            let error = capture.error();
            if error.is_some() || capture.interrupted() {
                self.stop();
                if let Some(e) = error {
                    self.problem(e);
                }
            }
        }
    }

    pub fn show(&mut self, ctx: &Context) {
        let busy = self.working() || self.permission.is_some();
        let mut toggle = record_shortcut(ctx);
        let mut insert_record = false;
        let mut finish = false;
        let mut toggle_play = false;
        let mut audition = false;
        let mut delete_sel = false;
        let mut undo = false;
        let mut gesture = None;
        let mut reset_zoom = false;
        let mut zoom_steps = 0.0_f64;

        let step = ctx.input_mut(|i| {
            i.count_and_consume_key(Modifiers::NONE, Key::ArrowDown) as f32
                - i.count_and_consume_key(Modifiers::NONE, Key::ArrowUp) as f32
        });
        let live = self.capture.is_some();
        let playing = self.player.is_some();
        if live {
            ctx.request_repaint_after(Duration::from_millis(50));
        } else if playing {
            ctx.request_repaint_after(Duration::from_millis(35));
        } else if self.permission.is_some() {
            ctx.request_repaint_after(Duration::from_millis(75));
        }

        let track_info = self.sync_track_view();
        let (track_rate, track_frames) = track_info
            .as_ref()
            .map_or((0, 0), |(_, rate, frames)| (*rate, *frames));
        let has_audio = track_frames > 0;
        let can_undo = self.draft.as_ref().is_some_and(Draft::can_undo);
        let can_edit = !live && !busy;

        if can_edit && !ctx.wants_keyboard_input() {
            ctx.input_mut(|i| {
                if has_audio && i.consume_key(Modifiers::NONE, Key::Space) {
                    toggle_play = true;
                }
                if self.selection.is_some()
                    && (i.consume_key(Modifiers::NONE, Key::Delete)
                        || i.consume_key(Modifiers::NONE, Key::Backspace))
                {
                    delete_sel = true;
                }
                if can_undo && i.consume_key(Modifiers::COMMAND, Key::Z) {
                    undo = true;
                }
                if self.selection.is_some() && i.consume_key(Modifiers::NONE, Key::Escape) {
                    self.selection = None;
                }
            });
        }

        egui::TopBottomPanel::bottom("recording-controls")
            .frame(panel(PANEL, 14))
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(
                            can_edit && has_audio,
                            egui::Button::new(if playing { "暂停" } else { "播放" }),
                        )
                        .on_hover_text("从播放头位置播放或暂停（空格键）")
                        .clicked()
                    {
                        toggle_play = true;
                    }
                    let cursor_text = if has_audio {
                        format!(
                            "{}  /  {}",
                            clock(self.cursor, track_rate),
                            clock(track_frames, track_rate)
                        )
                    } else {
                        "00:00.000  /  00:00.000".into()
                    };
                    ui.label(RichText::new(cursor_text).monospace().size(13.0));
                    ui.separator();
                    ui.add_enabled_ui(can_edit && has_audio, |ui| {
                        ui.selectable_value(&mut self.pan_mode, false, "拖选")
                            .on_hover_text("在波形上按住拖选要试听或删除的范围");
                        ui.selectable_value(&mut self.pan_mode, true, "拖动")
                            .on_hover_text(
                                "在波形上按住拖拽滑动音轨定位（拖选模式下也可拖底部预览框、时间尺或按住 Alt/Option 拖拽）",
                            );
                    });
                    ui.separator();
                    let has_sel = self.selection.is_some();
                    if ui
                        .add_enabled(can_edit && has_sel, egui::Button::new("试听选区"))
                        .on_hover_text("仅播放选中的音频范围")
                        .clicked()
                    {
                        audition = true;
                    }
                    if ui
                        .add_enabled(
                            can_edit && has_sel,
                            egui::Button::new(RichText::new("删除选中范围").color(if can_edit && has_sel {
                                CUT
                            } else {
                                MUTED
                            })),
                        )
                        .on_hover_text("删除当前选中的音频片段（Delete / Backspace）")
                        .clicked()
                    {
                        delete_sel = true;
                    }
                    if can_undo
                        && ui
                            .add_enabled(can_edit, egui::Button::new("撤销删除"))
                            .on_hover_text(format!(
                                "恢复上一次删除的片段（{}）",
                                ctx.format_shortcut(&egui::KeyboardShortcut::new(
                                    Modifiers::COMMAND,
                                    Key::Z
                                ))
                            ))
                            .clicked()
                    {
                        undo = true;
                    }
                    if let Some(sel) = &self.selection
                        && has_audio
                    {
                        hint(
                            ui,
                            &format!(
                                "选区 {} – {}（{}）",
                                clock(sel.start, track_rate),
                                clock(sel.end, track_rate),
                                clock(sel.end - sel.start, track_rate),
                            ),
                        );
                    } else if !live {
                        hint(ui, "单击定位播放，拖选可删除重录");
                    }
                    if can_edit && has_audio {
                        ui.separator();
                        hint(ui, zoom_hint(ctx));
                        if ui
                            .small_button("＋")
                            .on_hover_text("放大波形")
                            .clicked()
                        {
                            zoom_steps += 1.5;
                        }
                        if ui
                            .add_enabled(
                                self.window != (0..track_frames),
                                egui::Button::new("－").small(),
                            )
                            .on_hover_text("缩小波形")
                            .clicked()
                        {
                            zoom_steps -= 1.5;
                        }
                        if self.window != (0..track_frames)
                            && ui.small_button("显示全轨").clicked()
                        {
                            reset_zoom = true;
                        }
                    }
                });

                ui.add_space(4.0);
                if has_audio {
                    let live_insert_highlight = self.capture.as_ref().and_then(|cap| {
                        let draft = self.draft.as_ref()?;
                        let recorded = cap.recorded_frames(draft);
                        (cap.insert_at < draft.frames() && recorded > 0)
                            .then_some(cap.insert_at..cap.insert_at + recorded)
                    });
                    let live_sel = if live {
                        live_insert_highlight
                    } else {
                        self.selection.clone()
                    };
                    let wave = Timeline {
                        peaks: &self.peaks,
                        frames: track_frames,
                        window: &self.window,
                        rate: track_rate,
                        marks: &[],
                        selection: live_sel.clone(),
                        cursor: self.cursor,
                        editable: can_edit,
                    };
                    let head_color = if live { CUT } else { Color32::WHITE };
                    if let Some(g) = wave.draw_interactive(ui, 102.0, head_color, self.pan_mode)
                        && can_edit
                    {
                        gesture = Some(g);
                    }
                    ui.add_space(4.0);
                    let overview = Overview {
                        peaks: &self.overview_peaks,
                        frames: track_frames,
                        window: &self.window,
                        rate: track_rate,
                        marks: &[],
                        selection: live_sel,
                        cursor: self.cursor,
                        interactive: can_edit,
                    };
                    if let Some(range) = overview.draw(ui, 30.0, head_color)
                        && can_edit
                    {
                        gesture = Some(Gesture::Zoom(range));
                    }
                } else {
                    draw_empty_track(
                        ui,
                        102.0,
                        if live {
                            "正在等待麦克风输入…"
                        } else {
                            "点击「开始录制」或按 R 录音，当前音轨波形将在此实时显示"
                        },
                    );
                }

                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    let label = if live {
                        "停止录制"
                    } else if has_audio {
                        "继续录制"
                    } else {
                        "开始录制"
                    };
                    toggle |= ui
                        .add_enabled(
                            !busy,
                            egui::Button::new(
                                RichText::new(format!("{label}  R")).strong().color(PLOT),
                            )
                            .fill(if live { CUT } else { ACCENT })
                            .min_size(vec2(125., 36.)),
                        )
                        .clicked();
                    if can_edit
                        && has_audio
                        && self.cursor < track_frames
                        && ui
                            .add(
                                egui::Button::new("从光标处插入录制").min_size(vec2(126., 36.)),
                            )
                            .on_hover_text("在当前播放头位置插入新录音，保留后续音频")
                            .clicked()
                    {
                        insert_record = true;
                    }
                    finish = ui
                        .add_enabled(
                            !busy && (live || has_audio),
                            egui::Button::new("完成并导出…").min_size(vec2(110., 36.)),
                        )
                        .clicked();
                    let elapsed = self
                        .draft
                        .as_ref()
                        .map(|d| {
                            let intro_frames = self
                                .intro
                                .as_deref()
                                .map_or(0, |t| intro::frames_at_rate(t, d.rate));
                            clock(track_frames.saturating_add(intro_frames), d.rate)
                        })
                        .or_else(|| self.intro.as_ref().map(|t| clock(t.frames, t.rate)))
                        .unwrap_or_else(|| "00:00.000".into());
                    ui.label(RichText::new(elapsed).monospace().size(19.))
                        .on_hover_text("录音总时长（含开场）");
                    if let Some(capture) = &self.capture {
                        ui.label(RichText::new("录制中").color(CUT));
                        ui.add(egui::ProgressBar::new(capture.level().sqrt()).desired_width(72.))
                            .on_hover_text("麦克风输入电平");
                        hint(ui, &capture.device_name);
                    } else if busy {
                        ui.spinner();
                    }
                });
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(can_edit, egui::Button::new("选择开场…"))
                        .clicked()
                        && let Some(path) = audio_file_dialog("选择开场音频").pick_file()
                    {
                        self.load_intro(ctx, path);
                    }
                    if self.intro.is_some()
                        && ui
                            .add_enabled(can_edit, egui::Button::new("移除开场"))
                            .clicked()
                    {
                        self.intro = None;
                        self.status.clear();
                        self.error = false;
                    }
                    if let Some(track) = &self.intro {
                        hint(ui, &clock(track.frames, track.rate));
                        ui.add(
                            egui::Label::new(
                                track.path.file_name().unwrap_or_default().to_string_lossy(),
                            )
                            .truncate(),
                        )
                        .on_hover_text(track.path.display().to_string());
                    }
                });
                if !self.status.is_empty() {
                    ui.colored_label(if self.error { CUT } else { MUTED }, &self.status);
                }
            });

        egui::CentralPanel::default()
            .frame(panel(BASE, 22))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    hint(ui, "↑ ↓  滚动讲稿");
                    if let Some((path, _)) = &self.script {
                        ui.separator();
                        ui.add(
                            egui::Label::new(
                                path.file_name().unwrap_or_default().to_string_lossy(),
                            )
                            .truncate(),
                        );
                    }
                });
                ui.separator();
                let Some((_, job)) = &self.script else {
                    hint(
                        ui,
                        "可直接录音，也可在讲稿编辑页点击「用此稿录音」载入讲稿。",
                    );
                    return;
                };
                let mut scroll = egui::ScrollArea::vertical()
                    .id_salt("recording-manuscript")
                    .auto_shrink([false, false]);
                if self.reset_scroll || step != 0. {
                    let from = if self.reset_scroll { 0. } else { self.offset };
                    scroll = scroll.vertical_scroll_offset((from + step * 72.).max(0.));
                    self.reset_scroll = false;
                }
                self.offset = scroll
                    .show(ui, |ui| {
                        ui.add(egui::Label::new(job.clone()).wrap().selectable(false));
                    })
                    .state
                    .offset
                    .y;
            });

        if !busy && !self.working() {
            let mut acted = true;
            if finish {
                self.finish(ctx, Self::destination);
            } else if toggle {
                self.toggle();
            } else if insert_record {
                self.begin_record(self.cursor);
            } else if delete_sel {
                self.delete_selection();
            } else if undo {
                self.undo_delete();
            } else if audition {
                self.audition_selection();
            } else if toggle_play {
                self.toggle_play();
            } else if reset_zoom {
                self.set_window(0..track_frames, track_frames);
            } else if zoom_steps != 0.0 && has_audio {
                let anchor = if (self.window.start..=self.window.end).contains(&self.cursor)
                    && !self.window.is_empty()
                {
                    (self.cursor - self.window.start) as f64
                        / (self.window.end - self.window.start) as f64
                } else {
                    0.5
                };
                let next = zoom_window(&self.window, track_frames, track_rate, anchor, zoom_steps);
                self.set_window(next, track_frames);
            } else if let Some(g) = gesture {
                match g {
                    Gesture::Seek(f) => self.seek(f),
                    Gesture::Select(r) => self.select(r),
                    Gesture::Zoom(range) => self.set_window(range, track_frames),
                }
            } else {
                acted = false;
            }
            if acted {
                ctx.request_repaint();
            }
        }
    }
}

fn follow_cursor_window(current: &Span, zoom_width: Option<u64>, cursor: u64, total: u64) -> Span {
    if total == 0 {
        return 0..0;
    }
    let Some(preferred) = zoom_width else {
        return 0..total;
    };
    let width = preferred.min(total);
    if width >= total {
        return 0..total;
    }
    if cursor >= total {
        return (total - width)..total;
    }
    let right_margin = width / 5;
    let cur_width = current.end.saturating_sub(current.start);
    if cur_width == width
        && current.end <= total
        && cursor >= current.start
        && cursor <= current.end.saturating_sub(right_margin)
    {
        return current.clone();
    }
    let end = cursor.saturating_add(right_margin).min(total);
    let start = end.saturating_sub(width);
    start..start + width
}

fn draw_empty_track(ui: &mut egui::Ui, height: f32, message: &str) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 5, PLOT);
    let mid = rect.center().y;
    painter.hline(
        (rect.left() + 8.0)..=(rect.right() - 8.0),
        mid,
        Stroke::new(1.0_f32, LINE),
    );
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        message,
        FontId::proportional(13.0),
        MUTED,
    );
}

fn record_shortcut(ctx: &Context) -> bool {
    ctx.input_mut(|i| {
        let mut toggle = false;
        i.events.retain(|e| {
            if let Event::Key {
                key: Key::R,
                pressed: true,
                repeat,
                modifiers,
                ..
            } = e
                && modifiers.is_none()
            {
                toggle |= !repeat;
                return false;
            }
            true
        });
        toggle
    })
}
