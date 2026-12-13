use super::*;
use crate::{audio::Track, edit::Plan, studio::View};
use egui::{Event, Modifiers, MouseWheelUnit, PointerButton, RawInput};
use std::path::Path;

// Exercise the same wheel and pointer events egui-winit supplies to the desktop widget.
fn draw(ctx: &egui::Context, view: &View, rate: u32, events: Vec<Event>) -> Option<Gesture> {
    let mut gesture = None;
    let input = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(416.0, 300.0))),
        events,
        ..Default::default()
    };
    let _ = ctx.run(input, |ctx| {
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ctx, |ui| {
                gesture = Timeline {
                    peaks: &view.peaks,
                    frames: view.plan.frames,
                    window: &view.window,
                    rate,
                    marks: &[0..5, view.plan.frames - 5..view.plan.frames],
                    selection: Some(0..1),
                    cursor: 0,
                    editable: true,
                }
                .draw(ui);
            });
    });
    gesture
}

fn wheel(ctrl: bool, steps: f32) -> Event {
    Event::MouseWheel {
        unit: MouseWheelUnit::Line,
        delta: vec2(0.0, steps),
        modifiers: Modifiers {
            ctrl,
            ..Default::default()
        },
    }
}

#[test]
fn wheel_zoom_and_drag_share_original_time_coordinates() {
    let track = Track::open(Path::new("samples/jfk.wav")).unwrap();
    let mut view = View::new(&track, track.original()).unwrap();
    let ctx = egui::Context::default();
    let quarter = pos2(108.0, 80.0); // Plot edges are x=8 and x=408.
    let middle = pos2(208.0, 80.0);
    let button = |pos, pressed| Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    draw(&ctx, &view, track.rate, vec![]);
    assert!(
        draw(
            &ctx,
            &view,
            track.rate,
            vec![Event::PointerMoved(pos2(108.0, 250.0)), wheel(true, 1.0)]
        )
        .is_none()
    );
    assert!(
        draw(
            &ctx,
            &view,
            track.rate,
            vec![Event::PointerMoved(quarter), wheel(false, 1.0)]
        )
        .is_none()
    );
    let Some(Gesture::Zoom(range)) = draw(&ctx, &view, track.rate, vec![wheel(true, 10.0)]) else {
        panic!("expected zoom")
    };
    view.set_window(&track, range).unwrap();
    let anchor = track.frames / 4;
    let width = view.window.end - view.window.start;
    assert!(width < track.frames / 50);
    assert_eq!(frame_at(&view.window, 0.25), anchor);

    draw(&ctx, &view, track.rate, vec![button(quarter, true)]);
    let Some(Gesture::Select(selected)) =
        draw(&ctx, &view, track.rate, vec![Event::PointerMoved(middle)])
    else {
        panic!("expected drag")
    };
    assert_eq!(selected, anchor..view.window.start + width.div_ceil(2));
    draw(&ctx, &view, track.rate, vec![button(middle, false)]);
    draw(
        &ctx,
        &view,
        track.rate,
        vec![Event::PointerMoved(quarter), button(quarter, true)],
    );
    let Some(Gesture::Seek(frame)) = draw(&ctx, &view, track.rate, vec![button(quarter, false)])
    else {
        panic!("expected seek")
    };
    assert_eq!(frame, anchor);

    let Some(Gesture::Zoom(full)) = draw(&ctx, &view, track.rate, vec![wheel(true, -40.0)]) else {
        panic!("expected zoom out")
    };
    assert_eq!(full, 0..track.frames);
    assert_eq!(
        zoom_window(&full, track.frames, track.rate, 1.0, 60.0),
        track.frames - 160..track.frames
    );
    assert_eq!(zoom_window(&(0..1), 1, track.rate, 0.0, 60.0), 0..1);
}

#[test]
fn zoomed_result_waveform_uses_exact_samples_across_a_cut() {
    let path = Path::new("samples/jfk.wav");
    let track = Track::open(path).unwrap();
    let plan = Plan::from_marks(track.frames, std::slice::from_ref(&(32000..64000))).unwrap();
    let mut result = View::new(&track, plan).unwrap();
    result.set_window(&track, 31920..32080).unwrap();
    let mut wav = hound::WavReader::open(path).unwrap();
    let samples: Vec<_> = wav.samples::<i16>().map(Result::unwrap).collect();
    let expected: Vec<_> = samples[31920..32000]
        .iter()
        .chain(&samples[64000..64080])
        .map(|&s| (s.min(0), s.max(0)))
        .collect();
    assert_eq!(result.peaks, expected);
}

