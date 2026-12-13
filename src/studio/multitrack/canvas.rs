use super::{
    asset::PROJECT_RATE,
    model::{Clip, ClipRef, MAX_GAIN, Project},
};
use crate::{
    edit::stamp,
    studio::{ACCENT, BASE, CUT, LINE, MUTED, PANEL, PLOT, clock},
};
use eframe::egui::{
    self, Align2, Color32, CursorIcon, FontId, PointerButton, Pos2, Rect, RichText, Sense, Shape,
    Stroke, StrokeKind, Ui, pos2, vec2,
};

pub const HEADER_WIDTH: f32 = 186.0;
pub const RULER_HEIGHT: f32 = 28.0;
pub const TRACK_HEIGHT: f32 = 96.0;
pub const TRACK_GAP: f32 = 4.0;
const CLIP_HEADER_H: f32 = 18.0;
const MIN_VIEW_FRAMES: u64 = PROJECT_RATE as u64 / 50; // 20 ms

pub const TRACK_COLORS: [Color32; 6] = [
    Color32::from_rgb(119, 223, 191), // Mint (人声)
    Color32::from_rgb(245, 194, 107), // Gold (配乐)
    Color32::from_rgb(122, 186, 245), // Sky Blue
    Color32::from_rgb(247, 164, 136), // Coral
    Color32::from_rgb(196, 155, 245), // Lavender
    Color32::from_rgb(154, 217, 128), // Soft Green
];

const ENVELOPE_COLOR: Color32 = Color32::from_rgb(255, 213, 79);
const SNAP_LINE_COLOR: Color32 = Color32::from_rgb(91, 214, 241);

pub fn track_color(idx: usize) -> Color32 {
    TRACK_COLORS[idx % TRACK_COLORS.len()]
}

pub enum CanvasEvent {
    AddTrack,
    RemoveTrack(u64),
    ImportToTrack(u64),
    Seek(u64),
    SplitClipAt { clip: ClipRef, frame: u64 },
    DeleteClip(ClipRef),
    RippleDeleteClip(ClipRef),
    CloseGapBefore(ClipRef),
    InsertGapAt { track_id: u64, frame: u64 },
    SetClipVolume { clip: ClipRef, gain: f32 },
    AddKeyframeAt { clip: ClipRef, offset: u64, gain: f32 },
    Mutated(String),
}

#[derive(Clone)]
enum DragAction {
    ScrubPlayhead,
    Pan {
        press_x: f32,
        orig_start: u64,
    },
    MoveClip {
        clip: ClipRef,
        grab_offset_frames: i64,
    },
    TrimLeft {
        clip: ClipRef,
    },
    TrimRight {
        clip: ClipRef,
    },
    FadeIn {
        clip: ClipRef,
    },
    FadeOut {
        clip: ClipRef,
    },
    MoveKeyframe {
        clip: ClipRef,
        point_idx: usize,
    },
    OverviewMove {
        grab_x: f32,
    },
    OverviewResizeLeft,
    OverviewResizeRight,
}

#[derive(Default)]
pub struct CanvasState {
    drag: Option<DragAction>,
    snap_guide: Option<u64>,
    renaming_track: Option<u64>,
    rename_buf: String,
    context_target: Option<(ClipRef, u64)>,
}

pub fn timeline_extent(project: &Project, view_start: u64, view_frames: u64) -> u64 {
    let content = project.total_frames();
    let padded = if content == 0 {
        60 * u64::from(PROJECT_RATE)
    } else {
        content + (content / 10).max(5 * u64::from(PROJECT_RATE))
    };
    padded.max(view_start.saturating_add(view_frames)).max(MIN_VIEW_FRAMES)
}

pub fn zoom_window_frames(
    view_start: u64,
    view_frames: u64,
    max_extent: u64,
    anchor_fraction: f64,
    steps: f64,
) -> (u64, u64) {
    let max_span = max_extent.max(MIN_VIEW_FRAMES);
    let current = view_frames.clamp(MIN_VIEW_FRAMES, max_span);
    let target = (current as f64 / 1.5_f64.powf(steps.clamp(-64.0, 64.0))).round() as u64;
    let next_frames = target.clamp(MIN_VIEW_FRAMES, max_span);
    let frac = anchor_fraction.clamp(0.0, 1.0);
    let anchor = view_start.saturating_add((current as f64 * frac).round() as u64);
    let max_start = max_span.saturating_sub(next_frames);
    let next_start = anchor
        .saturating_sub((next_frames as f64 * frac).round() as u64)
        .min(max_start);
    (next_start, next_frames)
}

/// Maps gain (`0.0..=2.0`) to a Y coordinate inside `wave_rect`.
/// Uses 0..1.0 across the lower 72% of height (high precision for BGM/fades)
/// and 1.0..2.0 across the upper 28%.
fn gain_to_y(gain: f32, wave_rect: Rect) -> f32 {
    let g = gain.clamp(0.0, MAX_GAIN);
    let norm = if g <= 1.0 {
        g * 0.72
    } else {
        0.72 + (g - 1.0) * 0.28
    };
    let top = wave_rect.top() + 3.0;
    let bottom = wave_rect.bottom() - 3.0;
    bottom - norm * (bottom - top).max(1.0)
}

fn y_to_gain(y: f32, wave_rect: Rect) -> f32 {
    let top = wave_rect.top() + 3.0;
    let bottom = wave_rect.bottom() - 3.0;
    let norm = ((bottom - y) / (bottom - top).max(1.0)).clamp(0.0, 1.0);
    let g = if norm <= 0.72 {
        norm / 0.72
    } else {
        1.0 + (norm - 0.72) / 0.28
    };
    // Subtle magnetic snap near 100% (1.0) and 20% (0.2) for effortless precision.
    if (g - 1.0).abs() < 0.03 {
        1.0
    } else if (g - 0.2).abs() < 0.02 {
        0.2
    } else if g < 0.015 {
        0.0
    } else {
        g.clamp(0.0, MAX_GAIN)
    }
}

#[derive(Clone, Copy)]
struct LaneMetrics {
    left: f32,
    width: f32,
    view_start: u64,
    view_frames: u64,
}

impl LaneMetrics {
    #[inline]
    fn frame_to_x(&self, frame: u64) -> f32 {
        self.left
            + ((frame as f64 - self.view_start as f64) / self.view_frames.max(1) as f64) as f32
                * self.width
    }

    #[inline]
    fn x_to_frame(&self, x: f32) -> u64 {
        let frac = (x - self.left) as f64 / self.width.max(1.0) as f64;
        (self.view_start as f64 + frac * self.view_frames as f64)
            .round()
            .max(0.0) as u64
    }

    #[inline]
    fn px_to_frames(&self, px: f32) -> u64 {
        ((px.abs() as f64 / self.width.max(1.0) as f64) * self.view_frames as f64).round() as u64
    }
}

