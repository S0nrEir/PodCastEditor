use super::{ACCENT, CUT, LINE, MUTED, PLOT};
use crate::{
    audio::peak_stride,
    edit::{Span, stamp},
};
use eframe::egui::{
    self, Align2, Color32, CursorIcon, FontId, PointerButton, Pos2, Rect, Sense, Stroke,
    StrokeKind, Ui, pos2, vec2,
};

#[cfg(test)]
mod tests;

pub enum Gesture {
    Seek(u64),
    Select(Span),
    Zoom(Span),
}

pub struct Timeline<'a> {
    pub peaks: &'a [(i16, i16)],
    pub frames: u64,
    pub window: &'a Span,
    pub rate: u32,
    pub marks: &'a [Span],
    pub selection: Option<Span>,
    pub cursor: u64,
    pub editable: bool,
}

fn frame_at(window: &Span, fraction: f64) -> u64 {
    window.start + ((window.end - window.start) as f64 * fraction.clamp(0.0, 1.0)).round() as u64
}

pub(super) fn zoom_window(
    window: &Span,
    total: u64,
    rate: u32,
    fraction: f64,
    steps: f64,
) -> Span {
    if total == 0 || window.is_empty() {
        return 0..0;
    }
    let width = (window.end - window.start) as f64 / 1.5_f64.powf(steps.clamp(-64.0, 64.0));
    let minimum = u64::from(rate.div_ceil(100)).min(total);
    let width = (width.round() as u64).clamp(minimum, total);
    let start = frame_at(window, fraction)
        .saturating_sub((fraction * width as f64).round() as u64)
        .min(total - width);
    start..start + width
}

pub(super) fn zoom_hint(ctx: &egui::Context) -> &'static str {
    if ctx.os() == egui::os::OperatingSystem::Mac {
        "⌘+滚轮 / 双指捏合缩放"
    } else {
        "Ctrl + 滚轮缩放"
    }
}

#[derive(Clone)]
struct PanAnchor {
    press_x: f32,
    window: Span,
}

#[derive(Clone, Copy)]
enum OverviewDrag {
    Move { grab_x: f32 },
    ResizeLeft,
    ResizeRight,
}

pub struct Overview<'a> {
    pub peaks: &'a [(i16, i16)],
    pub frames: u64,
    pub window: &'a Span,
    pub rate: u32,
    pub marks: &'a [Span],
    pub selection: Option<Span>,
    pub cursor: u64,
    pub interactive: bool,
}

