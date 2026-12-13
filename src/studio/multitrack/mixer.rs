use super::{
    asset::{AudioAsset, FRAME_BYTES, PROJECT_CHANNELS, PROJECT_RATE},
    model::{Clip, MAX_GAIN, Project},
};
use crate::audio::export_wav;
use anyhow::{Context, Result, ensure};
use rodio::{OutputStream, Sink, Source};
use std::{
    fs::File,
    io::{BufReader, Read},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

#[derive(Clone)]
pub struct MixClip {
    pub asset: Arc<AudioAsset>,
    pub clip: Clip,
    pub track_volume: f32,
}

#[derive(Clone)]
pub struct MixPlan {
    pub start: u64,
    pub end: u64,
    pub clips: Vec<MixClip>,
    pub source_paths: Vec<PathBuf>,
}

impl MixPlan {
    pub fn build(project: &Project, start: u64, end: u64) -> Result<Self> {
        ensure!(end > start, "没有可播放或导出的音频内容");
        let any_solo = project.tracks.iter().any(|t| t.solo);
        let mut clips = Vec::new();
        let mut source_paths = Vec::new();
        for track in &project.tracks {
            if track.mute || (any_solo && !track.solo) {
                continue;
            }
            for clip in &track.clips {
                if clip.length == 0 || clip.timeline_end() <= start || clip.timeline_start >= end {
                    continue;
                }
                if let Some(asset) = project.assets.get(&clip.asset_id) {
                    if !source_paths.contains(&asset.path) {
                        source_paths.push(asset.path.clone());
                    }
                    clips.push(MixClip {
                        asset: asset.clone(),
                        clip: clip.clone(),
                        track_volume: track.volume.clamp(0.0, MAX_GAIN),
                    });
                }
            }
        }
        clips.sort_by_key(|mc| (mc.clip.timeline_start, mc.clip.id));
        Ok(Self {
            start,
            end,
            clips,
            source_paths,
        })
    }

    pub fn total_frames(&self) -> u64 {
        self.end.saturating_sub(self.start)
    }
}

pub struct MixRenderer {
    pos: u64,
    end: u64,
    clips: Vec<MixClip>,
    readers: Vec<Option<BufReader<File>>>,
    accum: Vec<f32>,
    pcm_buf: Vec<u8>,
}

impl MixRenderer {
    pub fn new(plan: MixPlan) -> Self {
        let count = plan.clips.len();
        Self {
            pos: plan.start,
            end: plan.end,
            clips: plan.clips,
            readers: (0..count).map(|_| None).collect(),
            accum: Vec::new(),
            pcm_buf: Vec::new(),
        }
    }

    pub fn render_chunk(&mut self, max_frames: usize, out_samples: &mut Vec<i16>) -> Result<usize> {
        let n = self.end.saturating_sub(self.pos).min(max_frames as u64) as usize;
        if n == 0 {
            out_samples.clear();
            return Ok(0);
        }
        let block_start = self.pos;
        let block_end = block_start + n as u64;
        self.accum.clear();
        self.accum.resize(n * usize::from(PROJECT_CHANNELS), 0.0);

        for (i, mc) in self.clips.iter().enumerate() {
            let c_start = mc.clip.timeline_start;
            let c_end = mc.clip.timeline_end();
            if c_end <= block_start {
                self.readers[i] = None;
                continue;
            }
            if c_start >= block_end {
                break;
            }
            let ov_start = c_start.max(block_start);
            let ov_end = c_end.min(block_end);
            let ov_len = ov_end - ov_start;
            let rel_start = ov_start - c_start;
            let src_frame = mc.clip.source_start.saturating_add(rel_start);
            let readable = mc.asset.frames.saturating_sub(src_frame).min(ov_len) as usize;
            if readable == 0 {
                if ov_end >= c_end {
                    self.readers[i] = None;
                }
                continue;
            }

            if self.readers[i].is_none() {
                self.readers[i] = Some(mc.asset.open_pcm_reader(src_frame)?);
            }
            let reader = self.readers[i].as_mut().unwrap();
            let byte_len = readable * FRAME_BYTES as usize;
            if self.pcm_buf.len() < byte_len {
                self.pcm_buf.resize(byte_len, 0);
            }
            reader.read_exact(&mut self.pcm_buf[..byte_len])?;

            let dst_offset = (ov_start - block_start) as usize;
            let track_vol = mc.track_volume;
            for f in 0..readable {
                let g = mc.clip.gain_at(rel_start + f as u64) * track_vol;
                if g == 0.0 {
                    continue;
                }
                let b = f * 4;
                let l = f32::from(i16::from_le_bytes([self.pcm_buf[b], self.pcm_buf[b + 1]]));
                let r = f32::from(i16::from_le_bytes([
                    self.pcm_buf[b + 2],
                    self.pcm_buf[b + 3],
                ]));
                let idx = (dst_offset + f) * 2;
                self.accum[idx] += l * g;
                self.accum[idx + 1] += r * g;
            }

            if ov_end >= c_end {
                self.readers[i] = None;
            }
        }

        out_samples.clear();
        out_samples.reserve(self.accum.len());
        for &s in &self.accum {
            out_samples.push(s.round().clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16);
        }
        self.pos = block_end;
        Ok(n)
    }

    #[cfg(test)]
    pub fn render_all(&mut self) -> Result<Vec<(i16, i16)>> {
        let mut out = Vec::new();
        let mut chunk = Vec::new();
        loop {
            let n = self.render_chunk(2048, &mut chunk)?;
            if n == 0 {
                break;
            }
            for pair in chunk.chunks_exact(2) {
                out.push((pair[0], pair[1]));
            }
        }
        Ok(out)
    }
}

struct MixSource {
    renderer: MixRenderer,
    buffer: Vec<i16>,
    cursor: usize,
    duration: Duration,
}

impl Iterator for MixSource {
    type Item = i16;

    fn next(&mut self) -> Option<i16> {
        if self.cursor >= self.buffer.len() {
            let frames = self.renderer.render_chunk(2048, &mut self.buffer).ok()?;
            if frames == 0 {
                return None;
            }
            self.cursor = 0;
        }
        let sample = self.buffer[self.cursor];
        self.cursor += 1;
        Some(sample)
    }
}

impl Source for MixSource {
    fn current_frame_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> u16 {
        PROJECT_CHANNELS
    }

    fn sample_rate(&self) -> u32 {
        PROJECT_RATE
    }

    fn total_duration(&self) -> Option<Duration> {
        Some(self.duration)
    }
}

pub struct MultitrackPlayback {
    sink: Sink,
    _stream: OutputStream,
    start: u64,
    end: u64,
}

impl MultitrackPlayback {
    pub fn play(plan: MixPlan) -> Result<Self> {
        let start = plan.start;
        let end = plan.end;
        let duration = Duration::from_secs_f64((end - start) as f64 / f64::from(PROJECT_RATE));
        let source = MixSource {
            renderer: MixRenderer::new(plan),
            buffer: Vec::with_capacity(2048 * usize::from(PROJECT_CHANNELS)),
            cursor: 0,
            duration,
        };
        let (stream, handle) = OutputStream::try_default().context("无法打开默认播放设备")?;
        let sink = Sink::try_new(&handle).context("无法开始多轨试听")?;
        sink.append(source);
        Ok(Self {
            sink,
            _stream: stream,
            start,
            end,
        })
    }

    pub fn position(&self) -> u64 {
        if self.finished() {
            self.end
        } else {
            (self.start + (self.sink.get_pos().as_secs_f64() * f64::from(PROJECT_RATE)) as u64)
                .min(self.end)
        }
    }

    pub fn finished(&self) -> bool {
        self.sink.empty()
    }
}

pub fn export_mix(plan: MixPlan, path: &Path, overwrite: bool) -> Result<()> {
    let total_frames = plan.total_frames();
    ensure!(total_frames > 0, "时间轴上没有可导出的音频片段");
    if path.try_exists()? {
        for src in &plan.source_paths {
            if src.try_exists()? {
                ensure!(
                    !same_file::is_same_file(src, path)?,
                    "导出文件不能覆盖已导入的原音频，请换一个文件名"
                );
            }
        }
    }
    let mut renderer = MixRenderer::new(plan);
    export_wav(
        PROJECT_RATE,
        PROJECT_CHANNELS,
        total_frames,
        path,
        overwrite,
        |wav| {
            let mut chunk = Vec::with_capacity(4096 * usize::from(PROJECT_CHANNELS));
            loop {
                let n = renderer.render_chunk(4096, &mut chunk)?;
                if n == 0 {
                    break;
                }
                let mut writer = wav.get_i16_writer(chunk.len() as u32);
                for &sample in &chunk {
                    writer.write_sample(sample);
                }
                writer.flush()?;
            }
            Ok(())
        },
    )
}