#[test]
fn mac_command_wheel_pinch_zoom_and_horizontal_pan_work() {
    let ctx = egui::Context::default();
    let total = 48_000u64 * 10; // 10 seconds at 48 kHz
    let peaks = vec![(-1000i16, 1000i16); 2048];
    let mut window = 0..total;
    let quarter = pos2(108.0, 80.0); // Plot edges are x=8 and x=408.

    let run = |window: &Span, events: Vec<Event>| -> Option<Gesture> {
        let mut gesture = None;
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(416.0, 300.0))),
            events,
            ..Default::default()
        };
        let _ = ctx.run(input, |ctx| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ctx, |ui| {
                    gesture = Timeline {
                        peaks: &peaks,
                        frames: total,
                        window,
                        rate: 48_000,
                        marks: &[],
                        selection: None,
                        cursor: 0,
                        editable: true,
                    }
                    .draw(ui);
                });
        });
        gesture
    };

    // Prime hover position over waveform
    run(&window, vec![Event::PointerMoved(quarter)]);

    // 1. Mac Command + MouseWheel (no ctrl!) zooms in anchored at pointer
    let mac_cmd = Modifiers {
        command: true,
        mac_cmd: true,
        ctrl: false,
        ..Default::default()
    };
    let Some(Gesture::Zoom(zoomed_cmd)) = run(
        &window,
        vec![Event::MouseWheel {
            unit: MouseWheelUnit::Line,
            delta: vec2(0.0, 4.0),
            modifiers: mac_cmd,
        }],
    ) else {
        panic!("expected Command+wheel zoom on macOS")
    };
    assert!(zoomed_cmd.end - zoomed_cmd.start < total / 4);
    assert_eq!(frame_at(&zoomed_cmd, 0.25), total / 4);
    window = zoomed_cmd;

    // 2. Trackpad pinch-to-zoom (Event::Zoom) zooms in further
    let before = window.end - window.start;
    let Some(Gesture::Zoom(zoomed_pinch)) = run(&window, vec![Event::Zoom(2.0)]) else {
        panic!("expected pinch Event::Zoom")
    };
    let after = zoomed_pinch.end - zoomed_pinch.start;
    assert!((after as f64 - before as f64 / 2.0).abs() <= 2.0);
    window = zoomed_pinch;

    // 3. Horizontal two-finger swipe pans the zoomed window without changing width
    let pan_start = window.start;
    let pan_width = window.end - window.start;
    let Some(Gesture::Zoom(panned)) = run(
        &window,
        vec![Event::MouseWheel {
            unit: MouseWheelUnit::Point,
            delta: vec2(-40.0, 0.0),
            modifiers: Modifiers::NONE,
        }],
    ) else {
        panic!("expected horizontal swipe pan when zoomed")
    };
    assert_eq!(panned.end - panned.start, pan_width);
    assert!(panned.start > pan_start);
}

#[test]
fn timeline_drag_pan_and_overview_slider_navigate_zoomed_track() {
    let ctx = egui::Context::default();
    let total = 48_000u64 * 20; // 20 seconds
    let peaks = vec![(-1200i16, 1200i16); 2048];
    let mut window = 240_000..480_000; // 5s..10s (width = 5s)
    let button = |pos, pressed| Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };

    let run_timeline = |window: &Span, pan_mode: bool, events: Vec<Event>| -> Option<Gesture> {
        let mut gesture = None;
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(416.0, 220.0))),
            events,
            ..Default::default()
        };
        let _ = ctx.run(input, |ctx| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ctx, |ui| {
                    gesture = Timeline {
                        peaks: &peaks,
                        frames: total,
                        window,
                        rate: 48_000,
                        marks: &[],
                        selection: None,
                        cursor: 300_000,
                        editable: true,
                    }
                    .draw_interactive(ui, 160.0, Color32::WHITE, pan_mode);
                });
        });
        gesture
    };

    // 1. In pan_mode, dragging left slides window forward (later in time) while keeping width
    let start_pos = pos2(258.0, 80.0);
    let end_pos = pos2(158.0, 80.0); // -100px out of 400px plot = +25% of 240_000 = +60_000 frames
    run_timeline(&window, true, vec![Event::PointerMoved(start_pos)]);
    run_timeline(&window, true, vec![button(start_pos, true)]);
    let Some(Gesture::Zoom(panned)) =
        run_timeline(&window, true, vec![Event::PointerMoved(end_pos)])
    else {
        panic!("expected drag-pan gesture")
    };
    assert_eq!(panned, 300_000..540_000);
    run_timeline(&panned, true, vec![button(end_pos, false)]);
    window = panned;

    // 2. Clicking in pan_mode still seeks the playhead
    let click_pos = pos2(208.0, 80.0); // 50% of window
    run_timeline(&window, true, vec![Event::PointerMoved(click_pos)]);
    run_timeline(&window, true, vec![button(click_pos, true)]);
    let Some(Gesture::Seek(frame)) = run_timeline(&window, true, vec![button(click_pos, false)])
    else {
        panic!("expected click to seek in pan_mode")
    };
    assert_eq!(frame, 420_000);

    // 3. Overview slider: clicking near the right jumps viewport centered there, dragging slides it
    let ctx2 = egui::Context::default();
    let run_overview = |window: &Span, events: Vec<Event>| -> Option<Span> {
        let mut next = None;
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(412.0, 60.0))),
            events,
            ..Default::default()
        };
        let _ = ctx2.run(input, |ctx| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ctx, |ui| {
                    next = Overview {
                        peaks: &peaks,
                        frames: total,
                        window,
                        rate: 48_000,
                        marks: &[],
                        selection: None,
                        cursor: 300_000,
                        interactive: true,
                    }
                    .draw(ui, 32.0, Color32::WHITE);
                });
        });
        next
    };

    // Plot area is x=6..406 (width 400). Window is 300k..540k out of 960k (thumb x=131..231).
    let far_right = pos2(356.0, 16.0);
    run_overview(&window, vec![Event::PointerMoved(far_right)]);
    run_overview(&window, vec![button(far_right, true)]);
    let Some(jumped) = run_overview(&window, vec![button(far_right, false)]) else {
        panic!("expected overview click to jump viewport")
    };
    assert_eq!(jumped.end - jumped.start, 240_000);
    assert!(jumped.start > window.start);

    // Drag the overview thumb left back toward the start
    let thumb_mid = pos2(340.0, 16.0);
    let drag_left = pos2(120.0, 16.0);
    run_overview(&jumped, vec![Event::PointerMoved(thumb_mid)]);
    run_overview(&jumped, vec![button(thumb_mid, true)]);
    let Some(slid) = run_overview(&jumped, vec![Event::PointerMoved(drag_left)]) else {
        panic!("expected overview drag to slide viewport")
    };
    assert_eq!(slid.end - slid.start, 240_000);
    assert!(slid.start < jumped.start);
    run_overview(&slid, vec![button(drag_left, false)]);
}
