use crate::audio::Track;
use anyhow::{Context, Result, ensure};
use rubato::{
    Resampler, SincFixedOut, SincInterpolationParameters, SincInterpolationType, WindowFunction,
};
use std::{
    fs::File,
    io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

pub const PROJECT_RATE: u32 = 48_000;
pub const PROJECT_CHANNELS: u16 = 2;
pub const FRAME_BYTES: u64 = (PROJECT_CHANNELS as u64) * 2;

pub struct AudioAsset {
    pub id: u64,
    pub name: String,
    pub path: PathBuf,
    pub frames: u64,
    pub original_rate: u32,
    pub original_channels: u16,
    pub peak_stride: u64,
    pub peaks: Vec<(i16, i16)>,
    pcm: NamedTempFile,
}

fn target_frames(source_frames: u64, source_rate: u32, target_rate: u32) -> u64 {
    let frames = (u128::from(source_frames) * u128::from(target_rate)
        + u128::from(source_rate / 2))
        / u128::from(source_rate);
    frames.max(1).try_into().unwrap_or(u64::MAX)
}

fn asset_peak_stride(frames: u64) -> u64 {
    frames.div_ceil(1_500_000).max(128)
}

struct PeakBuilder {
    stride: u64,
    peaks: Vec<(i16, i16)>,
    cur: (i16, i16),
    count: u64,
}

impl PeakBuilder {
    fn new(frames: u64) -> Self {
        let stride = asset_peak_stride(frames);
        let cap = frames.div_ceil(stride) as usize;
        Self {
            stride,
            peaks: Vec::with_capacity(cap),
            cur: (0, 0),
            count: 0,
        }
    }

    #[inline]
    fn push_frame(&mut self, l: i16, r: i16) {
        let lo = l.min(r);
        let hi = l.max(r);
        self.cur = (self.cur.0.min(lo), self.cur.1.max(hi));
        self.count += 1;
        if self.count == self.stride {
            self.peaks.push(self.cur);
            self.cur = (0, 0);
            self.count = 0;
        }
    }

    fn finish(mut self) -> (u64, Vec<(i16, i16)>) {
        if self.count > 0 {
            self.peaks.push(self.cur);
        }
        (self.stride, self.peaks)
    }
}

impl AudioAsset {
    pub fn open(id: u64, path: &Path) -> Result<Self> {
        let track = Track::open(path)?;
        Self::from_track(id, &track)
    }

    pub fn from_track(id: u64, track: &Track) -> Result<Self> {
        let name = track
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("音频 {id}"));
        let out_frames = target_frames(track.frames, track.rate, PROJECT_RATE);
        let mut pcm = NamedTempFile::new().context("无法创建多轨音频缓存")?;
        let mut writer = BufWriter::with_capacity(128 * 1024, pcm.as_file_mut());
        let mut peaks = PeakBuilder::new(out_frames);

        let mut reader = track.reader(&track.original(), 0)?;
        if track.rate == PROJECT_RATE && track.channels == PROJECT_CHANNELS {
            let mut remaining = track.frames;
            let mut buf = vec![0u8; 4096 * FRAME_BYTES as usize];
            while remaining > 0 {
                let n = remaining.min(4096) as usize;
                let bytes = &mut buf[..n * FRAME_BYTES as usize];
                reader.read_exact(bytes)?;
                writer
                    .write_all(bytes)
                    .context("写入多轨音频缓存失败，请检查临时目录可用空间")?;
                for frame in bytes.chunks_exact(4) {
                    let l = i16::from_le_bytes([frame[0], frame[1]]);
                    let r = i16::from_le_bytes([frame[2], frame[3]]);
                    peaks.push_frame(l, r);
                }
                remaining -= n as u64;
            }
        } else {
            let channels = usize::from(PROJECT_CHANNELS);
            let source_channels = usize::from(track.channels);
            let ratio = f64::from(PROJECT_RATE) / f64::from(track.rate);
            let chunk = (2048.0 * ratio).clamp(1.0, 2048.0) as usize;
            let mut resampler = if track.rate == PROJECT_RATE {
                None
            } else {
                let window = WindowFunction::Blackman2;
                let params = SincInterpolationParameters {
                    sinc_len: 128,
                    f_cutoff: rubato::calculate_cutoff(128, window),
                    oversampling_factor: 128,
                    interpolation: SincInterpolationType::Linear,
                    window,
                };
                Some(SincFixedOut::<f32>::new(
                    ratio, 1.0, params, chunk, channels,
                )?)
            };
            let mut input = vec![Vec::new(); channels];
            let mut output = vec![vec![0.0; chunk]; channels];
            let mut in_bytes = Vec::new();
            let mut out_bytes = Vec::with_capacity(chunk * FRAME_BYTES as usize);
            let mut remaining_input = track.frames;
            let mut remaining_output = out_frames;
            while remaining_output > 0 {
                let needed = resampler
                    .as_ref()
                    .map_or(chunk, Resampler::input_frames_next);
                let count = remaining_input.min(needed as u64) as usize;
                in_bytes.resize(count * source_channels * 2, 0);
                reader.read_exact(&mut in_bytes)?;
                remaining_input -= count as u64;

                for (channel, plane) in input.iter_mut().enumerate() {
                    plane.resize(needed, 0.0);
                    let first = channel % source_channels;
                    let contributors = (source_channels - first).div_ceil(channels);
                    for (sample, frame) in plane
                        .iter_mut()
                        .zip(in_bytes.chunks_exact(2 * source_channels))
                    {
                        let sum: i32 = frame
                            .chunks_exact(2)
                            .skip(first)
                            .step_by(channels)
                            .map(|b| i32::from(i16::from_le_bytes([b[0], b[1]])))
                            .sum();
                        *sample = sum as f32 / contributors as f32;
                    }
                    plane[count..].fill(0.0);
                }

                let planes = if let Some(resampler) = &mut resampler {
                    resampler.process_into_buffer(&input, &mut output, None)?;
                    &output
                } else {
                    &input
                };

                let n = remaining_output.min(chunk as u64) as usize;
                out_bytes.clear();
                for i in 0..n {
                    let l = planes[0][i].round().clamp(f32::from(i16::MIN), f32::from(i16::MAX))
                        as i16;
                    let r = planes[1][i].round().clamp(f32::from(i16::MIN), f32::from(i16::MAX))
                        as i16;
                    out_bytes.extend_from_slice(&l.to_le_bytes());
                    out_bytes.extend_from_slice(&r.to_le_bytes());
                    peaks.push_frame(l, r);
                }
                writer
                    .write_all(&out_bytes)
                    .context("写入多轨音频缓存失败，请检查临时目录可用空间")?;
                remaining_output -= n as u64;
            }
        }
        writer.flush()?;
        drop(writer);

        let (peak_stride, peaks) = peaks.finish();
        Ok(Self {
            id,
            name,
            path: track.path.clone(),
            frames: out_frames,
            original_rate: track.rate,
            original_channels: track.channels,
            peak_stride,
            peaks,
            pcm,
        })
    }

    pub fn open_pcm_reader(&self, start_frame: u64) -> Result<BufReader<File>> {
        ensure!(start_frame <= self.frames, "读取位置超出素材范围");
        let mut file = self.pcm.reopen().context("无法打开素材缓存")?;
        file.seek(SeekFrom::Start(start_frame * FRAME_BYTES))?;
        Ok(BufReader::with_capacity(64 * 1024, file))
    }

    pub fn peak_for_range(&self, start_frame: u64, end_frame: u64) -> (i16, i16) {
        if self.peaks.is_empty() || start_frame >= end_frame || start_frame >= self.frames {
            return (0, 0);
        }
        let end = end_frame.min(self.frames);
        let a = (start_frame / self.peak_stride) as usize;
        let b = end.div_ceil(self.peak_stride) as usize;
        let b = b.min(self.peaks.len());
        let a = a.min(b);
        if a == b {
            return self.peaks.get(a.min(self.peaks.len() - 1)).copied().unwrap_or((0, 0));
        }
        self.peaks[a..b]
            .iter()
            .fold((0i16, 0i16), |(lo, hi), &(x, y)| (lo.min(x), hi.max(y)))
    }

    #[cfg(test)]
    pub fn from_stereo_pcm(id: u64, name: &str, samples: &[(i16, i16)]) -> Result<Self> {
        ensure!(!samples.is_empty(), "素材为空");
        let frames = samples.len() as u64;
        let mut pcm = NamedTempFile::new()?;
        let mut writer = BufWriter::new(pcm.as_file_mut());
        let mut peaks = PeakBuilder::new(frames);
        for &(l, r) in samples {
            writer.write_all(&l.to_le_bytes())?;
            writer.write_all(&r.to_le_bytes())?;
            peaks.push_frame(l, r);
        }
        writer.flush()?;
        drop(writer);
        let (peak_stride, peaks) = peaks.finish();
        Ok(Self {
            id,
            name: name.to_owned(),
            path: PathBuf::from(format!("{name}.wav")),
            frames,
            original_rate: PROJECT_RATE,
            original_channels: PROJECT_CHANNELS,
            peak_stride,
            peaks,
            pcm,
        })
    }
}
