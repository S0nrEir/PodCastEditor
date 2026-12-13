use super::*;
use std::{fs, path::Path, thread, time::Instant};

pub(super) fn wait_for_work(page: &mut Recording) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while page.working() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
        page.poll();
    }
    assert!(!page.working(), "{}", page.status);
}

pub(super) fn write_fixture(
    path: &Path,
    rate: u32,
    channels: u16,
    samples: impl IntoIterator<Item = i16>,
) {
    let mut out = hound::WavWriter::create(
        path,
        hound::WavSpec {
            channels,
            sample_rate: rate,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        },
    )
    .unwrap();
    for sample in samples {
        out.write_sample(sample).unwrap();
    }
    out.finalize().unwrap();
}

#[test]
fn converted_intro_preserves_timing_and_channel_content_across_blocks() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("开场.wav");
    let dest = dir.path().join("转换.wav");
    // The stereo source carries the tone only on the right. Downmixing must retain it.
    for (rate, channels, dest_rate, dest_channels) in [
        (44100, 2, 48000, 1),
        (48000, 1, 16000, 2),
        (16000, 2, 16000, 1),
    ] {
        let frames = 8201;
        let tone =
            |i, rate| (std::f64::consts::TAU * 250.0 * i as f64 / f64::from(rate)).sin() * 12000.;
        write_fixture(
            &source,
            rate,
            channels,
            (0..frames).flat_map(|i| {
                let signal = tone(i, rate).round() as i16;
                (0..channels).map(move |c| if channels == 2 && c == 0 { 0 } else { signal })
            }),
        );
        let track = Track::open(&source).unwrap();
        let expected = (frames as f64 * f64::from(dest_rate) / f64::from(rate)).round() as u64;
        crate::audio::export_wav(dest_rate, dest_channels, expected, &dest, true, |wav| {
            intro::write(&track, wav)
        })
        .unwrap();
        let mut wav = hound::WavReader::open(&dest).unwrap();
        assert_eq!(u64::from(wav.duration()), expected);
        let samples: Vec<i16> = wav.samples().collect::<hound::Result<_>>().unwrap();
        let one_frame = 12000. / f64::from(channels) * std::f64::consts::TAU * 250.
            / f64::from(rate.min(dest_rate));
        for i in 64..expected as usize - 64 {
            let expected_sample = tone(i, dest_rate) / f64::from(channels);
            for ch in 0..usize::from(dest_channels) {
                let value = samples[i * usize::from(dest_channels) + ch];
                assert!(
                    (f64::from(value) - expected_sample).abs() < one_frame + 2.,
                    "{rate} → {dest_rate}, frame {i}: {value}, expected {expected_sample}"
                );
            }
        }
    }
}

fn key(key: Key, pressed: bool) -> Event {
    Event::Key {
        key,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers: Modifiers::NONE,
    }
}

fn frame(ctx: &Context, page: &mut Recording, events: Vec<Event>) {
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1000., 680.),
        )),
        events,
        ..Default::default()
    };
    let _ = ctx.run(input, |ctx| page.show(ctx));
}

#[test]
fn manuscript_reader_scrolls_down_and_back_up() {
    let ctx = Context::default();
    super::super::theme(&ctx);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("提词稿.md");
    let source = std::env::var_os("PODCAST_TEST_SCRIPT")
        .map(|p| fs::read_to_string(p).unwrap())
        .unwrap_or_else(|| format!("{}\n全稿完", "## 试读\n\n正文。\n\n".repeat(120)));
    fs::write(&path, source).unwrap();
    let mut script = super::super::script::Script::default();
    script.open(&ctx, path);
    let mut page = Recording::default();
    assert!(page.load(script.reading_copy()));
    assert!(page.script.as_ref().unwrap().1.text.contains("全稿完"));
    frame(&ctx, &mut page, vec![]);
    let top = page.offset;
    frame(&ctx, &mut page, vec![key(Key::ArrowDown, true)]);
    assert!(page.offset > top);
    frame(
        &ctx,
        &mut page,
        vec![key(Key::ArrowDown, false), key(Key::ArrowUp, true)],
    );
    assert_eq!(page.offset, top);
}

