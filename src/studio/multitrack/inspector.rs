use super::{
    asset::PROJECT_RATE,
    model::{ClipRef, FadeCurve, MAX_GAIN, Project, gain_to_db_label},
};
use crate::studio::{ACCENT, CUT, LINE, MUTED, PLOT, clock, hint, title};
use eframe::egui::{self, Color32, RichText, Slider, Ui, vec2};

pub enum InspectorAction {
    SplitAtPlayhead,
    DeleteClip(ClipRef),
    RippleDeleteClip(ClipRef),
    CloseGapBefore(ClipRef),
    InsertGap {
        track_id: u64,
        at_frame: u64,
        gap_frames: u64,
    },
    InsertMusicBreak {
        voice_track_id: u64,
        music_clip: ClipRef,
        at_frame: u64,
        gap_frames: u64,
        swell_frames: u64,
        fade_out_frames: u64,
        end_gain: f32,
    },
    ImportToActiveTrack,
    AddTrack,
    Mutated(String),
}

pub struct InspectorState {
    pub ramp_duration_sec: f32,
    pub ramp_target_pct: f32,
    pub gap_duration_sec: f32,
    pub break_swell_sec: f32,
    pub break_fade_out_sec: f32,
    pub break_end_to_bgm: bool,
    undo_armed: bool,
}

impl Default for InspectorState {
    fn default() -> Self {
        Self {
            ramp_duration_sec: 2.0,
            ramp_target_pct: 100.0,
            gap_duration_sec: 15.0,
            break_swell_sec: 2.0,
            break_fade_out_sec: 3.0,
            break_end_to_bgm: false,
            undo_armed: false,
        }
    }
}

impl InspectorState {
    fn begin_continuous_edit(&mut self, project: &mut Project, active: bool) {
        if active && !self.undo_armed {
            project.push_undo();
            self.undo_armed = true;
        }
    }

