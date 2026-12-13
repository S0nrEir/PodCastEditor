use super::{
    Multitrack,
    asset::{AudioAsset, PROJECT_CHANNELS, PROJECT_RATE},
    mixer::{MixPlan, MixRenderer, export_mix},
    model::{ClipRef, FadeCurve, Project},
};
use eframe::egui::{self, Event, Key, Modifiers, MouseWheelUnit, Pos2, RawInput, Rect, pos2, vec2};
use std::sync::Arc;
use tempfile::TempDir;

fn write_test_wav(
    dir: &TempDir,
    name: &str,
    rate: u32,
    channels: u16,
    frames: usize,
    sample_fn: impl Fn(usize, u16) -> i16,
) -> std::path::PathBuf {
    let path = dir.path().join(name);
    let spec = hound::WavSpec {
        channels,
        sample_rate: rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(&path, spec).unwrap();
    for f in 0..frames {
        for ch in 0..channels {
            writer.write_sample(sample_fn(f, ch)).unwrap();
        }
    }
    writer.finalize().unwrap();
    path
}

#[test]
fn import_wav_different_sample_rates_and_channels_converts_cleanly() {
    let dir = TempDir::new().unwrap();
    // 16 kHz mono voice (0.25s = 4000 frames -> 12000 frames at 48 kHz)
    let voice_path = write_test_wav(&dir, "voice_16k.wav", 16_000, 1, 4_000, |f, _| {
        ((f as f32 * 0.15).sin() * 12_000.0) as i16
    });
    // 44.1 kHz stereo music (0.5s = 22050 frames -> 24000 frames at 48 kHz)
    let music_path = write_test_wav(&dir, "bgm_44k.wav", 44_100, 2, 22_050, |f, ch| {
        let phase = if ch == 0 { 0.08 } else { 0.11 };
        ((f as f32 * phase).sin() * 18_000.0) as i16
    });

    let voice = AudioAsset::open(1, &voice_path).unwrap();
    assert_eq!(voice.original_rate, 16_000);
    assert_eq!(voice.original_channels, 1);
    assert_eq!(voice.frames, 12_000);
    let (vlo, vhi) = voice.peak_for_range(0, voice.frames);
    assert!(vlo < -5_000 && vhi > 5_000);

    let music = AudioAsset::open(2, &music_path).unwrap();
    assert_eq!(music.original_rate, 44_100);
    assert_eq!(music.original_channels, 2);
    assert_eq!(music.frames, 24_000);
    let (mlo, mhi) = music.peak_for_range(0, music.frames);
    assert!(mlo < -8_000 && mhi > 8_000);
}

#[test]
fn breath_cutting_split_ripple_delete_and_close_gap() {
    let mut project = Project::new();
    let voice_track = project.tracks[0].id;

    // 0..1000: sentence A (val 4000), 1000..1500: breath (val 900), 1500..3000: sentence B (val 8000)
    let mut samples = Vec::with_capacity(3000);
    for i in 0..3000 {
        let v = if i < 1000 {
            4000
        } else if i < 1500 {
            900
        } else {
            8000
        };
        samples.push((v, v));
    }
    let asset = Arc::new(AudioAsset::from_stereo_pcm(10, "voice", &samples).unwrap());
    let clip0 = project.register_and_place_asset(asset, Some(voice_track), Some(0));

    // Split before and after breath pause
    let (clip_a, rest) = project.split_clip(clip0, 1000).unwrap();
    let (clip_breath, clip_b) = project.split_clip(rest, 1500).unwrap();
    assert_eq!(project.track(voice_track).unwrap().clips.len(), 3);

    // Ripple delete the breath clip -> A (0..1000) and B (1000..2500) seamlessly connect!
    project.ripple_delete_clip(clip_breath).unwrap();
    let clips = &project.track(voice_track).unwrap().clips;
    assert_eq!(clips.len(), 2);
    assert_eq!(clips[0].id, clip_a.clip_id);
    assert_eq!(clips[0].timeline_start, 0);
    assert_eq!(clips[0].length, 1000);
    assert_eq!(clips[1].id, clip_b.clip_id);
    assert_eq!(clips[1].timeline_start, 1000);
    assert_eq!(clips[1].length, 1500);

    // Verify rendered audio has exact A followed immediately by B
    let plan = MixPlan::build(&project, 0, project.total_frames()).unwrap();
    let rendered = MixRenderer::new(plan).render_all().unwrap();
    assert_eq!(rendered.len(), 2500);
    assert_eq!(rendered[0], (4000, 4000));
    assert_eq!(rendered[999], (4000, 4000));
    assert_eq!(rendered[1000], (8000, 8000));
    assert_eq!(rendered[2499], (8000, 8000));

    // Undo restores breath, then test regular delete + close_gap_before
    assert!(project.undo());
    assert_eq!(project.track(voice_track).unwrap().clips.len(), 3);
    project.delete_clip(clip_breath).unwrap();
    assert_eq!(project.clip(clip_b).unwrap().timeline_start, 1500);
    let closed = project.close_gap_before(clip_b).unwrap();
    assert_eq!(closed, 500);
    assert_eq!(project.clip(clip_b).unwrap().timeline_start, 1000);
}

#[test]
fn real_world_podcast_bgm_swell_and_fade_out_via_split_fades() {
    let mut project = Project::new();
    let voice_track = project.tracks[0].id;
    let music_track = project.tracks[1].id;

    let voice_asset = Arc::new(
        AudioAsset::from_stereo_pcm(10, "host", &vec![(10_000, 10_000); 2000]).unwrap(),
    );
    let music_asset = Arc::new(
        AudioAsset::from_stereo_pcm(11, "song", &vec![(10_000, 10_000); 3000]).unwrap(),
    );

    // Voice speaks 0..1000, pauses 1000..3000 for music, resumes 3000..4000
    let v0 = project.register_and_place_asset(voice_asset, Some(voice_track), Some(0));
    let (_v_left, v_right) = project.split_clip(v0, 1000).unwrap();
    project.set_clip_position(v_right, voice_track, 3000);

    // Music plays 0..3000, split at 1000:
    // Segment 1 (0..1000): low 20% BGM under speech
    // Segment 2 (1000..3000): 100% volume, fade-in 500 frames from 20% -> 100%, fade-out 500 frames 100% -> 0%
    let m0 = project.register_and_place_asset(music_asset, Some(music_track), Some(0));
    let (m_bgm, m_feat) = project.split_clip(m0, 1000).unwrap();
    {
        let bgm = project.clip_mut(m_bgm).unwrap();
        bgm.volume = 0.20;
    }
    {
        let feat = project.clip_mut(m_feat).unwrap();
        feat.volume = 1.0;
        feat.fade_in_frames = 500;
        feat.fade_in_start_gain = 0.20;
        feat.fade_out_frames = 500;
        feat.fade_out_end_gain = 0.0;
        feat.fade_curve = FadeCurve::Smooth;
    }

    let plan = MixPlan::build(&project, 0, project.total_frames()).unwrap();
    let rendered = MixRenderer::new(plan).render_all().unwrap();
    assert_eq!(rendered.len(), 4000);

    // 0..1000: voice (10000) + 20% BGM (2000) = 12000
    assert_eq!(rendered[500].0, 12_000);

    // At 1000: music starts smoothly at 20% (2000), no sudden jump to 10000!
    assert_eq!(rendered[1000].0, 2_000);
    // Mid-swell (1250): ~60% (6000)
    assert!((rendered[1250].0 - 6_000).abs() <= 50);
    // Monotonically rising across 1000..1500
    for i in 1000..1499 {
        assert!(rendered[i + 1].0 >= rendered[i].0);
    }
    // Plateau (1500..2500): full 100% (10000)
    assert_eq!(rendered[2000].0, 10_000);
    // Mid fade-out (2750): ~50% (5000)
    assert!((rendered[2750].0 - 5_000).abs() <= 50);
    // Monotonically falling across 2500..3000
    for i in 2500..2999 {
        assert!(rendered[i + 1].0 <= rendered[i].0);
    }
    // End of fade-out reaches exact silence
    assert_eq!(rendered[2999].0, 0);
    // Host resumes speaking cleanly at 3000..4000
    assert_eq!(rendered[3000].0, 10_000);
    assert_eq!(rendered[3999].0, 10_000);
}

#[test]
fn real_world_no_gap_speech_one_click_music_break() {
    let mut project = Project::new();
    let voice_track = project.tracks[0].id;
    let music_track = project.tracks[1].id;

    // Continuous voice with NO recorded gap between sentence 1 (0..1000) and sentence 2 (1000..2000),
    // plus a second clip at 2000..2500
    let voice_asset = Arc::new(
        AudioAsset::from_stereo_pcm(20, "speech", &vec![(10_000, 10_000); 2000]).unwrap(),
    );
    let tail_asset = Arc::new(
        AudioAsset::from_stereo_pcm(21, "tail", &vec![(6_000, 6_000); 500]).unwrap(),
    );
    let music_asset = Arc::new(
        AudioAsset::from_stereo_pcm(22, "bgm", &vec![(10_000, 10_000); 5000]).unwrap(),
    );

    project.register_and_place_asset(voice_asset, Some(voice_track), Some(0));
    project.register_and_place_asset(tail_asset, Some(voice_track), Some(2000));
    let bgm_ref = project.register_and_place_asset(music_asset, Some(music_track), Some(0));
    project.clip_mut(bgm_ref).unwrap().volume = 0.20;

    // Playhead at 1000: detect crossing BGM clip on other track
    let found = project.find_music_clip_at(voice_track, 1000);
    assert_eq!(found, Some(bgm_ref));

    // One-click insert music break: open 1500 frames on voice track, swell 300, fade out 400 to 0%
    project
        .insert_music_break(voice_track, bgm_ref, 1000, 1500, 300, 400, 1.0, 0.0)
        .unwrap();

    // Voice track now has 3 clips: [0..1000], [2500..3500], [3500..4000]
    let vclips = &project.track(voice_track).unwrap().clips;
    assert_eq!(vclips.len(), 3);
    assert_eq!((vclips[0].timeline_start, vclips[0].timeline_end()), (0, 1000));
    assert_eq!((vclips[1].timeline_start, vclips[1].timeline_end()), (2500, 3500));
    assert_eq!((vclips[2].timeline_start, vclips[2].timeline_end()), (3500, 4000));

    // Render and verify smooth BGM -> swell -> showcase -> fade-out -> speech resumes!
    let plan = MixPlan::build(&project, 0, project.total_frames()).unwrap();
    let rendered = MixRenderer::new(plan).render_all().unwrap();
    assert_eq!(rendered[500].0, 12_000); // voice + 20% BGM
    assert_eq!(rendered[1000].0, 2_000); // starts swell at 20%
    assert!(rendered[1150].0 > 5_000 && rendered[1150].0 < 7_000); // mid-swell
    assert_eq!(rendered[1300].0, 10_000); // full 100% reached
    assert_eq!(rendered[1800].0, 10_000); // sustained music
    assert!(rendered[2300].0 > 4_000 && rendered[2300].0 < 6_000); // mid fade-out
    assert_eq!(rendered[2500].0, 10_000); // voice resumes cleanly, music faded to 0%
    assert_eq!(rendered[3600].0, 6_000); // tail clip shifted cleanly

    // Single Undo reverts BOTH voice gap AND BGM envelope!
    assert!(project.undo());
    assert_eq!(project.track(voice_track).unwrap().clips.len(), 2);
    assert!(project.clip(bgm_ref).unwrap().envelope.is_empty());
}

#[test]
fn ripple_group_drag_shifts_subsequent_clips_and_preserves_spacing() {
    let mut project = Project::new();
    let tid = project.tracks[0].id;
    let asset = Arc::new(AudioAsset::from_stereo_pcm(30, "a", &vec![(1000, 1000); 500]).unwrap());

    let c1 = project.register_and_place_asset(asset.clone(), Some(tid), Some(0));
    let c2 = project.register_and_place_asset(asset.clone(), Some(tid), Some(1500));
    let c3 = project.register_and_place_asset(asset, Some(tid), Some(2200));

    // Shift c2 right by 500 -> c3 follows by 500, c1 stays at 0
    project.shift_clip_and_following(c2, 2000);
    assert_eq!(project.clip(c1).unwrap().timeline_start, 0);
    assert_eq!(project.clip(c2).unwrap().timeline_start, 2000);
    assert_eq!(project.clip(c3).unwrap().timeline_start, 2700);

    // Shift c2 left by 800 -> c3 follows by -800
    project.shift_clip_and_following(c2, 1200);
    assert_eq!(project.clip(c1).unwrap().timeline_start, 0);
    assert_eq!(project.clip(c2).unwrap().timeline_start, 1200);
    assert_eq!(project.clip(c3).unwrap().timeline_start, 1900);
}

#[test]
fn export_mix_writes_valid_wav_matching_renderer_and_protects_source() {
    let dir = TempDir::new().unwrap();
    let src_path = write_test_wav(&dir, "source.wav", PROJECT_RATE, PROJECT_CHANNELS, 1000, |f, ch| {
        if ch == 0 {
            ((f as i32 * 7) % 10_000) as i16
        } else {
            -((f as i32 * 5) % 10_000) as i16
        }
    });
    let asset = Arc::new(AudioAsset::open(40, &src_path).unwrap());
    let mut project = Project::new();
    let t1 = project.tracks[0].id;
    let t2 = project.tracks[1].id;

    let c1 = project.register_and_place_asset(asset.clone(), Some(t1), Some(0));
    let c2 = project.register_and_place_asset(asset, Some(t2), Some(250));
    project.clip_mut(c1).unwrap().volume = 0.8;
    project.clip_mut(c2).unwrap().volume = 0.5;
    project.clip_mut(c2).unwrap().fade_in_frames = 200;

    // Overwriting imported source must fail
    let plan = MixPlan::build(&project, 0, project.total_frames()).unwrap();
    assert!(export_mix(plan.clone(), &src_path, true).is_err());

    // Export to new WAV and compare bit-for-bit against MixRenderer
    let out_path = dir.path().join("mixed.wav");
    export_mix(plan.clone(), &out_path, false).unwrap();
    let expected = MixRenderer::new(plan).render_all().unwrap();

    let mut reader = hound::WavReader::open(&out_path).unwrap();
    assert_eq!(reader.spec().sample_rate, PROJECT_RATE);
    assert_eq!(reader.spec().channels, PROJECT_CHANNELS);
    let actual: Vec<i16> = reader.samples::<i16>().map(Result::unwrap).collect();
    assert_eq!(actual.len(), expected.len() * 2);
    for (i, &(l, r)) in expected.iter().enumerate() {
        assert_eq!((actual[i * 2], actual[i * 2 + 1]), (l, r), "frame {i}");
    }
}

#[test]
fn ui_zoom_split_ripple_delete_and_undo_work_in_headless_egui() {
    let mut mt = Multitrack::default();
    let t1 = mt.project.tracks[0].id;
    let asset = Arc::new(
        AudioAsset::from_stereo_pcm(50, "demo", &vec![(5000, -5000); 48_000 * 4]).unwrap(),
    );
    mt.project.register_and_place_asset(asset, Some(t1), Some(0));
    mt.fit_all();
    let initial_view = mt.view_frames;

    let ctx = egui::Context::default();
    let run_frame = |mt: &mut Multitrack, events: Vec<Event>| {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1100.0, 700.0))),
            events,
            ..Default::default()
        };
        let _ = ctx.run(input, |ctx| {
            mt.show(ctx);
        });
    };

    // Initial draw
    run_frame(&mut mt, vec![]);
    assert_eq!(mt.project.track(t1).unwrap().clips.len(), 1);

    // Ctrl+Wheel zoom over the timeline lanes area
    run_frame(
        &mut mt,
        vec![
            Event::PointerMoved(pos2(450.0, 150.0)),
            Event::MouseWheel {
                unit: MouseWheelUnit::Line,
                delta: vec2(0.0, 3.0),
                modifiers: Modifiers::CTRL,
            },
        ],
    );
    assert!(mt.view_frames < initial_view);

    // Move cursor into middle of clip and press S to split
    mt.cursor = 48_000;
    run_frame(
        &mut mt,
        vec![Event::Key {
            key: Key::S,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }],
    );
    assert_eq!(mt.project.track(t1).unwrap().clips.len(), 2);

    // Split again at 2s, then Shift+Delete to ripple delete middle clip
    mt.cursor = 96_000;
    run_frame(
        &mut mt,
        vec![Event::Key {
            key: Key::S,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }],
    );
    assert_eq!(mt.project.track(t1).unwrap().clips.len(), 3);

    // Select middle clip (48000..96000) and Shift+Delete
    let mid_id = mt.project.track(t1).unwrap().clips[1].id;
    mt.project.selected_clip = Some(ClipRef {
        track_id: t1,
        clip_id: mid_id,
    });
    run_frame(
        &mut mt,
        vec![Event::Key {
            key: Key::Delete,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::SHIFT,
        }],
    );
    let clips = &mt.project.track(t1).unwrap().clips;
    assert_eq!(clips.len(), 2);
    assert_eq!(clips[1].timeline_start, 48_000);

    // Ctrl+Z / Cmd+Z undoes ripple delete
    run_frame(
        &mut mt,
        vec![Event::Key {
            key: Key::Z,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::COMMAND,
        }],
    );
    assert_eq!(mt.project.track(t1).unwrap().clips.len(), 3);
}