#[test]
fn holding_shortcut_toggles_only_once() {
    let ctx = Context::default();
    let mut first = false;
    let mut second = false;
    let input = || egui::RawInput {
        events: vec![key(Key::R, true)],
        ..Default::default()
    };
    let _ = ctx.run(input(), |ctx| first = record_shortcut(ctx));
    let _ = ctx.run(input(), |ctx| second = record_shortcut(ctx));
    assert!(first);
    assert!(!second);
}

#[test]
fn delete_tail_and_middle_then_rerecord_and_seek_matches_every_sample() {
    use std::io::Read;

    let mut draft = Draft::new(16000, 1).unwrap();
    // Take 1: 10 frames with distinct amplitudes so every frame is identifiable.
    let take1: Vec<f32> = (1..=10).map(|i| i as f32 * 0.05).collect();
    input::push_test_take(&mut draft, 0, &take1);
    assert_eq!(draft.frames(), 10);

    // Delete the bad tail (frames 7..10) and append a replacement take.
    draft.delete_range(7..10).unwrap();
    assert_eq!(draft.frames(), 7);
    let take2: Vec<f32> = [-0.25, -0.5, -0.75].to_vec();
    let end = draft.frames();
    input::push_test_take(&mut draft, end, &take2);
    assert_eq!(draft.frames(), 10);
    // Starting a new take clears undo history so newly recorded audio isn't reverted.
    assert!(!draft.can_undo());

    // Delete a bad middle range (frames 2..5) and re-record right at frame 2.
    draft.delete_range(2..5).unwrap();
    assert_eq!(draft.frames(), 7);
    assert!(draft.can_undo());
    // Verify arbitrary-position reading across the splice (start at frame 1).
    let plan = draft.plan();
    let mut reader = draft.reader(&plan, 1).unwrap();
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes).unwrap();
    let read_from_1: Vec<i16> = bytes
        .chunks_exact(2)
        .map(|b| i16::from_le_bytes([b[0], b[1]]))
        .collect();
    let to_i16 = |v: f32| (v * 32768.0) as i16;
    assert_eq!(
        read_from_1,
        vec![
            to_i16(0.10),  // original frame 1
            to_i16(0.30),  // original frame 5
            to_i16(0.35),  // original frame 6
            to_i16(-0.25), // take2[0]
            to_i16(-0.50), // take2[1]
            to_i16(-0.75), // take2[2]
        ]
    );

    // Undo restores frames 2..5, then delete again and insert replacement at cursor=2.
    assert!(draft.undo());
    assert_eq!(draft.frames(), 10);
    draft.delete_range(2..5).unwrap();
    input::push_test_take(&mut draft, 2, &[0.75, -0.125]);
    assert_eq!(draft.frames(), 9);

    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("重录结果.wav");
    draft.export(&out, false, None).unwrap();
    let mut wav = hound::WavReader::open(&out).unwrap();
    let exported: Vec<i16> = wav.samples::<i16>().map(Result::unwrap).collect();
    assert_eq!(
        exported,
        vec![
            to_i16(0.05),
            to_i16(0.10),
            to_i16(0.75),
            to_i16(-0.125),
            to_i16(0.30),
            to_i16(0.35),
            to_i16(-0.25),
            to_i16(-0.50),
            to_i16(-0.75),
        ]
    );
}