impl Overview<'_> {
    pub fn draw(&self, ui: &mut Ui, height: f32, playhead_color: Color32) -> Option<Span> {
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
        if !area.is_positive() || self.frames == 0 || self.window.is_empty() {
            return None;
        }
        let x = |frame: u64| area.left() + area.width() * (frame as f64 / self.frames as f64) as f32;
        let frame_at_x = |px: f32| {
            let frac = f64::from(((px - area.left()) / area.width()).clamp(0.0, 1.0));
            (self.frames as f64 * frac).round() as u64
        };

        let mid = area.center().y;
        painter.hline(area.x_range(), mid, Stroke::new(1.0_f32, LINE));

        // Miniature marks and selection
        for mark in self.marks {
            let s = mark.start.min(self.frames)..mark.end.min(self.frames);
            if !s.is_empty() {
                let r = Rect::from_min_max(pos2(x(s.start), area.top()), pos2(x(s.end), area.bottom()));
                painter.rect_filled(r, 0.0, Color32::from_rgba_unmultiplied(244, 133, 104, 48));
            }
        }
        if let Some(s) = &self.selection {
            let s = s.start.min(self.frames)..s.end.min(self.frames);
            if !s.is_empty() {
                let r = Rect::from_min_max(pos2(x(s.start), area.top()), pos2(x(s.end), area.bottom()));
                painter.rect_filled(r, 0.0, Color32::from_rgba_unmultiplied(91, 184, 241, 56));
            }
        }

        // Miniature full-track waveform
        let cols = (area.width() as usize).max(1);
        let stride = peak_stride(self.frames);
        let wave_color = ACCENT.gamma_multiply(0.58);
        let scale = (area.height() * 0.45) / 32768.0;
        for col in 0..cols {
            let a = (self.frames * col as u64 / cols as u64 / stride) as usize;
            let b = (self.frames * (col + 1) as u64)
                .div_ceil(cols as u64)
                .div_ceil(stride) as usize;
            let b = b.min(self.peaks.len());
            let a = a.min(b);
            let (lo, hi) = self.peaks[a..b]
                .iter()
                .fold((0i16, 0i16), |(lo, hi), &(a, b)| (lo.min(a), hi.max(b)));
            let xx = area.left() + (col as f32 + 0.5) * area.width() / cols as f32;
            painter.line_segment(
                [
                    pos2(xx, mid - f32::from(hi) * scale - 0.35),
                    pos2(xx, mid - f32::from(lo) * scale + 0.35),
                ],
                Stroke::new(1.0_f32, wave_color),
            );
        }

        // Viewport slider thumb
        let visible = self.window.end.saturating_sub(self.window.start).min(self.frames);
        let raw_left = x(self.window.start.min(self.frames));
        let raw_right = x(self.window.end.min(self.frames));
        let min_thumb = 16.0_f32.min(area.width());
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

        // Dim outside the visible window when zoomed in
        if visible < self.frames {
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
            let grip_y = (thumb.center().y - 5.0)..=(thumb.center().y + 5.0);
            let grip_stroke = Stroke::new(1.2_f32, ACCENT.gamma_multiply(0.75));
            painter.vline(thumb.left() + 4.0, grip_y.clone(), grip_stroke);
            painter.vline(thumb.right() - 4.0, grip_y, grip_stroke);
        }

        // Playhead indicator on overview
        let playhead = x(self.cursor.min(self.frames));
        painter.vline(
            playhead,
            (rect.top() + 2.0)..=(rect.bottom() - 2.0),
            Stroke::new(1.2_f32, playhead_color),
        );

        let drag_id = response.id.with("overview-drag");
        if !self.interactive || !ui.is_enabled() {
            ui.ctx().data_mut(|d| d.remove::<OverviewDrag>(drag_id));
            return None;
        }

        let can_resize = thumb.width() >= 26.0;
        let edge_hit = |px: f32| -> Option<OverviewDrag> {
            if !can_resize {
                return None;
            }
            if (px - thumb.left()).abs() <= 5.0 {
                Some(OverviewDrag::ResizeLeft)
            } else if (px - thumb.right()).abs() <= 5.0 {
                Some(OverviewDrag::ResizeRight)
            } else {
                None
            }
        };

        let active_drag: Option<OverviewDrag> = ui.ctx().data(|d| d.get_temp(drag_id));
        if let Some(hover) = response.hover_pos() {
            let cursor_icon = match active_drag {
                Some(OverviewDrag::ResizeLeft | OverviewDrag::ResizeRight) => {
                    CursorIcon::ResizeHorizontal
                }
                Some(OverviewDrag::Move { .. }) => CursorIcon::Grabbing,
                None if edge_hit(hover.x).is_some() => CursorIcon::ResizeHorizontal,
                None if visible < self.frames && (thumb.left()..=thumb.right()).contains(&hover.x) => {
                    CursorIcon::Grab
                }
                None => CursorIcon::PointingHand,
            };
            ui.ctx().set_cursor_icon(cursor_icon);
        }

        let mut next = None;
        let min_width = u64::from(self.rate.div_ceil(100)).min(self.frames).max(1);
        if response.dragged_by(PointerButton::Primary)
            || response.drag_stopped_by(PointerButton::Primary)
        {
            if let Some(pointer) = response.interact_pointer_pos() {
                let mode = active_drag.unwrap_or_else(|| {
                    let press = ui.input(|i| i.pointer.press_origin()).unwrap_or(pointer);
                    let m = edge_hit(press.x).unwrap_or_else(|| {
                        if (thumb.left()..=thumb.right()).contains(&press.x) {
                            OverviewDrag::Move {
                                grab_x: press.x - thumb.left(),
                            }
                        } else {
                            OverviewDrag::Move {
                                grab_x: thumb.width() * 0.5,
                            }
                        }
                    });
                    ui.ctx().data_mut(|d| d.insert_temp(drag_id, m));
                    m
                });
                match mode {
                    OverviewDrag::Move { grab_x } if visible < self.frames => {
                        let travel = (area.width() - thumb.width()).max(1.0);
                        let t = ((pointer.x - area.left() - grab_x) / travel).clamp(0.0, 1.0);
                        let max_start = self.frames - visible;
                        let start = (f64::from(t) * max_start as f64).round() as u64;
                        let range = start..start + visible;
                        if range != *self.window {
                            next = Some(range);
                        }
                    }
                    OverviewDrag::ResizeLeft => {
                        let new_start =
                            frame_at_x(pointer.x).min(self.window.end.saturating_sub(min_width));
                        let range = new_start..self.window.end;
                        if range != *self.window {
                            next = Some(range);
                        }
                    }
                    OverviewDrag::ResizeRight => {
                        let new_end = frame_at_x(pointer.x)
                            .max(self.window.start.saturating_add(min_width))
                            .min(self.frames);
                        let range = self.window.start..new_end;
                        if range != *self.window {
                            next = Some(range);
                        }
                    }
                    _ => {}
                }
            }
        } else if response.clicked_by(PointerButton::Primary)
            && visible < self.frames
            && let Some(pointer) = response.interact_pointer_pos()
        {
            let center = frame_at_x(pointer.x);
            let start = center
                .saturating_sub(visible / 2)
                .min(self.frames - visible);
            let range = start..start + visible;
            if range != *self.window {
                next = Some(range);
            }
        }

        if !response.is_pointer_button_down_on() {
            ui.ctx().data_mut(|d| d.remove::<OverviewDrag>(drag_id));
        }
        next
    }
}