impl CanvasState {
    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &mut self,
        ui: &mut Ui,
        project: &mut Project,
        view_start: &mut u64,
        view_frames: &mut u64,
        cursor: &mut u64,
        snap_enabled: bool,
        pan_mode: bool,
        ripple_mode: bool,
        out_event: &mut Option<CanvasEvent>,
    ) {
        let extent = timeline_extent(project, *view_start, *view_frames);
        *view_frames = (*view_frames).clamp(MIN_VIEW_FRAMES, extent);
        *view_start = (*view_start).min(extent.saturating_sub(*view_frames));

        let total_avail = ui.available_size();
        let overview_h = 34.0;
        let main_h = (total_avail.y - overview_h - 8.0).max(160.0);

        let lane_width = (total_avail.x - HEADER_WIDTH - 12.0).max(160.0);

        // Top row: Corner button ("+ 新建音轨") + Time Ruler
        let mut ruler_rect = Rect::NOTHING;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.allocate_ui_with_layout(
                vec2(HEADER_WIDTH, RULER_HEIGHT),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    let bg = ui.max_rect();
                    ui.painter().rect_filled(bg, 0.0, PANEL);
                    ui.painter().hline(bg.x_range(), bg.bottom(), Stroke::new(1.0_f32, LINE));
                    ui.add_space(6.0);
                    if ui
                        .add(
                            egui::Button::new(RichText::new("＋ 新建音轨").size(12.0).color(ACCENT))
                                .min_size(vec2(HEADER_WIDTH - 14.0, 22.0)),
                        )
                        .clicked()
                    {
                        *out_event = Some(CanvasEvent::AddTrack);
                    }
                },
            );

            let (r, ruler_resp) =
                ui.allocate_exact_size(vec2(lane_width, RULER_HEIGHT), Sense::click_and_drag());
            ruler_rect = r;
            let metrics = LaneMetrics {
                left: r.left(),
                width: r.width(),
                view_start: *view_start,
                view_frames: *view_frames,
            };
            draw_ruler(ui, r, metrics, *cursor);

            // Ruler interactions
            let alt = ui.input(|i| i.modifiers.alt);
            if ruler_resp.hovered() {
                if pan_mode || alt {
                    ui.ctx().set_cursor_icon(CursorIcon::Grab);
                } else {
                    ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                }
            }
            if ruler_resp.drag_started_by(PointerButton::Secondary)
                || ruler_resp.drag_started_by(PointerButton::Middle)
                || (ruler_resp.drag_started_by(PointerButton::Primary) && (pan_mode || alt))
            {
                if let Some(p) = ruler_resp.interact_pointer_pos() {
                    self.drag = Some(DragAction::Pan {
                        press_x: p.x,
                        orig_start: *view_start,
                    });
                }
            } else if (ruler_resp.clicked_by(PointerButton::Primary)
                || ruler_resp.drag_started_by(PointerButton::Primary))
                && let Some(p) = ruler_resp.interact_pointer_pos()
            {
                let f = metrics.x_to_frame(p.x);
                *cursor = f;
                *out_event = Some(CanvasEvent::Seek(f));
                if ruler_resp.drag_started_by(PointerButton::Primary) {
                    self.drag = Some(DragAction::ScrubPlayhead);
                }
            }
        });

        let metrics = LaneMetrics {
            left: ruler_rect.left(),
            width: ruler_rect.width().max(1.0),
            view_start: *view_start,
            view_frames: *view_frames,
        };

        // Scrollable Multitrack Body
        let tracks_h = (main_h - RULER_HEIGHT).max(120.0);
        let track_count = project.tracks.len();
        let content_h = (track_count as f32 * (TRACK_HEIGHT + TRACK_GAP)).max(tracks_h);
        let mut lane_rects: Vec<(u64, Rect)> = Vec::with_capacity(track_count);
        let mut tracks_viewport = Rect::NOTHING;

        egui::ScrollArea::vertical()
            .id_salt("multitrack_lanes_scroll")
            .max_height(tracks_h)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let (full_rect, _) =
                    ui.allocate_exact_size(vec2(HEADER_WIDTH + lane_width, content_h), Sense::hover());
                tracks_viewport = full_rect;
                let header_col = Rect::from_min_max(
                    full_rect.min,
                    pos2(full_rect.left() + HEADER_WIDTH, full_rect.bottom()),
                );
                let lanes_col = Rect::from_min_max(
                    pos2(full_rect.left() + HEADER_WIDTH, full_rect.top()),
                    full_rect.max,
                );

                // Background for lanes area
                ui.painter().rect_filled(lanes_col, 0.0, PLOT);

                // Vertical time grid lines across all lanes
                draw_grid_lines(ui, lanes_col);

                // Draw Track Headers (left)
                let track_ids: Vec<u64> = project.tracks.iter().map(|t| t.id).collect();
                for (row_idx, track_id) in track_ids.iter().copied().enumerate() {
                    let y0 = full_rect.top() + row_idx as f32 * (TRACK_HEIGHT + TRACK_GAP);
                    let y1 = y0 + TRACK_HEIGHT;
                    let hdr_rect = Rect::from_min_max(
                        pos2(header_col.left(), y0),
                        pos2(header_col.right(), y1),
                    );
                    let lane_rect = Rect::from_min_max(
                        pos2(lanes_col.left(), y0),
                        pos2(lanes_col.right(), y1),
                    );
                    lane_rects.push((track_id, lane_rect));

                    self.draw_track_header(ui, hdr_rect, project, track_id, out_event);

                    // Lane background & separator
                    let is_active = project.active_track == track_id;
                    let lane_fill = if is_active {
                        Color32::from_rgb(18, 28, 36)
                    } else if row_idx % 2 == 0 {
                        PLOT
                    } else {
                        Color32::from_rgb(16, 24, 31)
                    };
                    ui.painter().rect_filled(lane_rect, 0.0, lane_fill);
                    ui.painter().hline(
                        lane_rect.x_range(),
                        lane_rect.bottom(),
                        Stroke::new(1.0_f32, LINE),
                    );
                }

                // Allocate single unified interaction surface over the lanes column
                let lanes_resp = ui.interact(
                    lanes_col,
                    ui.id().with("multitrack_lanes_interact"),
                    Sense::click_and_drag(),
                );

                // Draw all clips on all tracks
                for &(track_id, lane_rect) in &lane_rects {
                    if let Some(track) = project.track(track_id) {
                        let color = track_color(track.color_idx);
                        let dimmed = track.mute;
                        for clip in &track.clips {
                            let cref = ClipRef {
                                track_id,
                                clip_id: clip.id,
                            };
                            let selected = project.selected_clip == Some(cref);
                            draw_clip(
                                ui,
                                lane_rect,
                                metrics,
                                clip,
                                project.assets.get(&clip.asset_id).map(|a| a.as_ref()),
                                color,
                                selected,
                                dimmed,
                            );
                        }
                    }
                }

                // Draw Snap Guide line if snapping
                if let Some(snap_frame) = self.snap_guide {
                    let sx = metrics.frame_to_x(snap_frame);
                    if sx >= lanes_col.left() && sx <= lanes_col.right() {
                        ui.painter().vline(
                            sx,
                            lanes_col.y_range(),
                            Stroke::new(1.5_f32, SNAP_LINE_COLOR),
                        );
                    }
                }

                // Draw Playhead across all tracks
                let px = metrics.frame_to_x(*cursor);
                if px >= lanes_col.left() && px <= lanes_col.right() {
                    ui.painter().vline(
                        px,
                        lanes_col.y_range(),
                        Stroke::new(1.5_f32, Color32::WHITE),
                    );
                }

                // Handle hover cursor icon, wheel zoom/pan, clicks, drags, double-click, right-click
                self.handle_lanes_interaction(
                    ui,
                    &lanes_resp,
                    lanes_col,
                    &lane_rects,
                    metrics,
                    project,
                    view_start,
                    view_frames,
                    cursor,
                    extent,
                    snap_enabled,
                    pan_mode,
                    out_event,
                );

                // Right-click context menu on clips
                lanes_resp.context_menu(|ui| {
                    if let Some((cref, click_frame)) = self.context_target
                        && let Some(clip) = project.clip(cref).cloned()
                    {
                        let can_split =
                            click_frame > clip.timeline_start && click_frame < clip.timeline_end();
                        if ui
                            .add_enabled(can_split, egui::Button::new("✂  在此处切分片段"))
                            .clicked()
                        {
                            *out_event = Some(CanvasEvent::SplitClipAt {
                                clip: cref,
                                frame: click_frame,
                            });
                            ui.close_menu();
                        }
                        if ui.button("🗑  删除片段").clicked() {
                            *out_event = Some(CanvasEvent::DeleteClip(cref));
                            ui.close_menu();
                        }
                        if ui.button("⌫  删除并前移衔接 (去气口)").clicked() {
                            *out_event = Some(CanvasEvent::RippleDeleteClip(cref));
                            ui.close_menu();
                        }
                        if ui.button("⇇  紧接上一段 (消除前间隙)").clicked() {
                            *out_event = Some(CanvasEvent::CloseGapBefore(cref));
                            ui.close_menu();
                        }
                        if ui.button("⏸  在此处空出插乐留白").clicked() {
                            *out_event = Some(CanvasEvent::InsertGapAt {
                                track_id: cref.track_id,
                                frame: click_frame,
                            });
                            ui.close_menu();
                        }
                        ui.separator();
                        if ui.button("🔉  设为低音量 BGM (20%)").clicked() {
                            *out_event = Some(CanvasEvent::SetClipVolume {
                                clip: cref,
                                gain: 0.20,
                            });
                            ui.close_menu();
                        }
                        if ui.button("🔊  恢复原音量 (100%)").clicked() {
                            *out_event = Some(CanvasEvent::SetClipVolume {
                                clip: cref,
                                gain: 1.0,
                            });
                            ui.close_menu();
                        }
                        if can_split && ui.button("◆  在此处添加音量关键帧").clicked() {
                            let off = click_frame - clip.timeline_start;
                            let g = clip.base_gain(off);
                            *out_event = Some(CanvasEvent::AddKeyframeAt {
                                clip: cref,
                                offset: off,
                                gain: g,
                            });
                            ui.close_menu();
                        }
                    } else {
                        if ui.button("＋  新建音轨").clicked() {
                            *out_event = Some(CanvasEvent::AddTrack);
                            ui.close_menu();
                        }
                        if ui.button("＋  导入音频到当前轨道…").clicked() {
                            *out_event = Some(CanvasEvent::ImportToTrack(project.active_track));
                            ui.close_menu();
                        }
                    }
                });
            });

        // Continue any active drag even if pointer moves outside lanes_resp
        self.update_active_drag(
            ui,
            &lane_rects,
            metrics,
            project,
            view_start,
            view_frames,
            cursor,
            extent,
            snap_enabled,
            ripple_mode,
            out_event,
        );

        // Handle Ctrl+Wheel / Pinch Zoom / Horizontal Pan anywhere over ruler or tracks
        let hover_pos = ui.input(|i| i.pointer.hover_pos());
        let over_timeline = hover_pos.is_some_and(|p| {
            ruler_rect.contains(p)
                || (tracks_viewport.contains(p) && p.x >= ruler_rect.left())
        });
        if over_timeline && self.drag.is_none() {
            let pos = hover_pos.unwrap();
            let (steps, pan_px) = read_wheel_gestures(ui, metrics.width);
            if steps != 0.0 {
                let frac = f64::from(((pos.x - metrics.left) / metrics.width).clamp(0.0, 1.0));
                let (ns, nf) = zoom_window_frames(*view_start, *view_frames, extent, frac, steps);
                *view_start = ns;
                *view_frames = nf;
            }
            if pan_px != 0.0 && *view_frames < extent {
                let delta_frames =
                    (-pan_px / f64::from(metrics.width) * *view_frames as f64).round() as i64;
                if delta_frames != 0 {
                    let max_start = extent.saturating_sub(*view_frames);
                    *view_start = if delta_frames < 0 {
                        view_start.saturating_sub(delta_frames.unsigned_abs())
                    } else {
                        view_start
                            .saturating_add(delta_frames as u64)
                            .min(max_start)
                    };
                }
            }
        }

        ui.add_space(4.0);

        // Bottom Multitrack Overview Minimap Bar
        self.draw_overview_bar(ui, project, view_start, view_frames, *cursor, extent, overview_h);
    }

    fn draw_track_header(
        &mut self,
        ui: &mut Ui,
        rect: Rect,
        project: &mut Project,
        track_id: u64,
        out_event: &mut Option<CanvasEvent>,
    ) {
        let Some(track_snap) = project.track(track_id).cloned() else {
            return;
        };
        let is_active = project.active_track == track_id;
        let color = track_color(track_snap.color_idx);
        let track_count = project.tracks.len();

        let bg = if is_active {
            Color32::from_rgb(33, 46, 56)
        } else {
            PANEL
        };
        ui.painter().rect_filled(rect, 0.0, bg);
        // Left color strip
        let bar = Rect::from_min_max(rect.min, pos2(rect.left() + 4.0, rect.bottom()));
        ui.painter().rect_filled(bar, 0.0, color);
        ui.painter()
            .hline(rect.x_range(), rect.bottom(), Stroke::new(1.0_f32, LINE));
        ui.painter()
            .vline(rect.right(), rect.y_range(), Stroke::new(1.0_f32, LINE));

        // Clicking empty background of header activates track
        let bg_resp = ui.interact(rect, ui.id().with(("track_hdr_bg", track_id)), Sense::click());
        if bg_resp.clicked() {
            project.active_track = track_id;
        }

        let inner = rect.shrink2(vec2(8.0, 5.0));
        let inner = Rect::from_min_max(pos2(inner.left() + 2.0, inner.top()), inner.max);
        ui.allocate_new_ui(egui::UiBuilder::new().max_rect(inner), |ui| {
            // Row 1: Track name + delete
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                if self.renaming_track == Some(track_id) {
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.rename_buf)
                            .desired_width(inner.width() - 26.0)
                            .font(egui::TextStyle::Body),
                    );
                    if resp.lost_focus() || ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        let trimmed = self.rename_buf.trim().to_owned();
                        if !trimmed.is_empty()
                            && let Some(t) = project.track_mut(track_id)
                        {
                            t.name = trimmed;
                        }
                        self.renaming_track = None;
                    }
                } else {
                    let name_resp = ui
                        .add(
                            egui::Label::new(
                                RichText::new(&track_snap.name)
                                    .size(13.0)
                                    .strong()
                                    .color(if is_active { Color32::WHITE } else { Color32::from_rgb(212, 224, 228) }),
                            )
                            .truncate()
                            .sense(Sense::click()),
                        )
                        .on_hover_text("双击重命名音轨");
                    if name_resp.double_clicked() {
                        self.renaming_track = Some(track_id);
                        self.rename_buf = track_snap.name.clone();
                    } else if name_resp.clicked() {
                        project.active_track = track_id;
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add_enabled(
                            track_count > 1,
                            egui::Button::new(RichText::new("×").size(12.0)).small(),
                        )
                        .on_hover_text("删除此音轨")
                        .clicked()
                    {
                        *out_event = Some(CanvasEvent::RemoveTrack(track_id));
                    }
                });
            });

            ui.add_space(2.0);

            // Row 2: M / S / +导入
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let mute_btn = egui::Button::new(
                    RichText::new("M")
                        .size(11.0)
                        .strong()
                        .color(if track_snap.mute { PLOT } else { MUTED }),
                )
                .fill(if track_snap.mute { CUT } else { BASE })
                .min_size(vec2(24.0, 20.0));
                if ui.add(mute_btn).on_hover_text("静音此音轨").clicked() {
                    project.push_undo();
                    if let Some(t) = project.track_mut(track_id) {
                        t.mute = !t.mute;
                    }
                    *out_event = Some(CanvasEvent::Mutated("已切换静音状态".into()));
                }

                let solo_btn = egui::Button::new(
                    RichText::new("S")
                        .size(11.0)
                        .strong()
                        .color(if track_snap.solo { PLOT } else { MUTED }),
                )
                .fill(if track_snap.solo { ENVELOPE_COLOR } else { BASE })
                .min_size(vec2(24.0, 20.0));
                if ui.add(solo_btn).on_hover_text("独奏此音轨").clicked() {
                    project.push_undo();
                    if let Some(t) = project.track_mut(track_id) {
                        t.solo = !t.solo;
                    }
                    *out_event = Some(CanvasEvent::Mutated("已切换独奏状态".into()));
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add(
                            egui::Button::new(RichText::new("＋导入").size(11.0))
                                .min_size(vec2(52.0, 20.0)),
                        )
                        .on_hover_text("导入音频到此音轨")
                        .clicked()
                    {
                        *out_event = Some(CanvasEvent::ImportToTrack(track_id));
                    }
                });
            });

            ui.add_space(3.0);

            // Row 3: Track Volume Slider
            let mut vol_pct = track_snap.volume * 100.0;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.label(RichText::new("音量").size(11.0).color(MUTED));
                ui.spacing_mut().slider_width = (inner.width() - 68.0).max(40.0);
                let r = ui.add(
                    egui::Slider::new(&mut vol_pct, 0.0..=(MAX_GAIN * 100.0))
                        .show_value(false)
                        .step_by(1.0),
                );
                if r.drag_started() {
                    project.push_undo();
                }
                if r.changed() {
                    if let Some(t) = project.track_mut(track_id) {
                        t.volume = (vol_pct / 100.0).clamp(0.0, MAX_GAIN);
                    }
                    *out_event = Some(CanvasEvent::Mutated("已调整音轨音量".into()));
                }
                ui.label(
                    RichText::new(format!("{vol_pct:.0}%"))
                        .monospace()
                        .size(10.5)
                        .color(MUTED),
                );
            });
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_lanes_interaction(
        &mut self,
        ui: &mut Ui,
        lanes_resp: &egui::Response,
        lanes_col: Rect,
        lane_rects: &[(u64, Rect)],
        metrics: LaneMetrics,
        project: &mut Project,
        view_start: &mut u64,
        _view_frames: &mut u64,
        cursor: &mut u64,
        _extent: u64,
        _snap_enabled: bool,
        pan_mode: bool,
        out_event: &mut Option<CanvasEvent>,
    ) {
        let alt = ui.input(|i| i.modifiers.alt);

        // Hover cursor feedback
        if self.drag.is_none()
            && let Some(pos) = lanes_resp.hover_pos()
            && lanes_col.contains(pos)
        {
            if pan_mode || alt {
                ui.ctx().set_cursor_icon(CursorIcon::Grab);
            } else {
                match hit_test(pos, lane_rects, metrics, project) {
                    HitTarget::Keyframe { .. } => ui.ctx().set_cursor_icon(CursorIcon::Grab),
                    HitTarget::FadeIn { .. } | HitTarget::FadeOut { .. } => {
                        ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
                    }
                    HitTarget::TrimLeft { .. } | HitTarget::TrimRight { .. } => {
                        ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
                    }
                    HitTarget::ClipBody { .. } => ui.ctx().set_cursor_icon(CursorIcon::Move),
                    HitTarget::TrackEmpty(_) | HitTarget::None => {}
                }
            }
        }

        // Right-click: either delete keyframe directly OR arm context menu target
        if lanes_resp.secondary_clicked()
            && let Some(pos) = lanes_resp.interact_pointer_pos()
        {
            match hit_test(pos, lane_rects, metrics, project) {
                HitTarget::Keyframe { clip, point_idx } => {
                    project.push_undo();
                    if let Some(c) = project.clip_mut(clip)
                        && point_idx < c.envelope.len()
                    {
                        c.envelope.remove(point_idx);
                    }
                    self.context_target = None;
                    *out_event = Some(CanvasEvent::Mutated("已删除音量关键帧".into()));
                }
                HitTarget::ClipBody { clip }
                | HitTarget::TrimLeft { clip }
                | HitTarget::TrimRight { clip }
                | HitTarget::FadeIn { clip }
                | HitTarget::FadeOut { clip } => {
                    project.selected_clip = Some(clip);
                    project.active_track = clip.track_id;
                    self.context_target = Some((clip, metrics.x_to_frame(pos.x)));
                }
                HitTarget::TrackEmpty(tid) => {
                    project.active_track = tid;
                    self.context_target = None;
                }
                HitTarget::None => {
                    self.context_target = None;
                }
            }
        }

        // Secondary/middle drag -> pan timeline
        if (lanes_resp.drag_started_by(PointerButton::Middle)
            || (lanes_resp.drag_started_by(PointerButton::Primary) && (pan_mode || alt)))
            && let Some(pos) = lanes_resp.interact_pointer_pos()
        {
            self.drag = Some(DragAction::Pan {
                press_x: pos.x,
                orig_start: *view_start,
            });
            return;
        }

        // Double click on clip body -> add volume keyframe at clicked point!
        if !pan_mode
            && !alt
            && lanes_resp.double_clicked_by(PointerButton::Primary)
            && let Some(pos) = lanes_resp.interact_pointer_pos()
            && let HitTarget::ClipBody { clip } = hit_test(pos, lane_rects, metrics, project)
            && let Some((_, lane_rect)) = lane_rects.iter().find(|&&(tid, _)| tid == clip.track_id)
            && let Some(c) = project.clip(clip).cloned()
        {
            let wave_rect = clip_wave_rect(*lane_rect);
            let frame = metrics.x_to_frame(pos.x);
            let offset = frame.saturating_sub(c.timeline_start).min(c.length);
            let gain = y_to_gain(pos.y, wave_rect);
            *out_event = Some(CanvasEvent::AddKeyframeAt { clip, offset, gain });
            return;
        }

        // Single primary click
        if lanes_resp.clicked_by(PointerButton::Primary)
            && let Some(pos) = lanes_resp.interact_pointer_pos()
        {
            let clicked_frame = metrics.x_to_frame(pos.x);
            match hit_test(pos, lane_rects, metrics, project) {
                HitTarget::Keyframe { clip, .. }
                | HitTarget::FadeIn { clip }
                | HitTarget::FadeOut { clip }
                | HitTarget::TrimLeft { clip }
                | HitTarget::TrimRight { clip }
                | HitTarget::ClipBody { clip } => {
                    project.selected_clip = Some(clip);
                    project.active_track = clip.track_id;
                    *cursor = clicked_frame;
                    *out_event = Some(CanvasEvent::Seek(clicked_frame));
                }
                HitTarget::TrackEmpty(tid) => {
                    project.active_track = tid;
                    project.selected_clip = None;
                    *cursor = clicked_frame;
                    *out_event = Some(CanvasEvent::Seek(clicked_frame));
                }
                HitTarget::None => {
                    *cursor = clicked_frame;
                    *out_event = Some(CanvasEvent::Seek(clicked_frame));
                }
            }
            return;
        }

        // Primary drag start (edit clip / keyframe / fade / trim)
        if !pan_mode
            && !alt
            && lanes_resp.drag_started_by(PointerButton::Primary)
            && let Some(pos) = ui
                .input(|i| i.pointer.press_origin())
                .or_else(|| lanes_resp.interact_pointer_pos())
        {
            match hit_test(pos, lane_rects, metrics, project) {
                HitTarget::Keyframe { clip, point_idx } => {
                    project.selected_clip = Some(clip);
                    project.active_track = clip.track_id;
                    project.push_undo();
                    self.drag = Some(DragAction::MoveKeyframe { clip, point_idx });
                }
                HitTarget::FadeIn { clip } => {
                    project.selected_clip = Some(clip);
                    project.active_track = clip.track_id;
                    project.push_undo();
                    self.drag = Some(DragAction::FadeIn { clip });
                }
                HitTarget::FadeOut { clip } => {
                    project.selected_clip = Some(clip);
                    project.active_track = clip.track_id;
                    project.push_undo();
                    self.drag = Some(DragAction::FadeOut { clip });
                }
                HitTarget::TrimLeft { clip } => {
                    project.selected_clip = Some(clip);
                    project.active_track = clip.track_id;
                    project.push_undo();
                    self.drag = Some(DragAction::TrimLeft { clip });
                }
                HitTarget::TrimRight { clip } => {
                    project.selected_clip = Some(clip);
                    project.active_track = clip.track_id;
                    project.push_undo();
                    self.drag = Some(DragAction::TrimRight { clip });
                }
                HitTarget::ClipBody { clip } => {
                    project.selected_clip = Some(clip);
                    project.active_track = clip.track_id;
                    if let Some(c) = project.clip(clip) {
                        let grab_frame = metrics.x_to_frame(pos.x);
                        let grab_offset = grab_frame as i64 - c.timeline_start as i64;
                        project.push_undo();
                        self.drag = Some(DragAction::MoveClip {
                            clip,
                            grab_offset_frames: grab_offset,
                        });
                    }
                }
                HitTarget::TrackEmpty(tid) => {
                    project.active_track = tid;
                    let f = metrics.x_to_frame(pos.x);
                    *cursor = f;
                    *out_event = Some(CanvasEvent::Seek(f));
                    self.drag = Some(DragAction::ScrubPlayhead);
                }
                HitTarget::None => {}
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn update_active_drag(
        &mut self,
        ui: &mut Ui,
        lane_rects: &[(u64, Rect)],
        metrics: LaneMetrics,
        project: &mut Project,
        view_start: &mut u64,
        view_frames: &mut u64,
        cursor: &mut u64,
        extent: u64,
        snap_enabled: bool,
        ripple_mode: bool,
        out_event: &mut Option<CanvasEvent>,
    ) {
        let pointer_down = ui.input(|i| i.pointer.any_down());
        let pointer_pos = ui.input(|i| i.pointer.interact_pos());

        let Some(action) = self.drag.clone() else {
            self.snap_guide = None;
            return;
        };

        // Overview drags are handled inside draw_overview_bar.
        if matches!(
            action,
            DragAction::OverviewMove { .. }
                | DragAction::OverviewResizeLeft
                | DragAction::OverviewResizeRight
        ) {
            if !pointer_down {
                self.drag = None;
            }
            return;
        }

        if let Some(pos) = pointer_pos {
            let snap_threshold = if snap_enabled {
                metrics.px_to_frames(9.0).max(1)
            } else {
                0
            };

            match action {
                DragAction::ScrubPlayhead => {
                    let f = metrics.x_to_frame(pos.x);
                    *cursor = f;
                    *out_event = Some(CanvasEvent::Seek(f));
                }
                DragAction::Pan {
                    press_x,
                    orig_start,
                } => {
                    ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
                    let dx = pos.x - press_x;
                    let delta_frames =
                        (-f64::from(dx) / f64::from(metrics.width) * *view_frames as f64).round()
                            as i64;
                    let max_start = extent.saturating_sub(*view_frames);
                    *view_start = if delta_frames < 0 {
                        orig_start.saturating_sub(delta_frames.unsigned_abs())
                    } else {
                        orig_start
                            .saturating_add(delta_frames as u64)
                            .min(max_start)
                    };
                }
                DragAction::MoveClip {
                    clip,
                    grab_offset_frames,
                } => {
                    ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
                    let group_shift = ripple_mode || ui.input(|i| i.modifiers.shift);
                    if let Some(c) = project.clip(clip).cloned() {
                        let raw_frame = metrics.x_to_frame(pos.x) as i64 - grab_offset_frames;
                        let candidate = raw_frame.max(0) as u64;
                        let (snapped, guide) = project.snap_clip_start(
                            candidate,
                            c.length,
                            c.id,
                            *cursor,
                            snap_threshold,
                        );
                        self.snap_guide = guide;

                        if group_shift {
                            project.shift_clip_and_following(clip, snapped);
                            *out_event = Some(CanvasEvent::Mutated(format!(
                                "联动后移片段至 {}",
                                clock(snapped, PROJECT_RATE)
                            )));
                        } else {
                            let target_track = lane_rects
                                .iter()
                                .find(|&&(_, r)| pos.y >= r.top() && pos.y <= r.bottom())
                                .map(|&(tid, _)| tid)
                                .unwrap_or(clip.track_id);

                            if let Some(new_ref) =
                                project.set_clip_position(clip, target_track, snapped)
                            {
                                self.drag = Some(DragAction::MoveClip {
                                    clip: new_ref,
                                    grab_offset_frames,
                                });
                                *out_event = Some(CanvasEvent::Mutated(format!(
                                    "移动片段至 {}",
                                    clock(snapped, PROJECT_RATE)
                                )));
                            }
                        }
                    }
                }
                DragAction::TrimLeft { clip } => {
                    ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
                    let candidate = metrics.x_to_frame(pos.x);
                    let (snapped, guide) =
                        project.snap_edge(candidate, clip.clip_id, *cursor, snap_threshold);
                    self.snap_guide = guide;
                    project.trim_clip_left(clip, snapped);
                    *out_event = Some(CanvasEvent::Mutated("已裁剪片段起点".into()));
                }
                DragAction::TrimRight { clip } => {
                    ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
                    let candidate = metrics.x_to_frame(pos.x);
                    let (snapped, guide) =
                        project.snap_edge(candidate, clip.clip_id, *cursor, snap_threshold);
                    self.snap_guide = guide;
                    project.trim_clip_right(clip, snapped);
                    *out_event = Some(CanvasEvent::Mutated("已裁剪片段终点".into()));
                }
                DragAction::FadeIn { clip } => {
                    ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
                    if let Some(c) = project.clip_mut(clip) {
                        let f = metrics.x_to_frame(pos.x);
                        let dur = f.saturating_sub(c.timeline_start).min(c.length);
                        c.fade_in_frames = dur;
                        let sec = dur as f32 / PROJECT_RATE as f32;
                        *out_event = Some(CanvasEvent::Mutated(format!("淡入时长 {sec:.2} 秒")));
                    }
                }
                DragAction::FadeOut { clip } => {
                    ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
                    if let Some(c) = project.clip_mut(clip) {
                        let f = metrics.x_to_frame(pos.x);
                        let dur = c.timeline_end().saturating_sub(f).min(c.length);
                        c.fade_out_frames = dur;
                        let sec = dur as f32 / PROJECT_RATE as f32;
                        *out_event = Some(CanvasEvent::Mutated(format!("淡出时长 {sec:.2} 秒")));
                    }
                }
                DragAction::MoveKeyframe { clip, point_idx } => {
                    ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
                    if let Some((_, lane_rect)) =
                        lane_rects.iter().find(|&&(tid, _)| tid == clip.track_id)
                    {
                        let wave_rect = clip_wave_rect(*lane_rect);
                        if let Some(c) = project.clip_mut(clip)
                            && point_idx < c.envelope.len()
                        {
                            let frame = metrics.x_to_frame(pos.x);
                            let mut new_offset =
                                frame.saturating_sub(c.timeline_start).min(c.length);
                            // Keep ordering between neighbor points while dragging so indices stay stable.
                            if point_idx > 0 {
                                new_offset = new_offset
                                    .max(c.envelope[point_idx - 1].offset.saturating_add(1));
                            }
                            if point_idx + 1 < c.envelope.len() {
                                new_offset = new_offset
                                    .min(c.envelope[point_idx + 1].offset.saturating_sub(1));
                            }
                            let new_gain = y_to_gain(pos.y, wave_rect);
                            c.envelope[point_idx].offset = new_offset;
                            c.envelope[point_idx].gain = new_gain;
                            *out_event = Some(CanvasEvent::Mutated(format!(
                                "关键帧 {}  ·  {:.0}%",
                                clock(new_offset, PROJECT_RATE),
                                new_gain * 100.0
                            )));
                        }
                    }
                }
                DragAction::OverviewMove { .. }
                | DragAction::OverviewResizeLeft
                | DragAction::OverviewResizeRight => unreachable!(),
            }
        }

        if !pointer_down {
            self.drag = None;
            self.snap_guide = None;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_overview_bar(
        &mut self,
        ui: &mut Ui,
        project: &Project,
        view_start: &mut u64,
        view_frames: &mut u64,
        cursor: u64,
        extent: u64,
        height: f32,
    ) {
        let (rect, response) =
            ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click_and_drag());
        let painter = ui.painter_at(rect);
        painter.rect(
            rect,
            4.0,
            PLOT,
            Stroke::new(1.0_f32, LINE),
            StrokeKind::Inside,
        );
        let area = rect.shrink2(vec2(6.0, 4.0));
        if !area.is_positive() || extent == 0 {
            return;
        }
        let x = |f: u64| area.left() + area.width() * (f as f64 / extent as f64) as f32;
        let frame_at_x = |px: f32| {
            let frac = f64::from(((px - area.left()) / area.width()).clamp(0.0, 1.0));
            (extent as f64 * frac).round() as u64
        };

        // Miniature clip blocks across all tracks
        let rows = project.tracks.len().max(1);
        let row_h = (area.height() / rows as f32).max(2.0);
        for (i, track) in project.tracks.iter().enumerate() {
            let y0 = area.top() + i as f32 * row_h + 1.0;
            let y1 = (area.top() + (i + 1) as f32 * row_h - 1.0).max(y0 + 1.5);
            let col = track_color(track.color_idx).gamma_multiply(if track.mute { 0.25 } else { 0.65 });
            for clip in &track.clips {
                let x0 = x(clip.timeline_start.min(extent));
                let x1 = x(clip.timeline_end().min(extent)).max(x0 + 2.0);
                painter.rect_filled(Rect::from_min_max(pos2(x0, y0), pos2(x1, y1)), 1.5, col);
            }
        }

        // Viewport slider thumb
        let raw_left = x((*view_start).min(extent));
        let raw_right = x((*view_start).saturating_add(*view_frames).min(extent));
        let min_thumb = 18.0_f32.min(area.width());
        let (thumb_left, thumb_right) = if raw_right - raw_left < min_thumb {
            let center = (raw_left + raw_right) * 0.5;
            let left = (center - min_thumb * 0.5)
                .clamp(area.left(), (area.right() - min_thumb).max(area.left()));
            (left, left + min_thumb)
        } else {
            (raw_left, raw_right)
        };
        let thumb = Rect::from_min_max(
            pos2(thumb_left, rect.top() + 1.5),
            pos2(thumb_right, rect.bottom() - 1.5),
        );

        if *view_frames < extent {
            let dim = Color32::from_rgba_unmultiplied(8, 13, 18, 128);
            if thumb.left() > rect.left() + 1.0 {
                painter.rect_filled(
                    Rect::from_min_max(
                        pos2(rect.left() + 1.0, rect.top() + 1.0),
                        pos2(thumb.left(), rect.bottom() - 1.0),
                    ),
                    0.0,
                    dim,
                );
            }
            if thumb.right() < rect.right() - 1.0 {
                painter.rect_filled(
                    Rect::from_min_max(
                        pos2(thumb.right(), rect.top() + 1.0),
                        pos2(rect.right() - 1.0, rect.bottom() - 1.0),
                    ),
                    0.0,
                    dim,
                );
            }
        }

        painter.rect(
            thumb,
            3.0,
            ACCENT.gamma_multiply(0.14),
            Stroke::new(1.5_f32, ACCENT.gamma_multiply(0.85)),
            StrokeKind::Inside,
        );
        if thumb.width() >= 28.0 {
            let gy = (thumb.center().y - 5.0)..=(thumb.center().y + 5.0);
            let gs = Stroke::new(1.2_f32, ACCENT.gamma_multiply(0.75));
            painter.vline(thumb.left() + 4.0, gy.clone(), gs);
            painter.vline(thumb.right() - 4.0, gy, gs);
        }

        // Playhead indicator
        let ph = x(cursor.min(extent));
        painter.vline(
            ph,
            (rect.top() + 2.0)..=(rect.bottom() - 2.0),
            Stroke::new(1.2_f32, Color32::WHITE),
        );

        let can_resize = thumb.width() >= 26.0;
        let edge_hit = |px: f32| -> Option<DragAction> {
            if !can_resize {
                return None;
            }
            if (px - thumb.left()).abs() <= 5.0 {
                Some(DragAction::OverviewResizeLeft)
            } else if (px - thumb.right()).abs() <= 5.0 {
                Some(DragAction::OverviewResizeRight)
            } else {
                None
            }
        };

        if let Some(hover) = response.hover_pos() {
            let icon = match &self.drag {
                Some(DragAction::OverviewResizeLeft | DragAction::OverviewResizeRight) => {
                    CursorIcon::ResizeHorizontal
                }
                Some(DragAction::OverviewMove { .. }) => CursorIcon::Grabbing,
                None if edge_hit(hover.x).is_some() => CursorIcon::ResizeHorizontal,
                None if *view_frames < extent
                    && (thumb.left()..=thumb.right()).contains(&hover.x) =>
                {
                    CursorIcon::Grab
                }
                None => CursorIcon::PointingHand,
                _ => CursorIcon::Default,
            };
            ui.ctx().set_cursor_icon(icon);
        }

        if response.dragged_by(PointerButton::Primary)
            || response.drag_stopped_by(PointerButton::Primary)
        {
            if let Some(pointer) = response.interact_pointer_pos() {
                if self.drag.is_none() {
                    let press = ui.input(|i| i.pointer.press_origin()).unwrap_or(pointer);
                    let mode = edge_hit(press.x).unwrap_or_else(|| {
                        if (thumb.left()..=thumb.right()).contains(&press.x) {
                            DragAction::OverviewMove {
                                grab_x: press.x - thumb.left(),
                            }
                        } else {
                            DragAction::OverviewMove {
                                grab_x: thumb.width() * 0.5,
                            }
                        }
                    });
                    self.drag = Some(mode);
                }
                let view_end = (*view_start).saturating_add(*view_frames).min(extent);
                match self.drag.clone() {
                    Some(DragAction::OverviewMove { grab_x }) if *view_frames < extent => {
                        let travel = (area.width() - thumb.width()).max(1.0);
                        let t = ((pointer.x - area.left() - grab_x) / travel).clamp(0.0, 1.0);
                        let max_start = extent - *view_frames;
                        *view_start = (f64::from(t) * max_start as f64).round() as u64;
                    }
                    Some(DragAction::OverviewResizeLeft) => {
                        let new_start =
                            frame_at_x(pointer.x).min(view_end.saturating_sub(MIN_VIEW_FRAMES));
                        *view_start = new_start;
                        *view_frames = view_end - new_start;
                    }
                    Some(DragAction::OverviewResizeRight) => {
                        let new_end = frame_at_x(pointer.x)
                            .max((*view_start).saturating_add(MIN_VIEW_FRAMES))
                            .min(extent);
                        *view_frames = new_end - *view_start;
                    }
                    _ => {}
                }
            }
        } else if response.clicked_by(PointerButton::Primary)
            && *view_frames < extent
            && let Some(pointer) = response.interact_pointer_pos()
        {
            let center = frame_at_x(pointer.x);
            *view_start = center
                .saturating_sub(*view_frames / 2)
                .min(extent - *view_frames);
        }
    }
}

fn clip_rect_in_lane(clip: &Clip, lane_rect: Rect, metrics: LaneMetrics) -> Rect {
    let x0 = metrics.frame_to_x(clip.timeline_start);
    let x1 = metrics.frame_to_x(clip.timeline_end()).max(x0 + 4.0);
    Rect::from_min_max(
        pos2(x0, lane_rect.top() + 3.0),
        pos2(x1, lane_rect.bottom() - 3.0),
    )
}

fn clip_wave_rect(lane_rect: Rect) -> Rect {
    Rect::from_min_max(
        pos2(lane_rect.left(), lane_rect.top() + 3.0 + CLIP_HEADER_H),
        pos2(lane_rect.right(), lane_rect.bottom() - 4.0),
    )
}

fn draw_ruler(ui: &mut Ui, rect: Rect, metrics: LaneMetrics, cursor: u64) {
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 0.0, PANEL);
    painter.hline(rect.x_range(), rect.bottom(), Stroke::new(1.0_f32, LINE));

    let ticks = (rect.width() / 110.0).floor().clamp(2.0, 14.0) as usize;
    let tick_sec = metrics.view_frames as f64 / f64::from(PROJECT_RATE) / ticks as f64;
    for i in 0..=ticks {
        let frac = i as f64 / ticks as f64;
        let frame = metrics
            .view_start
            .saturating_add((metrics.view_frames as f64 * frac).round() as u64);
        let x = rect.left() + rect.width() * frac as f32;
        painter.vline(
            x,
            (rect.bottom() - 6.0)..=rect.bottom(),
            Stroke::new(1.0_f32, MUTED),
        );
        let align = if i == 0 {
            Align2::LEFT_CENTER
        } else if i == ticks {
            Align2::RIGHT_CENTER
        } else {
            Align2::CENTER_CENTER
        };
        let ts = stamp(frame, PROJECT_RATE);
        let (sec, dec) = ts.split_once('.').unwrap_or((&ts, "000"));
        let label = if tick_sec >= 10.0 {
            sec.to_owned()
        } else if tick_sec >= 1.0 {
            format!("{sec}.{}", &dec[..1.min(dec.len())])
        } else {
            format!("{sec}.{}", &dec[..3.min(dec.len())])
        };
        painter.text(
            pos2(x + if i == 0 { 4.0 } else if i == ticks { -4.0 } else { 0.0 }, rect.center().y - 2.0),
            align,
            label,
            FontId::monospace(11.0),
            MUTED,
        );
    }

    // Playhead cap on ruler
    let px = metrics.frame_to_x(cursor);
    if px >= rect.left() - 6.0 && px <= rect.right() + 6.0 {
        painter.add(Shape::convex_polygon(
            vec![
                pos2(px - 6.0, rect.top() + 2.0),
                pos2(px + 6.0, rect.top() + 2.0),
                pos2(px, rect.bottom() - 1.0),
            ],
            Color32::WHITE,
            Stroke::NONE,
        ));
    }
}

fn draw_grid_lines(ui: &mut Ui, lanes_col: Rect) {
    let painter = ui.painter_at(lanes_col);
    let ticks = (lanes_col.width() / 110.0).floor().clamp(2.0, 14.0) as usize;
    let grid_stroke = Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(50, 65, 74, 85));
    for i in 1..ticks {
        let frac = i as f32 / ticks as f32;
        let x = lanes_col.left() + lanes_col.width() * frac;
        painter.vline(x, lanes_col.y_range(), grid_stroke);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_clip(
    ui: &mut Ui,
    lane_rect: Rect,
    metrics: LaneMetrics,
    clip: &Clip,
    asset: Option<&super::asset::AudioAsset>,
    color: Color32,
    selected: bool,
    dimmed: bool,
) {
    let full_rect = clip_rect_in_lane(clip, lane_rect, metrics);
    if full_rect.right() < lane_rect.left() || full_rect.left() > lane_rect.right() {
        return;
    }
    let vis_rect = full_rect.intersect(lane_rect);
    let painter = ui.painter_at(vis_rect);

    let alpha_mult = if dimmed { 0.45 } else { 1.0 };
    let body_fill = Color32::from_rgba_unmultiplied(
        (f32::from(color.r()) * 0.16) as u8 + 14,
        (f32::from(color.g()) * 0.16) as u8 + 20,
        (f32::from(color.b()) * 0.16) as u8 + 26,
        235,
    );
    let hdr_fill = Color32::from_rgba_unmultiplied(
        color.r(),
        color.g(),
        color.b(),
        (if selected { 88.0 } else { 52.0 } * alpha_mult) as u8,
    );

    // Clip card body
    painter.rect_filled(full_rect, 4.0, body_fill);
    let hdr_rect = Rect::from_min_max(
        full_rect.min,
        pos2(full_rect.right(), full_rect.top() + CLIP_HEADER_H),
    );
    painter.rect_filled(hdr_rect, 4.0, hdr_fill);

    // Clip label inside header strip
    if vis_rect.width() > 28.0 {
        let vol_badge = if clip.envelope.is_empty() && (clip.volume - 1.0).abs() > 0.01 {
            format!("{} ({:.0}%)", clip.name, clip.volume * 100.0)
        } else if !clip.envelope.is_empty() {
            format!("{} [包络]", clip.name)
        } else {
            clip.name.clone()
        };
        painter.text(
            pos2(vis_rect.left() + 6.0, hdr_rect.center().y),
            Align2::LEFT_CENTER,
            vol_badge,
            FontId::proportional(11.0),
            if dimmed { MUTED } else { Color32::WHITE },
        );
    }

    // Waveform area
    let wave_rect = Rect::from_min_max(
        pos2(full_rect.left(), hdr_rect.bottom() + 1.0),
        pos2(full_rect.right(), full_rect.bottom() - 2.0),
    );
    let mid_y = wave_rect.center().y;
    painter.hline(
        vis_rect.x_range(),
        mid_y,
        Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 22)),
    );

    if let Some(asset) = asset {
        let vis_x0 = vis_rect.left().floor() as i32;
        let vis_x1 = vis_rect.right().ceil() as i32;
        let max_half_h = wave_rect.height() * 0.45;
        let scale = max_half_h / 32768.0;
        let ghost_color = color.gamma_multiply(0.22 * alpha_mult);
        let wave_color = color.gamma_multiply(0.92 * alpha_mult);

        for ix in vis_x0..vis_x1 {
            let x = ix as f32 + 0.5;
            let f0 = metrics.x_to_frame(ix as f32);
            let f1 = metrics.x_to_frame(ix as f32 + 1.0).max(f0 + 1);
            if f1 <= clip.timeline_start || f0 >= clip.timeline_end() {
                continue;
            }
            let rel0 = f0.saturating_sub(clip.timeline_start);
            let rel1 = f1.saturating_sub(clip.timeline_start).min(clip.length).max(rel0 + 1);
            let (lo, hi) = asset.peak_for_range(
                clip.source_start + rel0,
                clip.source_start + rel1,
            );
            let g = clip.gain_at((rel0 + rel1) / 2);

            // Faint original waveform ghost when attenuated so quiet BGM transients stay visible
            if g < 0.88 {
                let y_hi = (mid_y - f32::from(hi) * scale).clamp(wave_rect.top(), wave_rect.bottom());
                let y_lo = (mid_y - f32::from(lo) * scale).clamp(wave_rect.top(), wave_rect.bottom());
                painter.line_segment([pos2(x, y_hi), pos2(x, y_lo)], Stroke::new(1.0_f32, ghost_color));
            }

            // Effective gain-scaled waveform
            let eff_hi = (f32::from(hi) * g * scale).clamp(-max_half_h, max_half_h);
            let eff_lo = (f32::from(lo) * g * scale).clamp(-max_half_h, max_half_h);
            painter.line_segment(
                [
                    pos2(x, mid_y - eff_hi - 0.35),
                    pos2(x, mid_y - eff_lo + 0.35),
                ],
                Stroke::new(1.15_f32, wave_color),
            );
        }
    }

    // Subtle 100% reference line when selected or envelope/fades active
    let (fi, fo) = clip.effective_fade_frames();
    let has_modulation =
        !clip.envelope.is_empty() || fi > 0 || fo > 0 || (clip.volume - 1.0).abs() > 0.01;
    if selected || has_modulation {
        let ref_y = gain_to_y(1.0, wave_rect);
        painter.hline(
            vis_rect.x_range(),
            ref_y,
            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 36)),
        );
    }

    // Fade-in & Fade-out shaded overlay regions
    let fade_shade = Color32::from_rgba_unmultiplied(8, 13, 18, 92);
    if fi > 0 {
        let fi_end_x = metrics.frame_to_x(clip.timeline_start + fi);
        let y_start = gain_to_y(clip.fade_in_start_gain, wave_rect);
        let y_end = gain_to_y(clip.base_gain(fi), wave_rect);
        painter.add(Shape::convex_polygon(
            vec![
                pos2(full_rect.left(), wave_rect.top()),
                pos2(fi_end_x, wave_rect.top()),
                pos2(fi_end_x, y_end),
                pos2(full_rect.left(), y_start),
            ],
            fade_shade,
            Stroke::NONE,
        ));
    }
    if fo > 0 {
        let fo_start_x = metrics.frame_to_x(clip.timeline_end() - fo);
        let y_start = gain_to_y(clip.base_gain(clip.length - fo), wave_rect);
        let y_end = gain_to_y(clip.fade_out_end_gain, wave_rect);
        painter.add(Shape::convex_polygon(
            vec![
                pos2(fo_start_x, wave_rect.top()),
                pos2(full_rect.right(), wave_rect.top()),
                pos2(full_rect.right(), y_end),
                pos2(fo_start_x, y_start),
            ],
            fade_shade,
            Stroke::NONE,
        ));
    }

    // Draw effective volume envelope curve polyline across visible clip
    if selected || has_modulation {
        let samples = ((vis_rect.width() / 4.0).ceil() as usize).clamp(2, 320);
        let mut pts = Vec::with_capacity(samples + 2);
        for s in 0..=samples {
            let x = vis_rect.left() + vis_rect.width() * (s as f32 / samples as f32);
            let f = metrics.x_to_frame(x);
            let rel = f
                .saturating_sub(clip.timeline_start)
                .min(clip.length.saturating_sub(1));
            let g = clip.gain_at(rel);
            pts.push(pos2(x, gain_to_y(g, wave_rect)));
        }
        painter.add(Shape::line(
            pts,
            Stroke::new(
                if selected { 1.8_f32 } else { 1.3_f32 },
                ENVELOPE_COLOR.gamma_multiply(if selected { 1.0 } else { 0.78 }),
            ),
        ));
    }

    // Draw envelope keyframe dots
    for pt in &clip.envelope {
        let kx = metrics.frame_to_x(clip.timeline_start + pt.offset);
        let ky = gain_to_y(pt.gain, wave_rect);
        if kx >= vis_rect.left() - 6.0 && kx <= vis_rect.right() + 6.0 {
            painter.circle(
                pos2(kx, ky),
                if selected { 4.5 } else { 3.5 },
                ENVELOPE_COLOR,
                Stroke::new(1.2_f32, PLOT),
            );
        }
    }

    // Draw top-corner draggable Fade-In & Fade-Out handles (when clip wide enough)
    if full_rect.width() >= 24.0 {
        let fi_x = metrics.frame_to_x(clip.timeline_start + fi);
        let fo_x = metrics.frame_to_x(clip.timeline_end() - fo);
        let hy = hdr_rect.bottom() + 4.0;
        if fi_x >= vis_rect.left() - 4.0 && fi_x <= vis_rect.right() + 4.0 {
            painter.circle(
                pos2(fi_x.max(full_rect.left() + 4.0), hy),
                3.8,
                if fi > 0 { ENVELOPE_COLOR } else { Color32::from_rgba_unmultiplied(230, 238, 239, 170) },
                Stroke::new(1.0_f32, PLOT),
            );
        }
        if fo_x >= vis_rect.left() - 4.0 && fo_x <= vis_rect.right() + 4.0 {
            painter.circle(
                pos2(fo_x.min(full_rect.right() - 4.0), hy),
                3.8,
                if fo > 0 { ENVELOPE_COLOR } else { Color32::from_rgba_unmultiplied(230, 238, 239, 170) },
                Stroke::new(1.0_f32, PLOT),
            );
        }
    }

    // Clip border
    let border = if selected {
        Stroke::new(2.0_f32, Color32::WHITE)
    } else {
        Stroke::new(1.0_f32, color.gamma_multiply(0.75 * alpha_mult))
    };
    painter.rect_stroke(full_rect, 4.0, border, StrokeKind::Inside);
}

