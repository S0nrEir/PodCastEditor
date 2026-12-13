pub mod asset;
pub mod canvas;
pub mod inspector;
pub mod mixer;
pub mod model;

#[cfg(test)]
mod tests;

use super::{
    ACCENT, BASE, CUT, MUTED, PANEL, PLOT, clock, hint, panel,
    timeline::zoom_hint,
};
use anyhow::{Result, anyhow};
use asset::{AudioAsset, PROJECT_RATE};
use canvas::{CanvasEvent, CanvasState, timeline_extent, zoom_window_frames};
use eframe::egui::{self, Context, Key, RichText, Ui};
use inspector::{InspectorAction, InspectorState};
use mixer::{MixPlan, MultitrackPlayback, export_mix};
use model::{ClipRef, Project};
use std::{
    path::PathBuf,
    sync::{Arc, mpsc},
    time::Duration,
};

fn multitrack_audio_dialog(title: &str) -> rfd::FileDialog {
    rfd::FileDialog::new()
        .set_title(title)
        .add_filter("MP3 / WAV 音频", &["mp3", "wav"])
        .add_filter(
            "所有支持音频",
            &["mp3", "wav", "flac", "m4a", "aac", "ogg", "aiff"],
        )
        .add_filter("所有文件", &["*"])
}

fn mix_script_dialog(title: &str) -> rfd::FileDialog {
    rfd::FileDialog::new()
        .set_title(title)
        .add_filter("配乐编排 JSON", &["json"])
        .add_filter("所有文件", &["*"])
}

enum Finished {
    Imported {
        asset: Arc<AudioAsset>,
        target_track: Option<u64>,
    },
    MixLoaded(crate::mix_script::CompiledMix),
    Exported(PathBuf),
}

pub(super) struct Multitrack {
    pub project: Project,
    pub view_start: u64,
    pub view_frames: u64,
    pub cursor: u64,
    pub snap_enabled: bool,
    pub pan_mode: bool,
    pub ripple_mode: bool,
    canvas: CanvasState,
    inspector: InspectorState,
    worker: Option<mpsc::Receiver<Result<Finished>>>,
    player: Option<MultitrackPlayback>,
    status: String,
    error: bool,
}

impl Default for Multitrack {
    fn default() -> Self {
        Self {
            project: Project::new(),
            view_start: 0,
            view_frames: 60 * u64::from(PROJECT_RATE),
            cursor: 0,
            snap_enabled: true,
            pan_mode: false,
            ripple_mode: false,
            canvas: CanvasState::default(),
            inspector: InspectorState::default(),
            worker: None,
            player: None,
            status: "剪辑模式就绪：导入 MP3/WAV 音频开始多轨剪辑".into(),
            error: false,
        }
    }
}

impl Multitrack {
    pub fn working(&self) -> bool {
        self.worker.is_some()
    }

    pub fn stop_playback(&mut self) {
        self.player = None;
    }

    pub fn poll(&mut self) {
        let Some(rx) = &self.worker else {
            return;
        };
        let result = match rx.try_recv() {
            Ok(v) => v,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err(anyhow!("后台任务意外结束")),
        };
        self.worker = None;
        match result {
            Ok(Finished::Imported {
                asset,
                target_track,
            }) => {
                let was_empty = !self.project.has_clips();
                let name = asset.name.clone();
                let dur = clock(asset.frames, PROJECT_RATE);
                let rate = asset.original_rate;
                let ch = asset.original_channels;
                self.project
                    .register_and_place_asset(asset, target_track, None);
                if was_empty {
                    self.fit_all();
                } else {
                    let extent = timeline_extent(&self.project, self.view_start, self.view_frames);
                    if self.view_start + self.view_frames > extent {
                        self.view_start = extent.saturating_sub(self.view_frames);
                    }
                }
                self.error = false;
                self.status = format!("已导入 {name}（{dur} · 原格式 {rate} Hz / {ch} 声道）");
            }
            Ok(Finished::MixLoaded(compiled)) => {
                self.player = None;
                self.project = compiled.project;
                self.cursor = 0;
                self.fit_all();
                let r = &compiled.report;
                self.error = false;
                self.status = format!(
                    "已加载编排：成片 {}（切开 {} 处、BGM {} 段、独立插乐 {} 段）",
                    clock(r.final_frames, PROJECT_RATE),
                    r.splits.len(),
                    r.bgms.len(),
                    r.direct_count
                );
            }
            Ok(Finished::Exported(path)) => {
                self.error = false;
                self.status = format!("多轨混音已导出到 {}", path.display());
            }
            Err(e) => {
                self.error = true;
                self.status = format!("{e:#}");
            }
        }
    }

