use super::intro;
use crate::{
    audio::{
        SegmentReader, Track, export_wav, peak_stride, segment_reader, waveform_range_from_reader,
        write_pcm,
    },
    edit::{Plan, Span},
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use cpal::{
    FromSample, Sample, SampleFormat, SizedSample,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use std::{
    fs::File,
    io::{BufReader, Seek, SeekFrom, Write},
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{
            AtomicU32, AtomicU64,
            Ordering::{Acquire, Relaxed, Release},
        },
        mpsc::{self, Receiver, SyncSender},
    },
    thread::{self, JoinHandle},
};
use tempfile::NamedTempFile;

pub(super) const RAW_PEAK_STRIDE: u64 = 64;

#[derive(Default)]
struct PeakIndex {
    complete: Vec<(i16, i16)>,
    tail: (i16, i16),
    tail_frames: u64,
    frames: u64,
}

impl PeakIndex {
    fn push_pcm(&mut self, block: &[u8], channels: u16) {
        let stride = usize::from(channels) * 2;
        for frame in block.chunks_exact(stride) {
            for sample in frame.chunks_exact(2) {
                let s = i16::from_le_bytes([sample[0], sample[1]]);
                self.tail = (self.tail.0.min(s), self.tail.1.max(s));
            }
            self.tail_frames += 1;
            self.frames += 1;
            if self.tail_frames == RAW_PEAK_STRIDE {
                self.complete.push(self.tail);
                self.tail = (0, 0);
                self.tail_frames = 0;
            }
        }
    }

    fn raw_range_peak(&self, raw_start: u64, raw_end: u64) -> (i16, i16) {
        let raw_end = raw_end.min(self.frames);
        if raw_start >= raw_end {
            return (0, 0);
        }
        let first = (raw_start / RAW_PEAK_STRIDE) as usize;
        let end = raw_end.div_ceil(RAW_PEAK_STRIDE) as usize;
        let mut peak = (0i16, 0i16);
        let full_end = end.min(self.complete.len());
        if first < full_end {
            for &(lo, hi) in &self.complete[first..full_end] {
                peak = (peak.0.min(lo), peak.1.max(hi));
            }
        }
        if end > self.complete.len() && self.tail_frames > 0 {
            peak = (peak.0.min(self.tail.0), peak.1.max(self.tail.1));
        }
        peak
    }

    fn waveform_for_plan(&self, plan: &Plan, range: Span, bucket_frames: u64) -> Vec<(i16, i16)> {
        if range.is_empty() {
            return Vec::new();
        }
        let mut seg_idx = 0;
        let mut seg_off = 0u64;
        let mut skip = range.start;
        while seg_idx < plan.keep.len() && skip > 0 {
            let len = plan.keep[seg_idx].end - plan.keep[seg_idx].start;
            if skip >= len {
                skip -= len;
                seg_idx += 1;
            } else {
                seg_off = skip;
                skip = 0;
            }
        }
        let mut out = Vec::with_capacity((range.end - range.start).div_ceil(bucket_frames) as usize);
        let mut pos = range.start;
        while pos < range.end {
            let mut need = (range.end - pos).min(bucket_frames);
            pos += need;
            let mut peak = (0i16, 0i16);
            while need > 0 && seg_idx < plan.keep.len() {
                let seg = &plan.keep[seg_idx];
                let seg_len = seg.end - seg.start;
                let avail = seg_len - seg_off;
                let take = need.min(avail);
                let raw_a = seg.start + seg_off;
                let p = self.raw_range_peak(raw_a, raw_a + take);
                peak = (peak.0.min(p.0), peak.1.max(p.1));
                need -= take;
                seg_off += take;
                if seg_off == seg_len {
                    seg_idx += 1;
                    seg_off = 0;
                }
            }
            out.push(peak);
        }
        out
    }
}

fn push_merged(out: &mut Vec<Span>, span: Span) {
    if span.is_empty() {
        return;
    }
    if let Some(last) = out.last_mut()
        && last.end == span.start
    {
        last.end = span.end;
    } else {
        out.push(span);
    }
}

fn insert_span(segments: &[Span], at: u64, inserted: Span) -> Vec<Span> {
    if inserted.is_empty() {
        return segments.to_vec();
    }
    let mut out = Vec::with_capacity(segments.len() + 2);
    let mut logical = 0u64;
    let mut did_insert = false;
    for seg in segments {
        let len = seg.end - seg.start;
        let seg_start = logical;
        let seg_end = logical + len;
        logical = seg_end;
        if !did_insert && at <= seg_end {
            let left = at - seg_start;
            push_merged(&mut out, seg.start..seg.start + left);
            push_merged(&mut out, inserted.clone());
            push_merged(&mut out, seg.start + left..seg.end);
            did_insert = true;
        } else {
            push_merged(&mut out, seg.clone());
        }
    }
    if !did_insert {
        push_merged(&mut out, inserted);
    }
    out
}

struct PcmStore {
    pcm: NamedTempFile,
    rate: u32,
    channels: u16,
    raw_frames: Arc<AtomicU64>,
    peaks: Arc<Mutex<PeakIndex>>,
}

impl PcmStore {
    fn new(rate: u32, channels: u16) -> Result<Self> {
        Ok(Self {
            pcm: NamedTempFile::new().context("无法创建录音临时文件")?,
            rate,
            channels,
            raw_frames: Default::default(),
            peaks: Default::default(),
        })
    }

    fn raw_frames(&self) -> u64 {
        self.raw_frames.load(Acquire)
    }

    // Only the writer touches the tail. Readers and exports read only committed frames,
    // including when an interrupted disk write left a partial block behind.
    fn writer(&self) -> Result<(File, u64)> {
        let frames = self.raw_frames();
        let mut file = self.pcm.reopen()?;
        file.seek(SeekFrom::Start(frames * u64::from(self.channels) * 2))?;
        Ok((file, frames))
    }

    fn reader(&self, plan: &Plan, start: u64) -> Result<BufReader<SegmentReader>> {
        segment_reader(self.pcm.reopen()?, self.channels, 0, plan, start)
    }

    fn waveform_range(&self, plan: &Plan, range: Span) -> Result<Vec<(i16, i16)>> {
        ensure!(
            range.start <= range.end && range.end <= plan.frames,
            "波形范围无效"
        );
        if range.is_empty() {
            return Ok(Vec::new());
        }
        let stride = peak_stride(range.end - range.start);
        if stride < RAW_PEAK_STRIDE {
            let reader = self.reader(plan, range.start)?;
            waveform_range_from_reader(reader, self.channels, range.end - range.start, stride)
        } else {
            let peaks = self.peaks.lock().unwrap_or_else(|e| e.into_inner());
            Ok(peaks.waveform_for_plan(plan, range, stride))
        }
    }

    fn export(
        &self,
        plan: &Plan,
        path: &Path,
        overwrite: bool,
        intro: Option<&Track>,
    ) -> Result<()> {
        ensure!(plan.frames > 0, "尚未录到声音");
        if let Some(track) = intro {
            track.check_output_path(path)?;
        }
        let total = plan
            .frames
            .saturating_add(intro.map_or(0, |t| intro::frames_at_rate(t, self.rate)));
        export_wav(self.rate, self.channels, total, path, overwrite, |wav| {
            if let Some(track) = intro {
                intro::write(track, wav).context("写入开场音频失败")?;
            }
            write_pcm(wav, self.reader(plan, 0)?, plan.frames)
        })
    }
}

pub(super) struct ExportSnapshot {
    store: Arc<PcmStore>,
    plan: Plan,
}

impl ExportSnapshot {
    pub fn export(&self, path: &Path, overwrite: bool, intro: Option<&Track>) -> Result<()> {
        self.store.export(&self.plan, path, overwrite, intro)
    }
}

pub(super) struct Draft {
    store: Arc<PcmStore>,
    pub rate: u32,
    pub channels: u16,
    segments: Vec<Span>,
    undo: Vec<Vec<Span>>,
}

impl Draft {
    pub(super) fn new(rate: u32, channels: u16) -> Result<Self> {
        Ok(Self {
            store: Arc::new(PcmStore::new(rate, channels)?),
            rate,
            channels,
            segments: Vec::new(),
            undo: Vec::new(),
        })
    }

    pub fn frames(&self) -> u64 {
        self.segments.iter().map(|s| s.end - s.start).sum()
    }

    pub fn live_frames(&self, capture: Option<&Capture>) -> u64 {
        let extra = capture.map_or(0, |c| {
            self.store.raw_frames().saturating_sub(c.raw_start)
        });
        self.frames().saturating_add(extra)
    }

    pub fn plan(&self) -> Plan {
        Plan {
            keep: self.segments.clone(),
            frames: self.frames(),
        }
    }

    pub fn live_plan(&self, capture: Option<&Capture>) -> Plan {
        let Some(cap) = capture else {
            return self.plan();
        };
        let raw_end = self.store.raw_frames().max(cap.raw_start);
        let keep = insert_span(&self.segments, cap.insert_at, cap.raw_start..raw_end);
        let frames = keep.iter().map(|s| s.end - s.start).sum();
        Plan { keep, frames }
    }

    pub fn commit_recording(&mut self, insert_at: u64, raw_start: u64, raw_end: u64) -> u64 {
        let added = raw_end.saturating_sub(raw_start);
        if added > 0 {
            let at = insert_at.min(self.frames());
            self.segments = insert_span(&self.segments, at, raw_start..raw_end);
            self.undo.clear();
        }
        added
    }

    pub fn delete_range(&mut self, range: Span) -> Result<()> {
        let total = self.frames();
        ensure!(
            range.start < range.end && range.end <= total,
            "选中的删除范围无效"
        );
        self.undo.push(self.segments.clone());
        let mut next = Vec::with_capacity(self.segments.len() + 1);
        let mut logical = 0u64;
        for seg in &self.segments {
            let len = seg.end - seg.start;
            let seg_start = logical;
            let seg_end = logical + len;
            logical = seg_end;
            if seg_start < range.start {
                let keep_len = (range.start - seg_start).min(len);
                push_merged(&mut next, seg.start..seg.start + keep_len);
            }
            if seg_end > range.end {
                let skip = range.end.saturating_sub(seg_start);
                push_merged(&mut next, seg.start + skip..seg.end);
            }
        }
        self.segments = next;
        Ok(())
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn undo(&mut self) -> bool {
        if let Some(prev) = self.undo.pop() {
            self.segments = prev;
            true
        } else {
            false
        }
    }

    pub fn reader(&self, plan: &Plan, start: u64) -> Result<BufReader<SegmentReader>> {
        self.store.reader(plan, start)
    }

    pub fn waveform_range(&self, plan: &Plan, range: Span) -> Result<Vec<(i16, i16)>> {
        self.store.waveform_range(plan, range)
    }

    pub fn snapshot(&self) -> ExportSnapshot {
        ExportSnapshot {
            store: Arc::clone(&self.store),
            plan: self.plan(),
        }
    }

    pub fn export(&self, path: &Path, overwrite: bool, intro: Option<&Track>) -> Result<()> {
        self.snapshot().export(path, overwrite, intro)
    }
}

struct Sink {
    blocks: SyncSender<Vec<u8>>,
    errors: SyncSender<String>,
    peak: Arc<AtomicU32>,
    failed: bool,
}

impl Sink {
    fn receive<T: Sample>(&mut self, data: &[T])
    where
        i16: FromSample<T>,
    {
        if self.failed || data.is_empty() {
            return;
        }
        let mut bytes = Vec::with_capacity(data.len() * 2);
        let mut peak = 0;
        for &s in data {
            let value = i16::from_sample(s);
            peak = peak.max(value.unsigned_abs());
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        self.peak.store(u32::from(peak), Relaxed);
        if self.blocks.try_send(bytes).is_err() {
            self.failed = true;
            let _ = self
                .errors
                .try_send("录音写入中断，请检查临时目录的空间和磁盘速度".into());
        }
    }
}

fn input_stream<T: SizedSample>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    mut sink: Sink,
) -> Result<cpal::Stream>
where
    i16: FromSample<T>,
{
    let errors = sink.errors.clone();
    Ok(device.build_input_stream(
        config,
        move |data: &[T], _| sink.receive(data),
        move |e| {
            let _ = errors.try_send(format!("麦克风中断：{e}"));
        },
        None,
    )?)
}

fn write_blocks(
    mut file: File,
    mut raw_frames: u64,
    base_logical_frames: u64,
    channels: u16,
    progress: &AtomicU64,
    peaks: &Mutex<PeakIndex>,
    blocks: Receiver<Vec<u8>>,
) -> Result<()> {
    let stride = usize::from(channels) * 2;
    let raw_start = raw_frames;
    for block in blocks {
        ensure!(block.len() % stride == 0, "麦克风返回了不完整的音频帧");
        let added = (block.len() / stride) as u64;
        let end = raw_frames + added;
        let logical_total = base_logical_frames + (end - raw_start);
        ensure!(
            logical_total * stride as u64 + 68 <= u64::from(u32::MAX),
            "已达到 WAV 的大小上限，请导出本次录音"
        );
        file.write_all(&block).context("写入录音临时文件失败")?;
        {
            let mut index = peaks.lock().unwrap_or_else(|e| e.into_inner());
            index.push_pcm(&block, channels);
        }
        raw_frames = end;
        progress.store(raw_frames, Release);
    }
    Ok(())
}

pub(super) struct Capture {
    stream: cpal::Stream,
    writer: JoinHandle<Result<()>>,
    errors: Receiver<String>,
    peak: Arc<AtomicU32>,
    pub device_name: String,
    pub insert_at: u64,
    pub raw_start: u64,
}

impl Capture {
    pub fn start(existing: Option<&Draft>, insert_at: u64) -> Result<(Self, Option<Draft>)> {
        let device = cpal::default_host()
            .default_input_device()
            .context("找不到默认麦克风，请连接设备并在系统声音设置中选择输入设备")?;
        let supported = device
            .default_input_config()
            .context("无法读取麦克风设置，请检查设备及麦克风权限")?;
        let config = supported.config();
        let (store, created, base_logical_frames, insert_at) = match existing {
            Some(d) if d.frames() > 0 => {
                ensure!(
                    d.rate == config.sample_rate.0 && d.channels == config.channels,
                    "麦克风格式已改变，请先导出当前录音"
                );
                let frames = d.frames();
                (
                    Arc::clone(&d.store),
                    None,
                    frames,
                    insert_at.min(frames),
                )
            }
            _ => {
                let draft = Draft::new(config.sample_rate.0, config.channels)?;
                let store = Arc::clone(&draft.store);
                (store, Some(draft), 0, 0)
            }
        };
        let (file, raw_start) = store.writer()?;
        let (blocks, rx) = mpsc::sync_channel(64);
        let (errors, error_rx) = mpsc::sync_channel(1);
        let peak = Arc::new(AtomicU32::new(0));
        let sink = Sink {
            blocks,
            errors,
            peak: peak.clone(),
            failed: false,
        };
        macro_rules! stream {
            ($($variant:ident => $ty:ty),+) => {
                match supported.sample_format() {
                    $(SampleFormat::$variant => input_stream::<$ty>(&device, &config, sink),)+
                    other => bail!("暂不支持麦克风的采样格式 {other}"),
                }
            }
        }
        let stream = stream!(I8=>i8, I16=>i16, I32=>i32, I64=>i64, U8=>u8, U16=>u16, U32=>u32, U64=>u64, F32=>f32, F64=>f64)
            .context("无法打开麦克风，请检查系统的麦克风访问权限")?;
        let progress = Arc::clone(&store.raw_frames);
        let peaks = Arc::clone(&store.peaks);
        let writer = thread::Builder::new()
            .name("recording-writer".into())
            .spawn(move || {
                write_blocks(
                    file,
                    raw_start,
                    base_logical_frames,
                    config.channels,
                    &progress,
                    &peaks,
                    rx,
                )
            })?;
        if let Err(e) = stream.play() {
            drop(stream);
            let _ = writer.join();
            return Err(e).context("麦克风无法开始录制");
        }
        let device_name = device.name().unwrap_or_else(|_| "默认麦克风".into());
        Ok((
            Self {
                stream,
                writer,
                errors: error_rx,
                peak,
                device_name,
                insert_at,
                raw_start,
            },
            created,
        ))
    }

    pub fn level(&self) -> f32 {
        self.peak.load(Relaxed) as f32 / 32768.
    }

    pub fn recorded_frames(&self, draft: &Draft) -> u64 {
        draft.store.raw_frames().saturating_sub(self.raw_start)
    }

    pub fn interrupted(&self) -> bool {
        self.writer.is_finished()
    }

    pub fn error(&self) -> Option<String> {
        self.errors.try_recv().ok()
    }

    pub fn stop(self, draft: &mut Draft) -> Result<u64> {
        drop(self.stream);
        let write_result = self
            .writer
            .join()
            .map_err(|_| anyhow!("录音写入线程意外退出"))?;
        let raw_end = draft.store.raw_frames();
        let recorded = draft.commit_recording(self.insert_at, self.raw_start, raw_end);
        write_result?;
        if let Ok(e) = self.errors.try_recv() {
            bail!(e);
        }
        Ok(recorded)
    }
}

#[cfg(test)]
pub(super) fn push_test_take(draft: &mut Draft, insert_at: u64, samples: &[f32]) -> u64 {
    let (blocks, rx) = mpsc::sync_channel(4);
    let (errors, _) = mpsc::sync_channel(1);
    let mut sink = Sink {
        blocks,
        errors,
        peak: Default::default(),
        failed: false,
    };
    sink.receive(samples);
    drop(sink);
    let (file, raw_start) = draft.store.writer().unwrap();
    write_blocks(
        file,
        raw_start,
        draft.frames(),
        draft.channels,
        &draft.store.raw_frames,
        &draft.store.peaks,
        rx,
    )
    .unwrap();
    let raw_end = draft.store.raw_frames();
    draft.commit_recording(insert_at, raw_start, raw_end)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::studio::recording::{
        Recording,
        tests::{wait_for_work, write_fixture},
    };
    use eframe::egui::Context;

    #[test]
    fn two_takes_retry_export_and_verify_every_sample() {
        check_two_takes(false);
    }

    #[test]
    fn selected_intro_precedes_both_takes_once_even_after_retry() {
        check_two_takes(true);
    }

    fn check_two_takes(with_intro: bool) {
        let mut draft = Draft::new(48000, 2).unwrap();
        for take in [[-1.0f32, 0.5, 0.0, -0.5], [0.25, 0.75, -0.75, 0.0]] {
            let end = draft.frames();
            push_test_take(&mut draft, end, &take);
        }
        let ctx = Context::default();
        let mut page = Recording {
            draft: Some(draft),
            ..Default::default()
        };
        let dir = tempfile::tempdir().unwrap();
        let prefix = [900, -900, 1100, -1100];
        if with_intro {
            let source = dir.path().join("开场.wav");
            write_fixture(&source, 48000, 2, prefix);
            page.load_intro(&ctx, source.clone());
            wait_for_work(&mut page);
            assert!(page.intro.is_some(), "{}", page.status);
            page.load_intro(&ctx, dir.path().join("缺失.wav"));
            wait_for_work(&mut page);
            assert!(page.error && page.intro.is_some());
            page.finish(&ctx, |_| Some((source.clone(), true)));
            wait_for_work(&mut page);
            assert!(page.error && page.has_audio());
            std::fs::remove_file(source).unwrap(); // The selected intro was cached at import.
        }
        assert_eq!(page.draft.as_ref().unwrap().frames(), 4);
        page.finish(&ctx, |_| None);
        assert!(!page.working() && page.has_audio());
        let path = dir.path().join("验收.wav");
        std::fs::write(&path, b"already exists").unwrap();
        for overwrite in [false, true] {
            page.finish(&ctx, |_| Some((path.clone(), overwrite)));
            wait_for_work(&mut page);
            assert_eq!(page.has_audio(), !overwrite);
            assert_eq!(page.intro.is_some(), with_intro && !overwrite);
            if !overwrite {
                assert_eq!(std::fs::read(&path).unwrap(), b"already exists");
            }
        }
        let mut wav = hound::WavReader::open(path).unwrap();
        assert_eq!(
            (
                wav.spec().sample_rate,
                wav.spec().channels,
                wav.spec().bits_per_sample,
                wav.duration()
            ),
            (48000, 2, 16, if with_intro { 6 } else { 4 })
        );
        let mut expected = if with_intro {
            prefix.to_vec()
        } else {
            Vec::new()
        };
        expected.extend([-32768, 16384, 0, -16384, 8192, 24576, -24576, 0]);
        assert_eq!(
            wav.samples::<i16>()
                .collect::<hound::Result<Vec<_>>>()
                .unwrap(),
            expected
        );
    }
}