#[test]
fn live_peaks_cover_wide_and_zoomed_views_across_deletions() {
    let mut draft = Draft::new(48000, 1).unwrap();
    // 600_000 frames => peak_stride = ceil(600_000 / 2048) = 293 >= RAW_PEAK_STRIDE (256),
    // exercising the in-memory PeakIndex path on full-track view and exact PCM on zoomed view.
    let mut take = vec![0.0f32; 600_000];
    take[1000] = 0.5;
    take[300_000] = -0.75;
    take[550_000] = 0.25;
    input::push_test_take(&mut draft, 0, &take);

    let full_plan = draft.plan();
    let full_peaks = draft.waveform_range(&full_plan, 0..full_plan.frames).unwrap();
    assert!(!full_peaks.is_empty());
    let global_min = full_peaks.iter().map(|p| p.0).min().unwrap();
    let global_max = full_peaks.iter().map(|p| p.1).max().unwrap();
    assert_eq!(global_min, -24576);
    assert_eq!(global_max, 16384);

    // Delete the range containing the -0.75 spike (250_000..350_000).
    draft.delete_range(250_000..350_000).unwrap();
    assert_eq!(draft.frames(), 500_000);
    let edited_plan = draft.plan();
    let edited_full = draft
        .waveform_range(&edited_plan, 0..edited_plan.frames)
        .unwrap();
    assert_eq!(edited_full.iter().map(|p| p.0).min().unwrap(), 0);
    assert_eq!(edited_full.iter().map(|p| p.1).max().unwrap(), 16384);

    // Zoomed view around the spike at 550_000 - 100_000 = 450_000 reads exact samples.
    let zoomed = draft
        .waveform_range(&edited_plan, 449_990..450_010)
        .unwrap();
    assert_eq!(zoomed.len(), 20);
    assert_eq!(zoomed[10], (0, 8192));
}

#[test]
fn recording_ui_select_delete_keyboard_and_undo_flow() {
    let ctx = Context::default();
    super::super::theme(&ctx);
    let mut draft = Draft::new(16000, 1).unwrap();
    input::push_test_take(&mut draft, 0, &[0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8]);
    let mut page = Recording {
        draft: Some(draft),
        ..Default::default()
    };

    // Initial render builds waveform peaks and full window.
    frame(&ctx, &mut page, vec![]);
    assert_eq!(page.window, 0..8);
    assert_eq!(page.peaks.len(), 8);

    // Seek anywhere sets cursor and clears selection.
    page.select(2..6);
    assert_eq!(page.selection, Some(2..6));
    assert_eq!(page.cursor, 2);

    // Pressing Delete removes the selected range and lands cursor at cut point.
    frame(&ctx, &mut page, vec![key(Key::Delete, true)]);
    assert_eq!(page.draft.as_ref().unwrap().frames(), 4);
    assert_eq!(page.cursor, 2);
    assert_eq!(page.selection, None);

    // Next render refreshes peaks to the shortened track.
    frame(&ctx, &mut page, vec![key(Key::Delete, false)]);
    assert_eq!(page.window, 0..4);
    assert_eq!(page.peaks.len(), 4);

    // Deleting the entire track empties audio but keeps undo available.
    page.select(0..4);
    frame(&ctx, &mut page, vec![key(Key::Backspace, true)]);
    assert!(!page.has_audio());
    assert!(page.draft.as_ref().unwrap().can_undo());

    // Ctrl+Z (Command+Z) restores the deleted track.
    frame(
        &ctx,
        &mut page,
        vec![
            key(Key::Backspace, false),
            Event::Key {
                key: Key::Z,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::COMMAND,
            },
        ],
    );
    assert_eq!(page.draft.as_ref().unwrap().frames(), 4);
    assert!(page.has_audio());
}