    pub fn draw(
        &mut self,
        ui: &mut Ui,
        project: &mut Project,
        cursor: u64,
        out_action: &mut Option<InspectorAction>,
    ) {
        if !ui.input(|i| i.pointer.any_down()) {
            self.undo_armed = false;
        }

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let width = ui.available_width();
                let Some(sel) = project.selected_clip else {
                    self.draw_empty_state(ui, project, cursor, width, out_action);
                    return;
                };
                let Some(clip_snapshot) = project.clip(sel).cloned() else {
                    self.draw_empty_state(ui, project, cursor, width, out_action);
                    return;
                };
                let track_name = project
                    .track(sel.track_id)
                    .map(|t| t.name.clone())
                    .unwrap_or_default();

                title(ui, "片段属性");
                ui.add(
                    egui::Label::new(RichText::new(&clip_snapshot.name).size(14.0).strong())
                        .truncate(),
                );
                hint(
                    ui,
                    &format!(
                        "{}  ·  时长 {}",
                        track_name,
                        clock(clip_snapshot.length, PROJECT_RATE)
                    ),
                );
                ui.add_space(6.0);

                // Position & Quick Clip Actions (for breath cutting & alignment)
                let mut start_sec = clip_snapshot.timeline_start as f64 / f64::from(PROJECT_RATE);
                ui.horizontal(|ui| {
                    hint(ui, "轨道位置");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let resp = ui.add(
                            egui::DragValue::new(&mut start_sec)
                                .speed(0.05)
                                .range(0.0..=86400.0)
                                .fixed_decimals(3)
                                .suffix(" 秒"),
                        );
                        if resp.drag_started() {
                            self.begin_continuous_edit(project, true);
                        }
                        if resp.changed() {
                            if !resp.dragged() {
                                project.push_undo();
                            }
                            let new_frame =
                                (start_sec.max(0.0) * f64::from(PROJECT_RATE)).round() as u64;
                            project.set_clip_position(sel, sel.track_id, new_frame);
                            *out_action = Some(InspectorAction::Mutated("已调整片段位置".into()));
                        }
                    });
                });

                ui.add_space(4.0);
                let can_split =
                    cursor > clip_snapshot.timeline_start && cursor < clip_snapshot.timeline_end();
                if ui
                    .add_enabled(
                        can_split,
                        egui::Button::new("✂  在播放头切分 (S)").min_size(vec2(width, 28.0)),
                    )
                    .on_hover_text("将当前片段从播放头位置切成两段独立操作")
                    .clicked()
                {
                    *out_action = Some(InspectorAction::SplitAtPlayhead);
                }

                ui.horizontal(|ui| {
                    let half = (width - 8.0) * 0.5;
                    if ui
                        .add(
                            egui::Button::new(RichText::new("删除片段").color(CUT))
                                .min_size(vec2(half, 26.0)),
                        )
                        .on_hover_text("删除选中片段，保留原位置空隙 (Del)")
                        .clicked()
                    {
                        *out_action = Some(InspectorAction::DeleteClip(sel));
                    }
                    if ui
                        .add(
                            egui::Button::new(RichText::new("删除并衔接").color(ACCENT))
                                .min_size(vec2(half, 26.0)),
                        )
                        .on_hover_text("删除选中片段并将后续片段自动前移连接，适合剪掉气口 (Shift+Del)")
                        .clicked()
                    {
                        *out_action = Some(InspectorAction::RippleDeleteClip(sel));
                    }
                });

                if ui
                    .add(egui::Button::new("⇇  紧接上一段 (消除前间隙)").min_size(vec2(width, 26.0)))
                    .on_hover_text("将本片段及同轨后续片段左移，紧贴上一段末尾")
                    .clicked()
                {
                    *out_action = Some(InspectorAction::CloseGapBefore(sel));
                }

                ui.add_space(8.0);
                ui.separator();
                ui.add_space(6.0);
                self.draw_gap_insert_section(ui, project, cursor, width, out_action);

                ui.add_space(8.0);
                ui.separator();
                ui.add_space(6.0);

                // Clip Volume & Presets
                title(ui, "片段音量");
                let mut vol_pct = clip_snapshot.volume * 100.0;
                ui.horizontal(|ui| {
                    hint(ui, "基准音量");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!(
                                "{:.0}%  ({})",
                                vol_pct,
                                gain_to_db_label(clip_snapshot.volume)
                            ))
                            .monospace()
                            .size(12.0)
                            .color(ACCENT),
                        );
                    });
                });
                let vol_resp = ui.add(
                    Slider::new(&mut vol_pct, 0.0..=(MAX_GAIN * 100.0))
                        .show_value(false)
                        .step_by(1.0),
                );
                if vol_resp.drag_started() {
                    self.begin_continuous_edit(project, true);
                }
                if vol_resp.changed() {
                    if !vol_resp.dragged() {
                        project.push_undo();
                    }
                    if let Some(c) = project.clip_mut(sel) {
                        c.volume = (vol_pct / 100.0).clamp(0.0, MAX_GAIN);
                    }
                    *out_action = Some(InspectorAction::Mutated("已调整片段音量".into()));
                }
                ui.horizontal(|ui| {
                    for (label, gain) in [
                        ("静音 0%", 0.0_f32),
                        ("BGM 20%", 0.20),
                        ("50%", 0.50),
                        ("原声 100%", 1.00),
                    ] {
                        if ui.small_button(label).clicked() {
                            project.push_undo();
                            if let Some(c) = project.clip_mut(sel) {
                                c.volume = gain;
                            }
                            *out_action = Some(InspectorAction::Mutated(format!(
                                "已设片段音量为 {:.0}%",
                                gain * 100.0
                            )));
                        }
                    }
                });
                if !clip_snapshot.envelope.is_empty() {
                    hint(ui, "当前片段已启用音量关键帧包络，关键帧优先于基准音量。");
                }

                ui.add_space(8.0);
                ui.separator();
                ui.add_space(6.0);

                // Fade-In & Fade-Out controls (Duration + Start/End Volume + Curve)
                title(ui, "淡入淡出");
                let max_fade_sec = (clip_snapshot.length as f32 / PROJECT_RATE as f32).max(0.01);

                // Fade In
                ui.label(RichText::new("淡入 (Fade In)").size(13.0).strong());
                let mut fi_sec = clip_snapshot.fade_in_frames as f32 / PROJECT_RATE as f32;
                let mut fi_start_pct = clip_snapshot.fade_in_start_gain * 100.0;
                ui.horizontal(|ui| {
                    hint(ui, "时长");
                    let r = ui.add(
                        Slider::new(&mut fi_sec, 0.0..=max_fade_sec)
                            .fixed_decimals(2)
                            .suffix(" 秒"),
                    );
                    if r.drag_started() {
                        self.begin_continuous_edit(project, true);
                    }
                    if r.changed() {
                        if !r.dragged() {
                            project.push_undo();
                        }
                        if let Some(c) = project.clip_mut(sel) {
                            c.fade_in_frames = ((fi_sec.max(0.0) * PROJECT_RATE as f32).round()
                                as u64)
                                .min(c.length);
                        }
                        *out_action = Some(InspectorAction::Mutated("已调整淡入时长".into()));
                    }
                });
                ui.horizontal(|ui| {
                    hint(ui, "起始音量");
                    let r = ui.add(
                        Slider::new(&mut fi_start_pct, 0.0..=(MAX_GAIN * 100.0))
                            .fixed_decimals(0)
                            .suffix("%"),
                    );
                    if r.drag_started() {
                        self.begin_continuous_edit(project, true);
                    }
                    if r.changed() {
                        if !r.dragged() {
                            project.push_undo();
                        }
                        if let Some(c) = project.clip_mut(sel) {
                            c.fade_in_start_gain = (fi_start_pct / 100.0).clamp(0.0, MAX_GAIN);
                        }
                        *out_action = Some(InspectorAction::Mutated("已调整淡入起始音量".into()));
                    }
                });
                ui.horizontal(|ui| {
                    if ui.small_button("从静音 0%").clicked() {
                        project.push_undo();
                        if let Some(c) = project.clip_mut(sel) {
                            c.fade_in_start_gain = 0.0;
                        }
                        *out_action = Some(InspectorAction::Mutated("淡入起始音量设为 0%".into()));
                    }
                    if ui
                        .small_button("从 BGM 20% 渐强")
                        .on_hover_text("适合从低音量配乐平滑拔高到主音量")
                        .clicked()
                    {
                        project.push_undo();
                        if let Some(c) = project.clip_mut(sel) {
                            c.fade_in_start_gain = 0.20;
                            if c.fade_in_frames == 0 {
                                c.fade_in_frames =
                                    (2 * PROJECT_RATE as u64).min(c.length / 2).max(1);
                            }
                        }
                        *out_action =
                            Some(InspectorAction::Mutated("已设置从 20% BGM 渐强淡入".into()));
                    }
                });

                ui.add_space(6.0);

                // Fade Out
                ui.label(RichText::new("淡出 (Fade Out)").size(13.0).strong());
                let mut fo_sec = clip_snapshot.fade_out_frames as f32 / PROJECT_RATE as f32;
                let mut fo_end_pct = clip_snapshot.fade_out_end_gain * 100.0;
                ui.horizontal(|ui| {
                    hint(ui, "时长");
                    let r = ui.add(
                        Slider::new(&mut fo_sec, 0.0..=max_fade_sec)
                            .fixed_decimals(2)
                            .suffix(" 秒"),
                    );
                    if r.drag_started() {
                        self.begin_continuous_edit(project, true);
                    }
                    if r.changed() {
                        if !r.dragged() {
                            project.push_undo();
                        }
                        if let Some(c) = project.clip_mut(sel) {
                            c.fade_out_frames = ((fo_sec.max(0.0) * PROJECT_RATE as f32).round()
                                as u64)
                                .min(c.length);
                        }
                        *out_action = Some(InspectorAction::Mutated("已调整淡出时长".into()));
                    }
                });
                ui.horizontal(|ui| {
                    hint(ui, "结束音量");
                    let r = ui.add(
                        Slider::new(&mut fo_end_pct, 0.0..=(MAX_GAIN * 100.0))
                            .fixed_decimals(0)
                            .suffix("%"),
                    );
                    if r.drag_started() {
                        self.begin_continuous_edit(project, true);
                    }
                    if r.changed() {
                        if !r.dragged() {
                            project.push_undo();
                        }
                        if let Some(c) = project.clip_mut(sel) {
                            c.fade_out_end_gain = (fo_end_pct / 100.0).clamp(0.0, MAX_GAIN);
                        }
                        *out_action = Some(InspectorAction::Mutated("已调整淡出结束音量".into()));
                    }
                });
                ui.horizontal(|ui| {
                    if ui.small_button("淡出至静音 0%").clicked() {
                        project.push_undo();
                        if let Some(c) = project.clip_mut(sel) {
                            c.fade_out_end_gain = 0.0;
                            if c.fade_out_frames == 0 {
                                c.fade_out_frames =
                                    (2 * PROJECT_RATE as u64).min(c.length / 2).max(1);
                            }
                        }
                        *out_action = Some(InspectorAction::Mutated("已设置淡出至静音".into()));
                    }
                    if ui
                        .small_button("压低至 BGM 20%")
                        .on_hover_text("音乐结束后平滑回到低音量 BGM")
                        .clicked()
                    {
                        project.push_undo();
                        if let Some(c) = project.clip_mut(sel) {
                            c.fade_out_end_gain = 0.20;
                            if c.fade_out_frames == 0 {
                                c.fade_out_frames =
                                    (2 * PROJECT_RATE as u64).min(c.length / 2).max(1);
                            }
                        }
                        *out_action =
                            Some(InspectorAction::Mutated("已设置淡出至 20% BGM".into()));
                    }
                });

                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    hint(ui, "过渡曲线");
                    let mut curve = clip_snapshot.fade_curve;
                    if ui
                        .selectable_value(&mut curve, FadeCurve::Smooth, "平滑 (S曲线)")
                        .changed()
                        || ui
                            .selectable_value(&mut curve, FadeCurve::Linear, "线性")
                            .changed()
                    {
                        project.push_undo();
                        if let Some(c) = project.clip_mut(sel) {
                            c.fade_curve = curve;
                        }
                        *out_action = Some(InspectorAction::Mutated("已切换淡入淡出曲线".into()));
                    }
                });

                ui.add_space(8.0);
                ui.separator();
                ui.add_space(6.0);

                // Volume Envelope / Smooth BGM Swell & Ducking at Playhead
                title(ui, "音量包络 / 配乐渐变");
                hint(ui, "在一条音频内实现 BGM 逐渐拔高、回落或淡出");
                ui.add_space(4.0);

                let cursor_in_clip = cursor >= clip_snapshot.timeline_start
                    && cursor <= clip_snapshot.timeline_end();
                let rel_cursor = cursor
                    .saturating_sub(clip_snapshot.timeline_start)
                    .min(clip_snapshot.length);

                ui.horizontal(|ui| {
                    hint(ui, "渐变时长");
                    ui.add(
                        egui::DragValue::new(&mut self.ramp_duration_sec)
                            .speed(0.1)
                            .range(0.05..=60.0)
                            .fixed_decimals(2)
                            .suffix(" 秒"),
                    );
                    hint(ui, "目标");
                    ui.add(
                        egui::DragValue::new(&mut self.ramp_target_pct)
                            .speed(1.0)
                            .range(0.0..=(MAX_GAIN * 100.0))
                            .fixed_decimals(0)
                            .suffix("%"),
                    );
                });

                let dur_frames =
                    (self.ramp_duration_sec.max(0.05) * PROJECT_RATE as f32).round() as u64;

                ui.add_enabled_ui(cursor_in_clip, |ui| {
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new("📈  从播放头平滑渐强至 100%").color(PLOT).strong(),
                            )
                            .fill(ACCENT)
                            .min_size(vec2(width, 28.0)),
                        )
                        .on_hover_text("从播放头当前音量逐渐拔高至 100% 原声，适合引入音乐分享")
                        .clicked()
                    {
                        project.push_undo();
                        if let Some(c) = project.clip_mut(sel) {
                            c.add_volume_ramp(rel_cursor, dur_frames, None, 1.0);
                        }
                        *out_action = Some(InspectorAction::Mutated(format!(
                            "已添加 {:.1} 秒平滑渐强至 100%",
                            self.ramp_duration_sec
                        )));
                    }

                    ui.horizontal(|ui| {
                        let half = (width - 8.0) * 0.5;
                        if ui
                            .add(
                                egui::Button::new("📉 渐弱至 BGM 20%")
                                    .min_size(vec2(half, 26.0)),
                            )
                            .on_hover_text("从播放头平滑回落到 20% 低音量配乐")
                            .clicked()
                        {
                            project.push_undo();
                            if let Some(c) = project.clip_mut(sel) {
                                c.add_volume_ramp(rel_cursor, dur_frames, None, 0.20);
                            }
                            *out_action = Some(InspectorAction::Mutated(format!(
                                "已添加 {:.1} 秒平滑渐弱至 20%",
                                self.ramp_duration_sec
                            )));
                        }
                        if ui
                            .add(
                                egui::Button::new("🔇 平滑淡出至 0%").min_size(vec2(half, 26.0)),
                            )
                            .on_hover_text("从播放头平滑淡出至完全静音")
                            .clicked()
                        {
                            project.push_undo();
                            if let Some(c) = project.clip_mut(sel) {
                                c.add_volume_ramp(rel_cursor, dur_frames, None, 0.0);
                            }
                            *out_action = Some(InspectorAction::Mutated(format!(
                                "已添加 {:.1} 秒平滑淡出至静音",
                                self.ramp_duration_sec
                            )));
                        }
                    });

                    ui.horizontal(|ui| {
                        let half = (width - 8.0) * 0.5;
                        if ui
                            .add(
                                egui::Button::new("应用自定义渐变").min_size(vec2(half, 24.0)),
                            )
                            .clicked()
                        {
                            project.push_undo();
                            if let Some(c) = project.clip_mut(sel) {
                                c.add_volume_ramp(
                                    rel_cursor,
                                    dur_frames,
                                    None,
                                    self.ramp_target_pct / 100.0,
                                );
                            }
                            *out_action = Some(InspectorAction::Mutated(format!(
                                "已添加 {:.1} 秒渐变至 {:.0}%",
                                self.ramp_duration_sec, self.ramp_target_pct
                            )));
                        }
                        if ui
                            .add(
                                egui::Button::new("＋ 打关键帧").min_size(vec2(half, 24.0)),
                            )
                            .on_hover_text("在播放头处添加一个音量关键帧")
                            .clicked()
                        {
                            project.push_undo();
                            if let Some(c) = project.clip_mut(sel) {
                                let g = c.base_gain(rel_cursor);
                                c.upsert_envelope_point(rel_cursor, g);
                            }
                            *out_action = Some(InspectorAction::Mutated("已在播放头添加关键帧".into()));
                        }
                    });
                });

                if !cursor_in_clip {
                    ui.label(
                        RichText::new("提示：将播放头移到此片段内即可一键添加渐变")
                            .size(11.5)
                            .color(MUTED),
                    );
                }

                // Keyframe list
                let env_points = project
                    .clip(sel)
                    .map(|c| c.envelope.clone())
                    .unwrap_or_default();
                if !env_points.is_empty() {
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        hint(ui, &format!("关键帧 ({} 个)", env_points.len()));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("清除包络").clicked() {
                                project.push_undo();
                                if let Some(c) = project.clip_mut(sel) {
                                    c.envelope.clear();
                                }
                                *out_action =
                                    Some(InspectorAction::Mutated("已清除片段音量包络".into()));
                            }
                        });
                    });

                    let mut remove_idx = None;
                    let mut updated: Option<(usize, u64, f32)> = None;
                    for (idx, pt) in env_points.iter().enumerate() {
                        ui.horizontal(|ui| {
                            let mut t_sec = pt.offset as f64 / f64::from(PROJECT_RATE);
                            let mut pct = pt.gain * 100.0;
                            let max_t = clip_snapshot.length as f64 / f64::from(PROJECT_RATE);
                            let rt = ui.add(
                                egui::DragValue::new(&mut t_sec)
                                    .speed(0.05)
                                    .range(0.0..=max_t)
                                    .fixed_decimals(2)
                                    .suffix("s"),
                            );
                            let rv = ui.add(
                                egui::DragValue::new(&mut pct)
                                    .speed(1.0)
                                    .range(0.0..=(MAX_GAIN * 100.0))
                                    .fixed_decimals(0)
                                    .suffix("%"),
                            );
                            if rt.drag_started() || rv.drag_started() {
                                self.begin_continuous_edit(project, true);
                            }
                            if rt.changed() || rv.changed() {
                                if !rt.dragged() && !rv.dragged() {
                                    project.push_undo();
                                }
                                let new_off =
                                    (t_sec.clamp(0.0, max_t) * f64::from(PROJECT_RATE)).round()
                                        as u64;
                                updated = Some((idx, new_off, (pct / 100.0).clamp(0.0, MAX_GAIN)));
                            }
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui.small_button("×").on_hover_text("删除此关键帧").clicked()
                                    {
                                        remove_idx = Some(idx);
                                    }
                                },
                            );
                        });
                    }
                    if let Some((idx, off, gain)) = updated {
                        if let Some(c) = project.clip_mut(sel)
                            && let Some(p) = c.envelope.get_mut(idx)
                        {
                            p.offset = off;
                            p.gain = gain;
                            c.normalize_envelope();
                        }
                        *out_action = Some(InspectorAction::Mutated("已调整关键帧".into()));
                    }
                    if let Some(idx) = remove_idx {
                        project.push_undo();
                        if let Some(c) = project.clip_mut(sel)
                            && idx < c.envelope.len()
                        {
                            c.envelope.remove(idx);
                        }
                        *out_action = Some(InspectorAction::Mutated("已删除关键帧".into()));
                    }
                }

                ui.add_space(6.0);
                hint(
                    ui,
                    "提示：在轨道上拖动片段顶角圆点可直观调整淡入淡出；双击波形可添加音量关键帧，右键关键帧可删除。",
                );
            });
    }

    fn draw_gap_insert_section(
        &mut self,
        ui: &mut Ui,
        project: &Project,
        cursor: u64,
        width: f32,
        out_action: &mut Option<InspectorAction>,
    ) {
        let track_id = project.active_track;
        let track_name = project
            .track(track_id)
            .map(|t| t.name.clone())
            .unwrap_or_else(|| "当前音轨".into());
        title(ui, "插乐留白 / 空出时间");
        hint(
            ui,
            &format!(
                "在播放头 ({}) 自动切开「{}」并后移后续片段，空出插乐时间",
                clock(cursor, PROJECT_RATE),
                track_name
            ),
        );
        ui.add_space(4.0);

        ui.horizontal(|ui| {
            hint(ui, "空出时长");
            ui.add(
                egui::DragValue::new(&mut self.gap_duration_sec)
                    .speed(0.5)
                    .range(0.5..=600.0)
                    .fixed_decimals(1)
                    .suffix(" 秒"),
            );
            for sec in [5.0_f32, 10.0, 15.0, 30.0] {
                if ui.small_button(format!("{sec:.0}s")).clicked() {
                    self.gap_duration_sec = sec;
                }
            }
        });

        let gap_frames = (self.gap_duration_sec.max(0.1) * PROJECT_RATE as f32).round() as u64;
        if ui
            .add(
                egui::Button::new(format!(
                    "⏸  在「{}」空出 {:.1} 秒",
                    track_name, self.gap_duration_sec
                ))
                .min_size(vec2(width, 28.0)),
            )
            .on_hover_text("无需手动切分和拖动：自动切开播放头处的口录，并将之后所有同轨片段整体后移，其他音轨不动")
            .clicked()
        {
            *out_action = Some(InspectorAction::InsertGap {
                track_id,
                at_frame: cursor,
                gap_frames,
            });
        }

        if let Some(music_clip) = project.find_music_clip_at(track_id, cursor) {
            let music_track_name = project
                .track(music_clip.track_id)
                .map(|t| t.name.as_str())
                .unwrap_or("配乐轨");
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                hint(ui, "渐强");
                ui.add(
                    egui::DragValue::new(&mut self.break_swell_sec)
                        .speed(0.1)
                        .range(0.1..=30.0)
                        .fixed_decimals(1)
                        .suffix("s"),
                );
                hint(ui, "淡出");
                ui.add(
                    egui::DragValue::new(&mut self.break_fade_out_sec)
                        .speed(0.1)
                        .range(0.1..=30.0)
                        .fixed_decimals(1)
                        .suffix("s"),
                );
            });
            ui.horizontal(|ui| {
                hint(ui, "结尾");
                ui.selectable_value(&mut self.break_end_to_bgm, false, "淡出静音 0%");
                ui.selectable_value(&mut self.break_end_to_bgm, true, "回落 BGM 20%");
            });
            let swell_frames =
                (self.break_swell_sec.max(0.05) * PROJECT_RATE as f32).round() as u64;
            let fade_out_frames =
                (self.break_fade_out_sec.max(0.05) * PROJECT_RATE as f32).round() as u64;
            let end_gain = if self.break_end_to_bgm { 0.20 } else { 0.0 };
            if ui
                .add(
                    egui::Button::new(
                        RichText::new(format!("🎵  一键插乐：空出人声 +「{music_track_name}」渐强淡出"))
                            .color(PLOT)
                            .strong(),
                    )
                    .fill(ACCENT)
                    .min_size(vec2(width, 30.0)),
                )
                .on_hover_text("一步完成：切开人声轨空出留白，同时让配乐从当前低音量平滑拔高至 100%，并在人声恢复前平滑淡出")
                .clicked()
            {
                *out_action = Some(InspectorAction::InsertMusicBreak {
                    voice_track_id: track_id,
                    music_clip,
                    at_frame: cursor,
                    gap_frames,
                    swell_frames,
                    fade_out_frames,
                    end_gain,
                });
            }
        }
    }

    fn draw_empty_state(
        &mut self,
        ui: &mut Ui,
        project: &Project,
        cursor: u64,
        width: f32,
        out_action: &mut Option<InspectorAction>,
    ) {
        title(ui, "多轨剪辑");
        hint(ui, "支持人声去气口与配乐平滑混音");
        ui.add_space(10.0);

        if ui
            .add(
                egui::Button::new(RichText::new("＋  导入音频 (MP3 / WAV)").color(PLOT).strong())
                    .fill(ACCENT)
                    .min_size(vec2(width, 34.0)),
            )
            .clicked()
        {
            *out_action = Some(InspectorAction::ImportToActiveTrack);
        }
        if ui
            .add(egui::Button::new("＋  新建音轨").min_size(vec2(width, 28.0)))
            .clicked()
        {
            *out_action = Some(InspectorAction::AddTrack);
        }

        ui.add_space(10.0);
        ui.separator();
        ui.add_space(6.0);
        if project.has_clips() {
            self.draw_gap_insert_section(ui, project, cursor, width, out_action);
            ui.add_space(10.0);
            ui.separator();
            ui.add_space(6.0);
        }

        title(ui, "快捷操作指南");
        let tips = [
            "1. 导入口播与配乐到不同音轨",
            "2. 单击轨道定位播放头，按 S 切分片段",
            "3. 选中气口片段，按 Shift+Del 删除并衔接",
            "4. 口录无间隙插乐：定位播放头，用「插乐留白」自动切开并后移后续口录，或按住 Shift 拖动片段联动后移",
            "5. 选中配乐片段：调节低音量 BGM，用「平滑渐强」拔高音量，结尾再「淡出」",
            "6. Ctrl+滚轮缩放时间轴，Alt+拖动或拖底部缩略条平移位置",
        ];
        for tip in tips {
            ui.label(RichText::new(tip).size(12.0).color(MUTED));
            ui.add_space(3.0);
        }

        ui.add_space(10.0);
        ui.separator();
        ui.add_space(6.0);
        let total = project.total_frames();
        let clip_count: usize = project.tracks.iter().map(|t| t.clips.len()).sum();
        egui::Frame::new()
            .fill(PLOT)
            .stroke(egui::Stroke::new(1.0_f32, LINE))
            .corner_radius(4.0)
            .inner_margin(8.0)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    hint(ui, "音轨数");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(RichText::new(format!("{} 条", project.tracks.len())).monospace());
                    });
                });
                ui.horizontal(|ui| {
                    hint(ui, "片段总数");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(RichText::new(format!("{clip_count} 段")).monospace());
                    });
                });
                ui.horizontal(|ui| {
                    hint(ui, "混音总时长");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new(clock(total, PROJECT_RATE))
                                .monospace()
                                .color(Color32::from_rgb(119, 223, 191)),
                        );
                    });
                });
            });
    }
}