    pub fn fit_all(&mut self) {
        let total = self.project.total_frames();
        self.view_start = 0;
        self.view_frames = if total == 0 {
            60 * u64::from(PROJECT_RATE)
        } else {
            total + (total / 10).max(5 * u64::from(PROJECT_RATE))
        };
    }

    fn start_work(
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

    pub fn import_file(&mut self, ctx: &Context, path: PathBuf, target_track: Option<u64>) {
        if self.working() {
            return;
        }
        let asset_id = self.project.alloc_id();
        self.start_work(ctx, "正在解码并转换音频到多轨时间轴…", move || {
            let asset = Arc::new(AudioAsset::open(asset_id, &path)?);
            Ok(Finished::Imported {
                asset,
                target_track,
            })
        });
    }

    fn pick_and_import(&mut self, ctx: &Context, target_track: Option<u64>) {
        if self.working() {
            return;
        }
        if let Some(path) = multitrack_audio_dialog("导入音频到多轨剪辑").pick_file() {
            self.import_file(ctx, path, target_track);
        }
    }

    pub fn import_mix_script(&mut self, ctx: &Context, path: PathBuf) {
        if self.working() {
            return;
        }
        self.start_work(ctx, "正在解析配乐编排并展开多轨时间轴…", move || {
            let compiled = crate::mix_script::compile_file(&path)?;
            Ok(Finished::MixLoaded(compiled))
        });
    }

    fn pick_and_import_mix_script(&mut self, ctx: &Context) {
        if self.working() {
            return;
        }
        if let Some(path) = mix_script_dialog("导入 AI 配乐编排 (.mix.json)").pick_file() {
            self.import_mix_script(ctx, path);
        }
    }

    fn export_dialog(&mut self, ctx: &Context) {
        if self.working() || !self.project.has_clips() {
            return;
        }
        let total = self.project.total_frames();
        let plan = match MixPlan::build(&self.project, 0, total) {
            Ok(p) => p,
            Err(e) => {
                self.error = true;
                self.status = format!("{e:#}");
                return;
            }
        };
        let Some(mut path) = rfd::FileDialog::new()
            .set_title("导出多轨混音 WAV")
            .add_filter("WAV 音频", &["wav"])
            .set_file_name("播客混音-剪辑.wav")
            .save_file()
        else {
            return;
        };
        let overwrite = path.extension().is_some() && path.try_exists().unwrap_or(false);
        if path.extension().is_none() {
            path.set_extension("wav");
        }
        self.start_work(ctx, "正在渲染并导出多轨混音 WAV…", move || {
            export_mix(plan, &path, overwrite)?;
            Ok(Finished::Exported(path))
        });
    }

    fn toggle_play(&mut self) {
        if self.player.take().is_some() {
            return;
        }
        let total = self.project.total_frames();
        if total == 0 {
            self.error = false;
            self.status = "请先导入音频后再试听".into();
            return;
        }
        let from = if self.cursor >= total { 0 } else { self.cursor };
        match MixPlan::build(&self.project, from, total).and_then(MultitrackPlayback::play) {
            Ok(p) => {
                self.cursor = from;
                self.player = Some(p);
                self.error = false;
            }
            Err(e) => {
                self.error = true;
                self.status = format!("{e:#}");
            }
        }
    }

    fn set_ok(&mut self, msg: impl Into<String>) {
        self.error = false;
        self.status = msg.into();
    }

    fn set_err(&mut self, err: impl std::fmt::Display) {
        self.error = true;
        self.status = format!("{err:#}");
    }

    fn perform_split_at_playhead(&mut self) {
        let Some(target) = self.project.find_splittable_clip(self.cursor) else {
            self.set_err("播放头未位于任何片段内部，请先单击音频片段中间定位播放头");
            return;
        };
        self.stop_playback();
        match self.project.split_clip(target, self.cursor) {
            Ok(_) => self.set_ok(format!(
                "已在 {} 处将片段切分为两段",
                clock(self.cursor, PROJECT_RATE)
            )),
            Err(e) => self.set_err(e),
        }
    }

    fn perform_delete(&mut self, cref: ClipRef, ripple: bool) {
        self.stop_playback();
        let res = if ripple {
            self.project.ripple_delete_clip(cref)
        } else {
            self.project.delete_clip(cref)
        };
        match res {
            Ok(()) => self.set_ok(if ripple {
                "已删除片段并将后续片段前移衔接"
            } else {
                "已删除选中片段"
            }),
            Err(e) => self.set_err(e),
        }
    }

    fn perform_close_gap(&mut self, cref: ClipRef) {
        self.stop_playback();
        match self.project.close_gap_before(cref) {
            Ok(0) => self.set_ok("该片段前面已无间隙"),
            Ok(gap) => self.set_ok(format!(
                "已消除前间隙 {} 并前移衔接",
                clock(gap, PROJECT_RATE)
            )),
            Err(e) => self.set_err(e),
        }
    }

    fn perform_insert_gap(&mut self, track_id: u64, at_frame: u64, gap_frames: u64) {
        self.stop_playback();
        match self.project.insert_gap(track_id, at_frame, gap_frames) {
            Ok(()) => {
                let sec = gap_frames as f32 / PROJECT_RATE as f32;
                let tname = self
                    .project
                    .track(track_id)
                    .map(|t| t.name.clone())
                    .unwrap_or_else(|| "当前音轨".into());
                self.set_ok(format!(
                    "已在「{tname}」{} 处空出 {sec:.1} 秒留白，后续片段已自动后移",
                    clock(at_frame, PROJECT_RATE)
                ));
            }
            Err(e) => self.set_err(e),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn perform_music_break(
        &mut self,
        voice_track_id: u64,
        music_clip: ClipRef,
        at_frame: u64,
        gap_frames: u64,
        swell_frames: u64,
        fade_out_frames: u64,
        end_gain: f32,
    ) {
        self.stop_playback();
        match self.project.insert_music_break(
            voice_track_id,
            music_clip,
            at_frame,
            gap_frames,
            swell_frames,
            fade_out_frames,
            1.0,
            end_gain,
        ) {
            Ok(()) => {
                let sec = gap_frames as f32 / PROJECT_RATE as f32;
                self.set_ok(format!(
                    "已完成一键插乐：人声空出 {sec:.1} 秒，配乐已自动设置渐强与淡出"
                ));
            }
            Err(e) => self.set_err(e),
        }
    }

    /// Top-right header controls rendered inside Studio's shared header bar (right-to-left).
    pub fn header(&mut self, ctx: &Context, ui: &mut Ui) {
        let busy = self.working();
        if ui
            .add_enabled(
                !busy && self.project.has_clips(),
                egui::Button::new("导出 WAV…"),
            )
            .clicked()
        {
            self.export_dialog(ctx);
        }
        if ui
            .add_enabled(!busy, egui::Button::new("导入音频…"))
            .clicked()
        {
            self.pick_and_import(ctx, Some(self.project.active_track));
        }
        if ui
            .add_enabled(!busy, egui::Button::new("导入编排…"))
            .on_hover_text("导入 AI 生成的 .mix.json 编排文件，一键展开多轨时间轴与音量包络")
            .clicked()
        {
            self.pick_and_import_mix_script(ctx);
        }
        ui.separator();
        if ui
            .add_enabled(!busy && self.project.can_redo(), egui::Button::new("重做"))
            .on_hover_text("Ctrl+Y / Ctrl+Shift+Z")
            .clicked()
        {
            self.stop_playback();
            if self.project.redo() {
                self.set_ok("已重做");
            }
        }
        if ui
            .add_enabled(!busy && self.project.can_undo(), egui::Button::new("撤销"))
            .on_hover_text("Ctrl+Z")
            .clicked()
        {
            self.stop_playback();
            if self.project.undo() {
                self.set_ok("已撤销");
            }
        }
    }

    pub fn show(&mut self, ctx: &Context) {
        if let Some(player) = &self.player {
            self.cursor = player.position();
            if player.finished() {
                self.player = None;
            }
            ctx.request_repaint_after(Duration::from_millis(35));
        }

        let busy = self.working();

        // Bottom status bar
        egui::TopBottomPanel::bottom("multitrack_status")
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

        // Right Inspector panel
        let mut inspector_action = None;
        egui::SidePanel::right("multitrack_inspector")
            .resizable(false)
            .exact_width(304.0)
            .frame(panel(PANEL, 14))
            .show(ctx, |ui| {
                ui.add_enabled_ui(!busy, |ui| {
                    self.inspector
                        .draw(ui, &mut self.project, self.cursor, &mut inspector_action);
                });
            });

        // Central Panel: Toolbar + Multitrack Timeline Canvas
        let mut canvas_event = None;
        egui::CentralPanel::default()
            .frame(panel(BASE, 12))
            .show(ctx, |ui| {
                ui.add_enabled_ui(!busy, |ui| {
                    self.draw_toolbar(ui);
                    ui.add_space(6.0);
                    self.canvas.draw(
                        ui,
                        &mut self.project,
                        &mut self.view_start,
                        &mut self.view_frames,
                        &mut self.cursor,
                        self.snap_enabled,
                        self.pan_mode,
                        self.ripple_mode,
                        &mut canvas_event,
                    );
                });
            });

        // Process inspector actions
        if let Some(act) = inspector_action {
            match act {
                InspectorAction::SplitAtPlayhead => self.perform_split_at_playhead(),
                InspectorAction::DeleteClip(cref) => self.perform_delete(cref, false),
                InspectorAction::RippleDeleteClip(cref) => self.perform_delete(cref, true),
                InspectorAction::CloseGapBefore(cref) => self.perform_close_gap(cref),
                InspectorAction::InsertGap {
                    track_id,
                    at_frame,
                    gap_frames,
                } => self.perform_insert_gap(track_id, at_frame, gap_frames),
                InspectorAction::InsertMusicBreak {
                    voice_track_id,
                    music_clip,
                    at_frame,
                    gap_frames,
                    swell_frames,
                    fade_out_frames,
                    end_gain,
                } => self.perform_music_break(
                    voice_track_id,
                    music_clip,
                    at_frame,
                    gap_frames,
                    swell_frames,
                    fade_out_frames,
                    end_gain,
                ),
                InspectorAction::ImportToActiveTrack => {
                    self.pick_and_import(ctx, Some(self.project.active_track));
                }
                InspectorAction::AddTrack => {
                    self.project.add_track(None);
                    self.set_ok(format!("已新建音轨，共 {} 条", self.project.tracks.len()));
                }
                InspectorAction::Mutated(msg) => {
                    self.stop_playback();
                    self.set_ok(msg);
                }
            }
        }

        // Process canvas events
        if let Some(ev) = canvas_event {
            match ev {
                CanvasEvent::AddTrack => {
                    self.project.add_track(None);
                    self.set_ok(format!("已新建音轨，共 {} 条", self.project.tracks.len()));
                }
                CanvasEvent::RemoveTrack(tid) => {
                    self.stop_playback();
                    match self.project.remove_track(tid) {
                        Ok(()) => self.set_ok("已删除音轨"),
                        Err(e) => self.set_err(e),
                    }
                }
                CanvasEvent::ImportToTrack(tid) => {
                    self.project.active_track = tid;
                    self.pick_and_import(ctx, Some(tid));
                }
                CanvasEvent::Seek(f) => {
                    self.stop_playback();
                    self.cursor = f;
                }
                CanvasEvent::SplitClipAt { clip, frame } => {
                    self.stop_playback();
                    match self.project.split_clip(clip, frame) {
                        Ok(_) => self.set_ok(format!(
                            "已在 {} 处切分片段",
                            clock(frame, PROJECT_RATE)
                        )),
                        Err(e) => self.set_err(e),
                    }
                }
                CanvasEvent::DeleteClip(cref) => self.perform_delete(cref, false),
                CanvasEvent::RippleDeleteClip(cref) => self.perform_delete(cref, true),
                CanvasEvent::CloseGapBefore(cref) => self.perform_close_gap(cref),
                CanvasEvent::InsertGapAt { track_id, frame } => {
                    let gap_frames = (self.inspector.gap_duration_sec.max(0.1)
                        * PROJECT_RATE as f32)
                        .round() as u64;
                    self.perform_insert_gap(track_id, frame, gap_frames);
                }
                CanvasEvent::SetClipVolume { clip, gain } => {
                    self.stop_playback();
                    self.project.push_undo();
                    if let Some(c) = self.project.clip_mut(clip) {
                        c.volume = gain;
                    }
                    self.set_ok(format!("已设片段音量为 {:.0}%", gain * 100.0));
                }
                CanvasEvent::AddKeyframeAt { clip, offset, gain } => {
                    self.stop_playback();
                    self.project.push_undo();
                    if let Some(c) = self.project.clip_mut(clip) {
                        c.upsert_envelope_point(offset, gain);
                    }
                    self.set_ok(format!(
                        "已添加音量关键帧：{} · {:.0}%",
                        clock(offset, PROJECT_RATE),
                        gain * 100.0
                    ));
                }
                CanvasEvent::Mutated(msg) => {
                    self.stop_playback();
                    self.set_ok(msg);
                }
            }
        }

        // Keyboard shortcuts
        if !busy && !ctx.wants_keyboard_input() {
            self.handle_shortcuts(ctx);
        }
    }

    fn draw_toolbar(&mut self, ui: &mut Ui) {
        let total = self.project.total_frames();
        let extent = timeline_extent(&self.project, self.view_start, self.view_frames);
        let playing = self.player.is_some();

        ui.horizontal_wrapped(|ui| {
            // Transport
            if ui
                .button(if playing { "⏸ 暂停" } else { "▶ 播放" })
                .on_hover_text("空格键播放或暂停多轨混音")
                .clicked()
            {
                self.toggle_play();
            }
            if ui
                .small_button("⏮")
                .on_hover_text("回到开头 (Home)")
                .clicked()
            {
                self.stop_playback();
                self.cursor = 0;
            }
            ui.label(
                RichText::new(format!(
                    "{}  /  {}",
                    clock(self.cursor, PROJECT_RATE),
                    clock(total, PROJECT_RATE)
                ))
                .monospace()
                .size(13.0),
            );

            ui.separator();

            // Core editing actions
            let can_split = self.project.find_splittable_clip(self.cursor).is_some();
            if ui
                .add_enabled(can_split, egui::Button::new("✂ 切分"))
                .on_hover_text("在播放头位置把片段切成两段 (S)")
                .clicked()
            {
                self.perform_split_at_playhead();
            }

            let sel = self.project.selected_clip;
            if ui
                .add_enabled(sel.is_some(), egui::Button::new("删除"))
                .on_hover_text("删除选中片段 (Delete)")
                .clicked()
                && let Some(cref) = sel
            {
                self.perform_delete(cref, false);
            }
            if ui
                .add_enabled(
                    sel.is_some(),
                    egui::Button::new(RichText::new("删除并衔接").color(ACCENT)),
                )
                .on_hover_text("删除气口片段并将后续片段自动前移衔接 (Shift+Delete)")
                .clicked()
                && let Some(cref) = sel
            {
                self.perform_delete(cref, true);
            }
            if ui
                .add_enabled(
                    self.project.has_clips(),
                    egui::Button::new(format!(
                        "⏸ 空出 {:.0}s",
                        self.inspector.gap_duration_sec
                    )),
                )
                .on_hover_text("在播放头处自动切开当前音轨并后移后续片段，方便无间隙口录中间插入音乐")
                .clicked()
            {
                let gap_frames = (self.inspector.gap_duration_sec.max(0.1)
                    * PROJECT_RATE as f32)
                    .round() as u64;
                self.perform_insert_gap(self.project.active_track, self.cursor, gap_frames);
            }

            ui.separator();

            // Interaction toggles
            ui.toggle_value(&mut self.snap_enabled, "🧲 吸附")
                .on_hover_text("拖动片段时自动吸附到相邻片段边界与播放头");
            ui.toggle_value(&mut self.ripple_mode, "🔗 联动后移")
                .on_hover_text("开启后（或拖动时按住 Shift），拖动片段会带动同轨后续所有片段一起移动");
            ui.toggle_value(&mut self.pan_mode, "🤚 拖动视图")
                .on_hover_text("开启后在轨道上直接按住左右拖拽平移时间轴（也可按住 Alt 拖动或拖动底部缩略条）");

            ui.separator();

            // Zoom controls
            hint(ui, zoom_hint(ui.ctx()));
            let anchor = if self.cursor >= self.view_start
                && self.cursor <= self.view_start.saturating_add(self.view_frames)
                && self.view_frames > 0
            {
                (self.cursor - self.view_start) as f64 / self.view_frames as f64
            } else {
                0.5
            };
            if ui.small_button("＋").on_hover_text("放大时间轴").clicked() {
                let (ns, nf) = zoom_window_frames(self.view_start, self.view_frames, extent, anchor, 1.5);
                self.view_start = ns;
                self.view_frames = nf;
            }
            if ui
                .add_enabled(self.view_frames < extent, egui::Button::new("－").small())
                .on_hover_text("缩小时间轴")
                .clicked()
            {
                let (ns, nf) = zoom_window_frames(self.view_start, self.view_frames, extent, anchor, -1.5);
                self.view_start = ns;
                self.view_frames = nf;
            }
            if ui.small_button("显示全轨").clicked() {
                self.fit_all();
            }
        });
    }

    fn handle_shortcuts(&mut self, ctx: &Context) {
        let (space, split_key, delete_regular, delete_ripple, undo, redo, home) = ctx.input_mut(|i| {
            let space = i.consume_key(egui::Modifiers::NONE, Key::Space);
            let split_key = i.consume_key(egui::Modifiers::NONE, Key::S);
            let delete_ripple = i.consume_key(egui::Modifiers::SHIFT, Key::Delete)
                || i.consume_key(egui::Modifiers::SHIFT, Key::Backspace);
            let delete_regular = i.consume_key(egui::Modifiers::NONE, Key::Delete)
                || i.consume_key(egui::Modifiers::NONE, Key::Backspace);
            let redo = i.consume_key(egui::Modifiers::COMMAND | egui::Modifiers::SHIFT, Key::Z)
                || i.consume_key(egui::Modifiers::COMMAND, Key::Y);
            let undo = i.consume_key(egui::Modifiers::COMMAND, Key::Z);
            let home = i.consume_key(egui::Modifiers::NONE, Key::Home);
            (
                space,
                split_key,
                delete_regular,
                delete_ripple,
                undo,
                redo,
                home,
            )
        });

        if space {
            self.toggle_play();
        } else if split_key {
            self.perform_split_at_playhead();
        } else if delete_ripple
            && let Some(cref) = self.project.selected_clip
        {
            self.perform_delete(cref, true);
        } else if delete_regular
            && let Some(cref) = self.project.selected_clip
        {
            self.perform_delete(cref, false);
        } else if undo {
            self.stop_playback();
            if self.project.undo() {
                self.set_ok("已撤销");
            }
        } else if redo {
            self.stop_playback();
            if self.project.redo() {
                self.set_ok("已重做");
            }
        } else if home {
            self.stop_playback();
            self.cursor = 0;
        }
    }
}