enum HitTarget {
    Keyframe { clip: ClipRef, point_idx: usize },
    FadeIn { clip: ClipRef },
    FadeOut { clip: ClipRef },
    TrimLeft { clip: ClipRef },
    TrimRight { clip: ClipRef },
    ClipBody { clip: ClipRef },
    TrackEmpty(u64),
    None,
}

fn hit_test(
    pos: Pos2,
    lane_rects: &[(u64, Rect)],
    metrics: LaneMetrics,
    project: &Project,
) -> HitTarget {
    let Some(&(track_id, lane_rect)) = lane_rects
        .iter()
        .find(|&&(_, r)| pos.y >= r.top() && pos.y <= r.bottom())
    else {
        return HitTarget::None;
    };
    let Some(track) = project.track(track_id) else {
        return HitTarget::None;
    };
    let wave_rect = clip_wave_rect(lane_rect);

    // Check clips in reverse order (top-most drawn clip wins if overlapping)
    for clip in track.clips.iter().rev() {
        let rect = clip_rect_in_lane(clip, lane_rect, metrics);
        let expanded = rect.expand(6.0);
        if !expanded.contains(pos) {
            continue;
        }
        let cref = ClipRef {
            track_id,
            clip_id: clip.id,
        };

        // 1. Keyframe dots (highest priority)
        for (idx, pt) in clip.envelope.iter().enumerate() {
            let kx = metrics.frame_to_x(clip.timeline_start + pt.offset);
            let ky = gain_to_y(pt.gain, wave_rect);
            if pos.distance(pos2(kx, ky)) <= 8.0 {
                return HitTarget::Keyframe {
                    clip: cref,
                    point_idx: idx,
                };
            }
        }

        // 2. Fade-in & Fade-out handles
        if rect.width() >= 24.0 {
            let (fi, fo) = clip.effective_fade_frames();
            let hy = rect.top() + CLIP_HEADER_H + 4.0;
            let fi_x = metrics
                .frame_to_x(clip.timeline_start + fi)
                .max(rect.left() + 4.0);
            let fo_x = metrics
                .frame_to_x(clip.timeline_end() - fo)
                .min(rect.right() - 4.0);
            if pos.distance(pos2(fi_x, hy)) <= 8.0 {
                return HitTarget::FadeIn { clip: cref };
            }
            if pos.distance(pos2(fo_x, hy)) <= 8.0 {
                return HitTarget::FadeOut { clip: cref };
            }
        }

        // 3. Left / Right trim edges
        if rect.contains(pos) || (pos.y >= rect.top() && pos.y <= rect.bottom()) {
            let edge_margin = (rect.width() * 0.2).clamp(4.0, 7.0);
            if (pos.x - rect.left()).abs() <= edge_margin {
                return HitTarget::TrimLeft { clip: cref };
            }
            if (pos.x - rect.right()).abs() <= edge_margin {
                return HitTarget::TrimRight { clip: cref };
            }
            if rect.contains(pos) {
                return HitTarget::ClipBody { clip: cref };
            }
        }
    }

    HitTarget::TrackEmpty(track_id)
}

