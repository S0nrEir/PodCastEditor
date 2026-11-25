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