impl Timeline<'_> {
    #[cfg(test)]
    pub fn draw(&self, ui: &mut Ui) -> Option<Gesture> {
        self.draw_interactive(ui, 188.0, Color32::WHITE, false)
    }

    pub fn draw_interactive(
        &self,
        ui: &mut Ui,
        height: f32,
        playhead_color: Color32,
        pan_mode: bool,
    ) -> Option<Gesture> {
        let (rect, response) =
            ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click_and_drag());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 5, PLOT);
        let area = Rect::from_min_max(rect.min + vec2(8.0, 12.0), rect.max - vec2(8.0, 28.0));
        let visible = self.window.end.saturating_sub(self.window.start);
        if visible == 0 || self.frames == 0 {
            let mid = area.center().y;
            painter.hline(area.x_range(), mid, Stroke::new(1.0_f32, LINE));
            return None;
        }
        let x = |frame: u64| {
            area.left()
                + area.width() * ((frame - self.window.start) as f64 / visible as f64) as f32
        };
        let fraction = |p: Pos2| f64::from(((p.x - area.left()) / area.width()).clamp(0.0, 1.0));
        let ticks = (area.width() / 100.0).floor().clamp(2.0, 12.0) as usize;
        for i in 0..=ticks {
            let frame = frame_at(self.window, i as f64 / ticks as f64);
            let xx = x(frame);
            painter.vline(xx, area.y_range(), Stroke::new(1.0_f32, LINE));
            let align = if i == 0 {
                Align2::LEFT_CENTER
            } else if i == ticks {
                Align2::RIGHT_CENTER
            } else {
                Align2::CENTER_CENTER
            };
            let tick_seconds = visible as f64 / f64::from(self.rate) / ticks as f64;
            let timestamp = stamp(frame, self.rate);
            let (seconds, decimal) = timestamp.split_once('.').unwrap();
            let digits = if tick_seconds >= 10.0 {
                0
            } else if tick_seconds >= 1.0 {
                1
            } else if tick_seconds >= 0.001 {
                3
            } else {
                decimal.len()
            };
            let label = if digits == 0 {
                seconds.to_owned()
            } else {
                format!("{seconds}.{}", &decimal[..digits])
            };
            painter.text(
                pos2(xx, rect.bottom() - 13.0),
                align,
                label,
                FontId::monospace(11.0),
                MUTED,
            );
        }
        let clipped = |s: &Span| s.start.max(self.window.start)..s.end.min(self.window.end);
        for mark in self.marks.iter().map(clipped).filter(|s| !s.is_empty()) {
            let r = Rect::from_min_max(
                pos2(x(mark.start), area.top()),
                pos2(x(mark.end), area.bottom()),
            );
            painter.rect_filled(r, 0, Color32::from_rgba_unmultiplied(244, 133, 104, 43));
            painter.hline(r.x_range(), r.top(), Stroke::new(3.0_f32, CUT));
        }
        if let Some(s) = &self.selection
            && !clipped(s).is_empty()
        {
            let part = clipped(s);
            let r = Rect::from_min_max(
                pos2(x(part.start), area.top()),
                pos2(x(part.end), area.bottom()),
            );
            painter.rect_filled(r, 0, Color32::from_rgba_unmultiplied(91, 184, 241, 48));
            for edge in [s.start, s.end]
                .into_iter()
                .filter(|f| (self.window.start..=self.window.end).contains(f))
            {
                painter.vline(
                    x(edge),
                    area.y_range(),
                    Stroke::new(1.5_f32, egui::Color32::LIGHT_BLUE),
                );
            }
        }
        let mid = area.center().y;
        painter.hline(area.x_range(), mid, Stroke::new(1.0_f32, LINE));
        let cols = (area.width() as usize).max(1);
        let stride = peak_stride(visible);
        for col in 0..cols {
            let a = (visible * col as u64 / cols as u64 / stride) as usize;
            let b = (visible * (col + 1) as u64)
                .div_ceil(cols as u64)
                .div_ceil(stride) as usize;
            let b = b.min(self.peaks.len());
            let a = a.min(b);
            let (lo, hi) = self.peaks[a..b]
                .iter()
                .fold((0i16, 0i16), |(lo, hi), &(a, b)| (lo.min(a), hi.max(b)));
            let xx = area.left() + (col as f32 + 0.5) * area.width() / cols as f32;
            let scale = (area.height() * 0.47) / 32768.0;
            painter.line_segment(
                [
                    pos2(xx, mid - f32::from(hi) * scale - 0.45),
                    pos2(xx, mid - f32::from(lo) * scale + 0.45),
                ],
                Stroke::new(1.2_f32, ACCENT),
            );
        }
        if (self.window.start..=self.window.end).contains(&self.cursor) {
            let playhead = x(self.cursor);
            painter.vline(
                playhead,
                area.y_range(),
                Stroke::new(1.4_f32, playhead_color),
            );
            let top = area.top();
            painter.add(egui::Shape::convex_polygon(
                vec![
                    pos2(playhead - 4.0, top),
                    pos2(playhead + 4.0, top),
                    pos2(playhead, top + 6.0),
                ],
                playhead_color,
                Stroke::NONE,
            ));
        }
        if ui.is_enabled()
            && !response.dragged()
            && let Some(pos) = response.hover_pos()
        {
            let (steps, pan_px): (f64, f64) = ui.input(|i| {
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
                                egui::MouseWheelUnit::Page => f64::from(area.width()),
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
            });
            if steps != 0.0 {
                let next = zoom_window(self.window, self.frames, self.rate, fraction(pos), steps);
                if next != *self.window {
                    return Some(Gesture::Zoom(next));
                }
            }
            if pan_px != 0.0 && visible < self.frames && area.width() > 0.0 {
                let delta_frames = (-pan_px / f64::from(area.width()) * visible as f64).round() as i64;
                if delta_frames != 0 {
                    let max_start = self.frames - visible;
                    let start = if delta_frames < 0 {
                        self.window.start.saturating_sub(delta_frames.unsigned_abs())
                    } else {
                        self.window.start.saturating_add(delta_frames as u64).min(max_start)
                    };
                    let next = start..start + visible;
                    if next != *self.window {
                        return Some(Gesture::Zoom(next));
                    }
                }
            }
        }
        let pan_id = response.id.with("timeline-pan");
        let press_origin = ui.input(|i| i.pointer.press_origin());
        let alt_held = ui.input(|i| i.modifiers.alt);
        let secondary_or_middle_drag = response.dragged_by(PointerButton::Secondary)
            || response.drag_stopped_by(PointerButton::Secondary)
            || response.dragged_by(PointerButton::Middle)
            || response.drag_stopped_by(PointerButton::Middle);
        let primary_drag = response.dragged_by(PointerButton::Primary)
            || response.drag_stopped_by(PointerButton::Primary);
        let started_on_ruler = press_origin.is_some_and(|p| p.y >= area.bottom());
        let active_pan: Option<PanAnchor> = ui.ctx().data(|d| d.get_temp(pan_id));
        let wants_pan = active_pan.is_some()
            || secondary_or_middle_drag
            || (primary_drag && (pan_mode || alt_held || started_on_ruler));

        if ui.is_enabled() && visible < self.frames {
            if active_pan.is_some() {
                ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
            } else if let Some(hover) = response.hover_pos()
                && (pan_mode || alt_held || hover.y >= area.bottom())
            {
                ui.ctx().set_cursor_icon(CursorIcon::Grab);
            }
        }

        if ui.is_enabled()
            && wants_pan
            && (primary_drag || secondary_or_middle_drag)
            && let Some(current) = response.interact_pointer_pos()
        {
            if visible < self.frames && area.width() > 0.0 {
                let anchor = active_pan.unwrap_or_else(|| {
                    let a = PanAnchor {
                        press_x: press_origin.map_or(current.x, |p| p.x),
                        window: self.window.clone(),
                    };
                    ui.ctx().data_mut(|d| d.insert_temp(pan_id, a.clone()));
                    a
                });
                let total_dx = current.x - anchor.press_x;
                let anchor_visible = anchor.window.end.saturating_sub(anchor.window.start);
                let delta_frames =
                    (-f64::from(total_dx) / f64::from(area.width()) * anchor_visible as f64).round()
                        as i64;
                let max_start = self.frames.saturating_sub(anchor_visible);
                let start = if delta_frames < 0 {
                    anchor
                        .window
                        .start
                        .saturating_sub(delta_frames.unsigned_abs())
                } else {
                    anchor
                        .window
                        .start
                        .saturating_add(delta_frames as u64)
                        .min(max_start)
                };
                if !response.is_pointer_button_down_on() {
                    ui.ctx().data_mut(|d| d.remove::<PanAnchor>(pan_id));
                }
                let next = start..start + anchor_visible;
                if next != *self.window {
                    return Some(Gesture::Zoom(next));
                }
            }
            if !response.is_pointer_button_down_on() {
                ui.ctx().data_mut(|d| d.remove::<PanAnchor>(pan_id));
            }
            return None;
        }
        if !response.is_pointer_button_down_on() && active_pan.is_some() {
            ui.ctx().data_mut(|d| d.remove::<PanAnchor>(pan_id));
        }

        if self.editable
            && !pan_mode
            && primary_drag
            && let (Some(start), Some(current)) = (press_origin, response.interact_pointer_pos())
        {
            let (a, b) = (
                frame_at(self.window, fraction(start)),
                frame_at(self.window, fraction(current)),
            );
            return Some(Gesture::Select(a.min(b)..a.max(b)));
        }
        if response.clicked_by(PointerButton::Primary)
            && let Some(p) = response.interact_pointer_pos()
        {
            return Some(Gesture::Seek(frame_at(self.window, fraction(p))));
        }
        None
    }
}