fn read_wheel_gestures(ui: &Ui, area_width: f32) -> (f64, f64) {
    ui.input(|i| {
        let mut steps = 0.0;
        let mut pan_px = 0.0;
        for event in &i.events {
            match event {
                egui::Event::MouseWheel {
                    unit,
                    delta,
                    modifiers,
                } if modifiers.command || modifiers.ctrl || modifiers.mac_cmd => {
                    let units_per_step = match unit {
                        egui::MouseWheelUnit::Point => 40.0,
                        egui::MouseWheelUnit::Line | egui::MouseWheelUnit::Page => 1.0,
                    };
                    steps += f64::from(delta.y) / units_per_step;
                }
                egui::Event::MouseWheel {
                    unit,
                    delta,
                    modifiers,
                } if !modifiers.command
                    && !modifiers.ctrl
                    && !modifiers.mac_cmd
                    && delta.x != 0.0 =>
                {
                    let px_per_unit = match unit {
                        egui::MouseWheelUnit::Point => 1.0,
                        egui::MouseWheelUnit::Line => 40.0,
                        egui::MouseWheelUnit::Page => f64::from(area_width),
                    };
                    pan_px += f64::from(delta.x) * px_per_unit;
                }
                egui::Event::Zoom(factor) if *factor > 0.0 && factor.is_finite() => {
                    steps += f64::from(*factor).log(1.5);
                }
                _ => {}
            }
        }
        (steps, pan_px)
    })
}