#[test]
fn zoom_level_persists_across_delete_rerecord_and_undo() {
    let mut draft = Draft::new(16000, 1).unwrap();
    // 60 seconds at 16 kHz = 960_000 frames
    input::push_test_take(&mut draft, 0, &vec![0.1f32; 960_000]);
    let mut page = Recording {
        draft: Some(draft),
        ..Default::default()
    };
    let _ = page.sync_track_view();
    assert_eq!(page.window, 0..960_000);
    assert_eq!(page.zoom_width, None);

    // User zooms in to the last 10 seconds (160_000 frames).
    page.set_window(800_000..960_000, 960_000);
    assert_eq!(page.zoom_width, Some(160_000));

    // User deletes the last 3 seconds (48_000 frames) -> 912_000 frames left.
    page.select(912_000..960_000);
    page.delete_selection();
    assert_eq!(page.cursor, 912_000);
    assert_eq!(page.window, 752_000..912_000);
    assert_eq!(page.zoom_width, Some(160_000));

    // User resumes recording at the tail for 5 seconds (+80_000 -> 992_000 frames).
    {
        let d = page.draft.as_mut().unwrap();
        let end = d.frames();
        input::push_test_take(d, end, &vec![0.2f32; 80_000]);
    }
    page.cursor = 992_000;
    page.window = follow_cursor_window(&page.window, page.zoom_width, page.cursor, 992_000);
    // Zoom width is preserved (160_000), showing the trailing 10 seconds!
    assert_eq!(page.window, 832_000..992_000);

    // Middle insert recording stays steady inside the zoomed window until near the right margin.
    let mid_win = 400_000..560_000; // width 160_000, right margin = 32_000
    assert_eq!(
        follow_cursor_window(&mid_win, Some(160_000), 480_000, 992_000),
        mid_win
    );
    assert_eq!(
        follow_cursor_window(&mid_win, Some(160_000), 540_000, 992_000),
        412_000..572_000
    );

    // Clicking "显示全轨" clears zoom_width back to full-track mode.
    page.set_window(0..992_000, 992_000);
    assert_eq!(page.zoom_width, None);
    assert_eq!(
        follow_cursor_window(&page.window, page.zoom_width, 992_000, 1_050_000),
        0..1_050_000
    );
}

#[test]
#[ignore = "短暂使用真实默认麦克风，须手动运行"]
fn default_microphone_shortcut_resume_and_finish() {
    let ctx = Context::default();
    let mut page = Recording::default();
    frame(&ctx, &mut page, vec![key(Key::R, true)]);
    let deadline = Instant::now() + Duration::from_secs(180);
    while page.permission.is_some() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(100));
        page.poll();
    }
    assert!(page.capture.is_some(), "{}", page.status);
    let device = page.capture.as_ref().unwrap().device_name.clone();
    thread::sleep(Duration::from_millis(850));
    frame(&ctx, &mut page, vec![key(Key::R, false), key(Key::R, true)]);
    assert!(page.capture.is_none());
    let first = page.draft.as_ref().unwrap().frames();
    assert!(first > 0, "{}", page.status);
    thread::sleep(Duration::from_millis(200));
    assert_eq!(page.draft.as_ref().unwrap().frames(), first);
    frame(&ctx, &mut page, vec![key(Key::R, false), key(Key::R, true)]);
    assert!(page.capture.is_some(), "{}", page.status);
    thread::sleep(Duration::from_millis(850));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("真实麦克风自测.wav");
    page.finish(&ctx, |_| Some((path.clone(), false)));
    assert!(page.capture.is_none());
    let draft = page.draft.as_ref().unwrap();
    let (rate, channels, frames) = (draft.rate, draft.channels, draft.frames());
    assert!(frames > first);
    wait_for_work(&mut page);
    assert!(page.draft.is_none(), "{}", page.status);
    let mut wav = hound::WavReader::open(&path).unwrap();
    assert_eq!(
        (
            wav.spec().sample_rate,
            wav.spec().channels,
            u64::from(wav.duration())
        ),
        (rate, channels, frames)
    );
    let peak = wav
        .samples::<i16>()
        .map(|s| s.unwrap().unsigned_abs())
        .max()
        .unwrap();
    eprintln!("input={device}, rate={rate}, channels={channels}, frames={frames}, peak={peak}");
}
