use super::asset::{AudioAsset, PROJECT_RATE};
use anyhow::{Result, anyhow, ensure};
use std::{collections::HashMap, sync::Arc};

pub const MAX_GAIN: f32 = 2.0;
pub const MIN_TRIM_FRAMES: u64 = PROJECT_RATE as u64 / 50; // 20 ms
const MAX_HISTORY: usize = 100;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FadeCurve {
    Smooth,
    Linear,
}

impl FadeCurve {
    #[inline]
    pub fn shape(self, t: f32) -> f32 {
        let t = t.clamp(0.0, 1.0);
        match self {
            FadeCurve::Linear => t,
            FadeCurve::Smooth => 0.5 - 0.5 * (std::f32::consts::PI * t).cos(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct VolumePoint {
    /// Offset from the start of the clip in project frames (`0..=clip.length`).
    pub offset: u64,
    /// Linear gain multiplier (`0.0..=MAX_GAIN`).
    pub gain: f32,
}

#[derive(Clone, Debug)]
pub struct Clip {
    pub id: u64,
    pub asset_id: u64,
    pub name: String,
    pub timeline_start: u64,
    pub source_start: u64,
    pub length: u64,
    pub volume: f32,
    pub fade_in_frames: u64,
    pub fade_in_start_gain: f32,
    pub fade_out_frames: u64,
    pub fade_out_end_gain: f32,
    pub fade_curve: FadeCurve,
    pub envelope: Vec<VolumePoint>,
}

impl Clip {
    pub fn new(id: u64, asset: &AudioAsset, timeline_start: u64) -> Self {
        Self {
            id,
            asset_id: asset.id,
            name: asset.name.clone(),
            timeline_start,
            source_start: 0,
            length: asset.frames,
            volume: 1.0,
            fade_in_frames: 0,
            fade_in_start_gain: 0.0,
            fade_out_frames: 0,
            fade_out_end_gain: 0.0,
            fade_curve: FadeCurve::Smooth,
            envelope: Vec::new(),
        }
    }

    #[inline]
    pub fn timeline_end(&self) -> u64 {
        self.timeline_start.saturating_add(self.length)
    }

    /// Returns `(fade_in, fade_out)` clamped and proportionally scaled so `fi + fo <= length`.
    #[inline]
    pub fn effective_fade_frames(&self) -> (u64, u64) {
        let fi = self.fade_in_frames.min(self.length);
        let fo = self.fade_out_frames.min(self.length);
        let sum = fi.saturating_add(fo);
        if sum <= self.length || sum == 0 {
            (fi, fo)
        } else {
            let scaled_fi = ((u128::from(fi) * u128::from(self.length)) / u128::from(sum)) as u64;
            (scaled_fi, self.length - scaled_fi)
        }
    }

    /// Base gain from clip volume or envelope keyframes (before fade-in / fade-out).
    #[inline]
    pub fn base_gain(&self, rel_frame: u64) -> f32 {
        if self.envelope.is_empty() {
            return self.volume.clamp(0.0, MAX_GAIN);
        }
        let rel = rel_frame.min(self.length);
        if rel <= self.envelope[0].offset {
            return self.envelope[0].gain.clamp(0.0, MAX_GAIN);
        }
        let last = self.envelope.last().unwrap();
        if rel >= last.offset {
            return last.gain.clamp(0.0, MAX_GAIN);
        }
        let idx = self.envelope.partition_point(|p| p.offset <= rel);
        let a = &self.envelope[idx - 1];
        let b = &self.envelope[idx];
        let span = b.offset.saturating_sub(a.offset);
        if span == 0 {
            return b.gain.clamp(0.0, MAX_GAIN);
        }
        let t = (rel - a.offset) as f32 / span as f32;
        let u = self.fade_curve.shape(t);
        (a.gain + (b.gain - a.gain) * u).clamp(0.0, MAX_GAIN)
    }

    /// Effective gain at `rel_frame` (`0..self.length`), combining envelope/volume + fades.
    #[inline]
    pub fn gain_at(&self, rel_frame: u64) -> f32 {
        if self.length == 0 {
            return 0.0;
        }
        let rel = rel_frame.min(self.length - 1);
        let (fi, fo) = self.effective_fade_frames();
        if fi > 0 && rel < fi {
            let end_g = self.base_gain(fi);
            let t = rel as f32 / fi as f32;
            let u = self.fade_curve.shape(t);
            let start_g = self.fade_in_start_gain.clamp(0.0, MAX_GAIN);
            return (start_g + (end_g - start_g) * u).clamp(0.0, MAX_GAIN);
        }
        let fo_start = self.length - fo;
        if fo > 0 && rel >= fo_start {
            let start_g = self.base_gain(fo_start);
            let t = if fo > 1 {
                (rel - fo_start) as f32 / (fo - 1) as f32
            } else {
                1.0
            };
            let u = self.fade_curve.shape(t);
            let end_g = self.fade_out_end_gain.clamp(0.0, MAX_GAIN);
            return (start_g + (end_g - start_g) * u).clamp(0.0, MAX_GAIN);
        }
        self.base_gain(rel)
    }

    pub fn normalize_envelope(&mut self) {
        for p in &mut self.envelope {
            p.offset = p.offset.min(self.length);
            p.gain = p.gain.clamp(0.0, MAX_GAIN);
        }
        self.envelope.sort_by_key(|p| p.offset);
        // Merge duplicate offsets by keeping the latest value at each offset.
        let mut dedup: Vec<VolumePoint> = Vec::with_capacity(self.envelope.len());
        for p in self.envelope.drain(..) {
            if let Some(last) = dedup.last_mut()
                && last.offset == p.offset
            {
                last.gain = p.gain;
            } else {
                dedup.push(p);
            }
        }
        self.envelope = dedup;
    }

    pub fn upsert_envelope_point(&mut self, offset: u64, gain: f32) -> usize {
        let offset = offset.min(self.length);
        let gain = gain.clamp(0.0, MAX_GAIN);
        if self.envelope.is_empty() {
            // Seed with current clip volume at 0 so adding one point doesn't flatten the whole clip
            // unexpectedly if the point is placed in the middle.
            if offset > 0 {
                self.envelope.push(VolumePoint {
                    offset: 0,
                    gain: self.volume.clamp(0.0, MAX_GAIN),
                });
            }
        }
        if let Some(idx) = self.envelope.iter().position(|p| p.offset == offset) {
            self.envelope[idx].gain = gain;
            return idx;
        }
        self.envelope.push(VolumePoint { offset, gain });
        self.normalize_envelope();
        self.envelope
            .iter()
            .position(|p| p.offset == offset)
            .unwrap_or(0)
    }

    /// Inserts a smooth volume ramp `[start_rel .. start_rel + duration]` transitioning
    /// from `from_gain` (or the current gain at `start_rel`) to `to_gain`.
    pub fn add_volume_ramp(
        &mut self,
        start_rel: u64,
        duration: u64,
        from_gain: Option<f32>,
        to_gain: f32,
    ) {
        if self.length == 0 {
            return;
        }
        let start = start_rel.min(self.length);
        let end = start.saturating_add(duration).min(self.length);
        let start_g = from_gain
            .unwrap_or_else(|| self.base_gain(start))
            .clamp(0.0, MAX_GAIN);
        let end_g = to_gain.clamp(0.0, MAX_GAIN);

        if self.envelope.is_empty() && start > 0 {
            self.envelope.push(VolumePoint {
                offset: 0,
                gain: self.volume.clamp(0.0, MAX_GAIN),
            });
        }
        // Clear any intermediate points strictly inside the new ramp span.
        self.envelope
            .retain(|p| p.offset < start || p.offset > end);
        self.envelope.push(VolumePoint {
            offset: start,
            gain: start_g,
        });
        if end > start {
            self.envelope.push(VolumePoint {
                offset: end,
                gain: end_g,
            });
        }
        self.normalize_envelope();
    }
}

#[derive(Clone, Debug)]
pub struct TrackLane {
    pub id: u64,
    pub name: String,
    pub color_idx: usize,
    pub volume: f32,
    pub mute: bool,
    pub solo: bool,
    pub clips: Vec<Clip>,
}

impl TrackLane {
    pub fn new(id: u64, name: impl Into<String>, color_idx: usize) -> Self {
        Self {
            id,
            name: name.into(),
            color_idx,
            volume: 1.0,
            mute: false,
            solo: false,
            clips: Vec::new(),
        }
    }

    pub fn sort_clips(&mut self) {
        self.clips.sort_by_key(|c| (c.timeline_start, c.id));
    }

    pub fn end_frame(&self) -> u64 {
        self.clips
            .iter()
            .map(Clip::timeline_end)
            .max()
            .unwrap_or(0)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ClipRef {
    pub track_id: u64,
    pub clip_id: u64,
}

#[derive(Clone, Debug)]
struct Snapshot {
    tracks: Vec<TrackLane>,
    selected_clip: Option<ClipRef>,
    active_track: u64,
}

pub struct Project {
    pub tracks: Vec<TrackLane>,
    pub assets: HashMap<u64, Arc<AudioAsset>>,
    pub selected_clip: Option<ClipRef>,
    pub active_track: u64,
    next_id: u64,
    undo_stack: Vec<Snapshot>,
    redo_stack: Vec<Snapshot>,
}

impl Default for Project {
    fn default() -> Self {
        Self::new()
    }
}

impl Project {
    pub fn new() -> Self {
        let t1 = TrackLane::new(1, "人声轨 1", 0);
        let t2 = TrackLane::new(2, "配乐轨 1", 1);
        Self {
            tracks: vec![t1, t2],
            assets: HashMap::new(),
            selected_clip: None,
            active_track: 1,
            next_id: 3,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
        }
    }

    pub fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            tracks: self.tracks.clone(),
            selected_clip: self.selected_clip,
            active_track: self.active_track,
        }
    }

    pub fn push_undo(&mut self) {
        self.undo_stack.push(self.snapshot());
        if self.undo_stack.len() > MAX_HISTORY {
            self.undo_stack.remove(0);
        }
        self.redo_stack.clear();
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    pub fn undo(&mut self) -> bool {
        let Some(prev) = self.undo_stack.pop() else {
            return false;
        };
        self.redo_stack.push(self.snapshot());
        self.tracks = prev.tracks;
        self.selected_clip = prev.selected_clip;
        self.active_track = prev.active_track;
        self.ensure_valid_selection();
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo_stack.pop() else {
            return false;
        };
        self.undo_stack.push(self.snapshot());
        self.tracks = next.tracks;
        self.selected_clip = next.selected_clip;
        self.active_track = next.active_track;
        self.ensure_valid_selection();
        true
    }

    fn ensure_valid_selection(&mut self) {
        if !self.tracks.iter().any(|t| t.id == self.active_track) {
            self.active_track = self.tracks.first().map_or(0, |t| t.id);
        }
        if let Some(sel) = self.selected_clip
            && self.clip(sel).is_none()
        {
            self.selected_clip = None;
        }
    }

    pub fn total_frames(&self) -> u64 {
        self.tracks
            .iter()
            .map(TrackLane::end_frame)
            .max()
            .unwrap_or(0)
    }

    pub fn has_clips(&self) -> bool {
        self.tracks.iter().any(|t| !t.clips.is_empty())
    }

    pub fn track(&self, track_id: u64) -> Option<&TrackLane> {
        self.tracks.iter().find(|t| t.id == track_id)
    }

    pub fn track_mut(&mut self, track_id: u64) -> Option<&mut TrackLane> {
        self.tracks.iter_mut().find(|t| t.id == track_id)
    }

    pub fn clip(&self, cref: ClipRef) -> Option<&Clip> {
        self.track(cref.track_id)?
            .clips
            .iter()
            .find(|c| c.id == cref.clip_id)
    }

    pub fn clip_mut(&mut self, cref: ClipRef) -> Option<&mut Clip> {
        self.track_mut(cref.track_id)?
            .clips
            .iter_mut()
            .find(|c| c.id == cref.clip_id)
    }

    pub fn add_track(&mut self, name: Option<String>) -> u64 {
        self.push_undo();
        let id = self.alloc_id();
        let idx = self.tracks.len();
        let name = name.unwrap_or_else(|| format!("音轨 {}", idx + 1));
        self.tracks.push(TrackLane::new(id, name, idx % 6));
        self.active_track = id;
        id
    }

    pub fn remove_track(&mut self, track_id: u64) -> Result<()> {
        ensure!(self.tracks.len() > 1, "至少需要保留一条音轨");
        let pos = self
            .tracks
            .iter()
            .position(|t| t.id == track_id)
            .ok_or_else(|| anyhow!("找不到目标音轨"))?;
        self.push_undo();
        self.tracks.remove(pos);
        self.ensure_valid_selection();
        Ok(())
    }

    pub fn register_and_place_asset(
        &mut self,
        asset: Arc<AudioAsset>,
        target_track: Option<u64>,
        timeline_start: Option<u64>,
    ) -> ClipRef {
        self.push_undo();
        let asset_id = asset.id;
        self.assets.insert(asset_id, asset.clone());
        let track_id = target_track
            .filter(|id| self.tracks.iter().any(|t| t.id == *id))
            .unwrap_or_else(|| {
                if self.tracks.is_empty() {
                    let id = self.alloc_id();
                    self.tracks.push(TrackLane::new(id, "人声轨 1", 0));
                    id
                } else {
                    self.active_track
                }
            });
        let start = timeline_start.unwrap_or_else(|| {
            self.track(track_id).map_or(0, TrackLane::end_frame)
        });
        let clip_id = self.alloc_id();
        let clip = Clip::new(clip_id, &asset, start);
        if let Some(track) = self.track_mut(track_id) {
            track.clips.push(clip);
            track.sort_clips();
        }
        let cref = ClipRef { track_id, clip_id };
        self.active_track = track_id;
        self.selected_clip = Some(cref);
        cref
    }

    /// Splits a specific clip at `split_frame` (timeline coordinates).
    /// Returns `(left_clip, right_clip)`.
    pub fn split_clip(&mut self, cref: ClipRef, split_frame: u64) -> Result<(ClipRef, ClipRef)> {
        let clip = self
            .clip(cref)
            .ok_or_else(|| anyhow!("找不到要切分的片段"))?;
        ensure!(
            split_frame > clip.timeline_start && split_frame < clip.timeline_end(),
            "请将播放头移到片段内部后再切分"
        );
        self.push_undo();
        self.split_clip_inner(cref, split_frame)
    }

    fn split_clip_inner(&mut self, cref: ClipRef, split_frame: u64) -> Result<(ClipRef, ClipRef)> {
        let clip = self
            .clip(cref)
            .ok_or_else(|| anyhow!("找不到要切分的片段"))?
            .clone();
        ensure!(
            split_frame > clip.timeline_start && split_frame < clip.timeline_end(),
            "请将播放头移到片段内部后再切分"
        );

        let offset = split_frame - clip.timeline_start;
        let right_len = clip.length - offset;

        let (left_env, right_env) = if clip.envelope.is_empty() {
            (Vec::new(), Vec::new())
        } else {
            let mid_gain = clip.base_gain(offset);
            let mut left: Vec<VolumePoint> = clip
                .envelope
                .iter()
                .filter(|p| p.offset < offset)
                .cloned()
                .collect();
            left.push(VolumePoint {
                offset,
                gain: mid_gain,
            });
            let mut right = vec![VolumePoint {
                offset: 0,
                gain: mid_gain,
            }];
            right.extend(
                clip.envelope
                    .iter()
                    .filter(|p| p.offset > offset)
                    .map(|p| VolumePoint {
                        offset: p.offset - offset,
                        gain: p.gain,
                    }),
            );
            (left, right)
        };

        let left_clip = Clip {
            id: clip.id,
            asset_id: clip.asset_id,
            name: clip.name.clone(),
            timeline_start: clip.timeline_start,
            source_start: clip.source_start,
            length: offset,
            volume: clip.volume,
            fade_in_frames: clip.fade_in_frames.min(offset),
            fade_in_start_gain: clip.fade_in_start_gain,
            fade_out_frames: 0,
            fade_out_end_gain: 0.0,
            fade_curve: clip.fade_curve,
            envelope: left_env,
        };

        let right_id = self.alloc_id();
        let right_clip = Clip {
            id: right_id,
            asset_id: clip.asset_id,
            name: clip.name,
            timeline_start: split_frame,
            source_start: clip.source_start + offset,
            length: right_len,
            volume: clip.volume,
            fade_in_frames: 0,
            fade_in_start_gain: 0.0,
            fade_out_frames: clip.fade_out_frames.min(right_len),
            fade_out_end_gain: clip.fade_out_end_gain,
            fade_curve: clip.fade_curve,
            envelope: right_env,
        };

        let track = self.track_mut(cref.track_id).unwrap();
        if let Some(slot) = track.clips.iter_mut().find(|c| c.id == clip.id) {
            *slot = left_clip;
        }
        track.clips.push(right_clip);
        track.sort_clips();

        let right_ref = ClipRef {
            track_id: cref.track_id,
            clip_id: right_id,
        };
        self.selected_clip = Some(right_ref);
        Ok((cref, right_ref))
    }

    /// Inserts an empty time gap of `gap_frames` on `track_id` starting at `at_frame`.
    /// If any clip on `track_id` crosses `at_frame`, it is automatically split first,
    /// and the right half plus all subsequent clips on that track are shifted right by `gap_frames`.
    pub fn insert_gap(&mut self, track_id: u64, at_frame: u64, gap_frames: u64) -> Result<()> {
        ensure!(gap_frames > 0, "留白时长必须大于 0");
        ensure!(self.track(track_id).is_some(), "找不到目标音轨");
        self.push_undo();
        self.insert_gap_inner(track_id, at_frame, gap_frames)
    }

    fn insert_gap_inner(&mut self, track_id: u64, at_frame: u64, gap_frames: u64) -> Result<()> {
        let crossing: Vec<u64> = self
            .track(track_id)
            .ok_or_else(|| anyhow!("找不到目标音轨"))?
            .clips
            .iter()
            .filter(|c| c.timeline_start < at_frame && c.timeline_end() > at_frame)
            .map(|c| c.id)
            .collect();
        for clip_id in crossing {
            let _ = self.split_clip_inner(ClipRef { track_id, clip_id }, at_frame)?;
        }
        if let Some(track) = self.track_mut(track_id) {
            for clip in &mut track.clips {
                if clip.timeline_start >= at_frame {
                    clip.timeline_start = clip.timeline_start.saturating_add(gap_frames);
                }
            }
            track.sort_clips();
        }
        Ok(())
    }

    /// Finds a clip on another track (e.g. BGM track) crossing `frame`, for one-click music break.
    pub fn find_music_clip_at(&self, voice_track_id: u64, frame: u64) -> Option<ClipRef> {
        for track in &self.tracks {
            if track.id == voice_track_id {
                continue;
            }
            if let Some(c) = track
                .clips
                .iter()
                .find(|c| frame >= c.timeline_start && frame < c.timeline_end())
            {
                return Some(ClipRef {
                    track_id: track.id,
                    clip_id: c.id,
                });
            }
        }
        None
    }

    /// One-click podcast music showcase break:
    /// 1) Automatically splits `voice_track_id` at `at_frame` (if needed) and shifts subsequent
    ///    speech clips right by `gap_frames` to make room for the music.
    /// 2) On `music_clip`, shapes the volume envelope over `[at_frame .. at_frame + gap_frames]`:
    ///    gradually swells from its current BGM volume up to `peak_gain` over `swell_frames`,
    ///    holds at `peak_gain`, and smoothly fades out over `fade_out_frames` to `end_gain`
    ///    right as the voice resumes!
    #[allow(clippy::too_many_arguments)]
    pub fn insert_music_break(
        &mut self,
        voice_track_id: u64,
        music_clip: ClipRef,
        at_frame: u64,
        gap_frames: u64,
        swell_frames: u64,
        fade_out_frames: u64,
        peak_gain: f32,
        end_gain: f32,
    ) -> Result<()> {
        ensure!(gap_frames > 0, "插乐时长必须大于 0");
        ensure!(
            voice_track_id != music_clip.track_id,
            "人声轨和配乐轨不能是同一条轨道"
        );
        let mclip = self
            .clip(music_clip)
            .ok_or_else(|| anyhow!("找不到配乐片段"))?;
        ensure!(
            at_frame >= mclip.timeline_start && at_frame < mclip.timeline_end(),
            "播放头未位于配乐片段内"
        );

        self.push_undo();
        self.insert_gap_inner(voice_track_id, at_frame, gap_frames)?;

        if let Some(clip) = self.clip_mut(music_clip) {
            let rel_start = at_frame - clip.timeline_start;
            let rel_end = rel_start.saturating_add(gap_frames).min(clip.length);
            let span = rel_end.saturating_sub(rel_start);
            if span > 0 {
                let swell = swell_frames.min(span / 2);
                let fade = fade_out_frames.min(span.saturating_sub(swell));
                let start_g = clip.base_gain(rel_start);
                let peak_g = peak_gain.clamp(0.0, MAX_GAIN);
                let end_g = end_gain.clamp(0.0, MAX_GAIN);

                if clip.envelope.is_empty() && rel_start > 0 {
                    clip.envelope.push(VolumePoint {
                        offset: 0,
                        gain: clip.volume.clamp(0.0, MAX_GAIN),
                    });
                }
                clip.envelope
                    .retain(|p| p.offset < rel_start || p.offset > rel_end);
                clip.envelope.push(VolumePoint {
                    offset: rel_start,
                    gain: start_g,
                });
                let peak_start = rel_start.saturating_add(swell);
                let fade_start = rel_end.saturating_sub(fade);
                if peak_start > rel_start {
                    clip.envelope.push(VolumePoint {
                        offset: peak_start,
                        gain: peak_g,
                    });
                }
                if fade_start > peak_start {
                    clip.envelope.push(VolumePoint {
                        offset: fade_start,
                        gain: peak_g,
                    });
                }
                if rel_end > fade_start {
                    clip.envelope.push(VolumePoint {
                        offset: rel_end,
                        gain: end_g,
                    });
                }
                clip.normalize_envelope();
            }
        }
        self.selected_clip = Some(music_clip);
        Ok(())
    }

    /// Finds the best clip to split at `playhead`:
    /// 1) Selected clip if `playhead` is strictly inside it.
    /// 2) Otherwise any clip on `active_track` containing `playhead`.
    /// 3) Otherwise the first clip on any track containing `playhead`.
    pub fn find_splittable_clip(&self, playhead: u64) -> Option<ClipRef> {
        if let Some(sel) = self.selected_clip
            && let Some(c) = self.clip(sel)
            && playhead > c.timeline_start
            && playhead < c.timeline_end()
        {
            return Some(sel);
        }
        if let Some(track) = self.track(self.active_track)
            && let Some(c) = track
                .clips
                .iter()
                .find(|c| playhead > c.timeline_start && playhead < c.timeline_end())
        {
            return Some(ClipRef {
                track_id: track.id,
                clip_id: c.id,
            });
        }
        for track in &self.tracks {
            if let Some(c) = track
                .clips
                .iter()
                .find(|c| playhead > c.timeline_start && playhead < c.timeline_end())
            {
                return Some(ClipRef {
                    track_id: track.id,
                    clip_id: c.id,
                });
            }
        }
        None
    }

    pub fn delete_clip(&mut self, cref: ClipRef) -> Result<()> {
        let track = self
            .track(cref.track_id)
            .ok_or_else(|| anyhow!("找不到目标音轨"))?;
        ensure!(
            track.clips.iter().any(|c| c.id == cref.clip_id),
            "找不到要删除的片段"
        );
        self.push_undo();
        let track = self.track_mut(cref.track_id).unwrap();
        track.clips.retain(|c| c.id != cref.clip_id);
        if self.selected_clip == Some(cref) {
            self.selected_clip = None;
        }
        Ok(())
    }

    /// Deletes the clip and shifts all subsequent clips on the same track left by its duration,
    /// seamlessly connecting the audio before and after (ideal for removing breath pauses).
    pub fn ripple_delete_clip(&mut self, cref: ClipRef) -> Result<()> {
        let clip = self
            .clip(cref)
            .ok_or_else(|| anyhow!("找不到要删除的片段"))?
            .clone();
        self.push_undo();
        let track = self.track_mut(cref.track_id).unwrap();
        track.clips.retain(|c| c.id != clip.id);
        let shift = clip.length;
        for other in &mut track.clips {
            if other.timeline_start >= clip.timeline_start {
                other.timeline_start = other.timeline_start.saturating_sub(shift);
            }
        }
        track.sort_clips();
        if self.selected_clip == Some(cref) {
            self.selected_clip = None;
        }
        Ok(())
    }

    /// Closes any empty gap immediately before `cref` on the same track by shifting `cref`
    /// and all subsequent clips on that track left to touch the preceding clip's end.
    pub fn close_gap_before(&mut self, cref: ClipRef) -> Result<u64> {
        let clip = self
            .clip(cref)
            .ok_or_else(|| anyhow!("找不到目标片段"))?
            .clone();
        let track = self.track(cref.track_id).unwrap();
        let prev_end = track
            .clips
            .iter()
            .filter(|c| c.id != clip.id && c.timeline_end() <= clip.timeline_start)
            .map(Clip::timeline_end)
            .max()
            .unwrap_or(0);
        let gap = clip.timeline_start.saturating_sub(prev_end);
        if gap == 0 {
            return Ok(0);
        }
        self.push_undo();
        let track = self.track_mut(cref.track_id).unwrap();
        for c in &mut track.clips {
            if c.timeline_start >= clip.timeline_start {
                c.timeline_start = c.timeline_start.saturating_sub(gap);
            }
        }
        track.sort_clips();
        Ok(gap)
    }

    /// Moves a clip to a new timeline position and optionally a different track.
    /// Call `push_undo()` before interactive drag starts rather than on every mouse-move frame.
    pub fn set_clip_position(
        &mut self,
        cref: ClipRef,
        target_track_id: u64,
        new_timeline_start: u64,
    ) -> Option<ClipRef> {
        if cref.track_id == target_track_id {
            let track = self.track_mut(cref.track_id)?;
            let clip = track.clips.iter_mut().find(|c| c.id == cref.clip_id)?;
            clip.timeline_start = new_timeline_start;
            track.sort_clips();
            return Some(cref);
        }
        if !self.tracks.iter().any(|t| t.id == target_track_id) {
            return None;
        }
        let mut clip = {
            let src = self.track_mut(cref.track_id)?;
            let idx = src.clips.iter().position(|c| c.id == cref.clip_id)?;
            src.clips.remove(idx)
        };
        clip.timeline_start = new_timeline_start;
        let dst = self.track_mut(target_track_id)?;
        dst.clips.push(clip);
        dst.sort_clips();
        let new_ref = ClipRef {
            track_id: target_track_id,
            clip_id: cref.clip_id,
        };
        if self.selected_clip == Some(cref) {
            self.selected_clip = Some(new_ref);
        }
        self.active_track = target_track_id;
        Some(new_ref)
    }

    /// Moves `cref` to `new_timeline_start` on its track and shifts all subsequent clips
    /// on the same track by the same delta (ripple / group move).
    pub fn shift_clip_and_following(&mut self, cref: ClipRef, new_timeline_start: u64) {
        let Some(anchor_start) = self.clip(cref).map(|c| c.timeline_start) else {
            return;
        };
        if new_timeline_start == anchor_start {
            return;
        }
        let delta: i64 = new_timeline_start as i64 - anchor_start as i64;
        if let Some(track) = self.track_mut(cref.track_id) {
            for clip in &mut track.clips {
                if clip.id == cref.clip_id || clip.timeline_start >= anchor_start {
                    clip.timeline_start = if delta >= 0 {
                        clip.timeline_start.saturating_add(delta as u64)
                    } else {
                        clip.timeline_start.saturating_sub(delta.unsigned_abs())
                    };
                }
            }
            track.sort_clips();
        }
    }

    /// Trims the left edge of a clip to `new_timeline_start`, adjusting `source_start`,
    /// `length`, fades, and envelope offsets.
    pub fn trim_clip_left(&mut self, cref: ClipRef, new_timeline_start: u64) {
        let Some(clip) = self.clip(cref).cloned() else {
            return;
        };
        let end = clip.timeline_end();
        let min_start = clip.timeline_start.saturating_sub(clip.source_start);
        let max_start = end.saturating_sub(MIN_TRIM_FRAMES.min(clip.length));
        let clamped_start = new_timeline_start.clamp(min_start, max_start);
        if clamped_start == clip.timeline_start {
            return;
        }
        let delta: i64 = clamped_start as i64 - clip.timeline_start as i64;
        let new_source_start = (clip.source_start as i64 + delta) as u64;
        let new_length = end - clamped_start;

        if let Some(target) = self.clip_mut(cref) {
            target.timeline_start = clamped_start;
            target.source_start = new_source_start;
            target.length = new_length;
            target.fade_in_frames = target.fade_in_frames.min(new_length);
            target.fade_out_frames = target.fade_out_frames.min(new_length);
            if !target.envelope.is_empty() {
                let mut shifted = Vec::with_capacity(target.envelope.len());
                if delta > 0 {
                    let cut = delta as u64;
                    let start_g = clip.base_gain(cut);
                    shifted.push(VolumePoint {
                        offset: 0,
                        gain: start_g,
                    });
                    for p in &clip.envelope {
                        if p.offset > cut {
                            shifted.push(VolumePoint {
                                offset: p.offset - cut,
                                gain: p.gain,
                            });
                        }
                    }
                } else {
                    let add = delta.unsigned_abs();
                    for p in &clip.envelope {
                        shifted.push(VolumePoint {
                            offset: p.offset + add,
                            gain: p.gain,
                        });
                    }
                }
                target.envelope = shifted;
                target.normalize_envelope();
            }
        }
        if let Some(track) = self.track_mut(cref.track_id) {
            track.sort_clips();
        }
    }

    /// Trims the right edge of a clip to `new_timeline_end`, bounded by the underlying asset length.
    pub fn trim_clip_right(&mut self, cref: ClipRef, new_timeline_end: u64) {
        let Some(clip) = self.clip(cref).cloned() else {
            return;
        };
        let asset_frames = self
            .assets
            .get(&clip.asset_id)
            .map_or(clip.source_start + clip.length, |a| a.frames);
        let max_len = asset_frames.saturating_sub(clip.source_start).max(clip.length);
        let min_len = MIN_TRIM_FRAMES.min(clip.length).max(1);
        let desired_len = new_timeline_end
            .saturating_sub(clip.timeline_start)
            .clamp(min_len, max_len);
        if desired_len == clip.length {
            return;
        }
        if let Some(target) = self.clip_mut(cref) {
            target.length = desired_len;
            target.fade_in_frames = target.fade_in_frames.min(desired_len);
            target.fade_out_frames = target.fade_out_frames.min(desired_len);
            if !target.envelope.is_empty() {
                if desired_len < clip.length {
                    let end_g = clip.base_gain(desired_len);
                    target.envelope.retain(|p| p.offset < desired_len);
                    target.envelope.push(VolumePoint {
                        offset: desired_len,
                        gain: end_g,
                    });
                }
                target.normalize_envelope();
            }
        }
    }

    /// Magnetic snapping for clip placement or edge trimming.
    /// Returns `(snapped_start, Some(guide_frame))` when snapped, or `(candidate, None)`.
    pub fn snap_clip_start(
        &self,
        candidate_start: u64,
        clip_length: u64,
        ignore_clip_id: u64,
        playhead: u64,
        threshold_frames: u64,
    ) -> (u64, Option<u64>) {
        if threshold_frames == 0 {
            return (candidate_start, None);
        }
        let mut targets = Vec::with_capacity(16);
        targets.push(0);
        targets.push(playhead);
        for track in &self.tracks {
            for c in &track.clips {
                if c.id == ignore_clip_id {
                    continue;
                }
                targets.push(c.timeline_start);
                targets.push(c.timeline_end());
            }
        }

        let mut best: Option<(u64, u64, u64)> = None; // (dist, snapped_start, guide_frame)
        let candidate_end = candidate_start.saturating_add(clip_length);

        for t in targets {
            let d_start = candidate_start.abs_diff(t);
            if d_start <= threshold_frames
                && best.is_none_or(|(bd, _, _)| d_start < bd)
            {
                best = Some((d_start, t, t));
            }
            if clip_length > 0 && t >= clip_length {
                let d_end = candidate_end.abs_diff(t);
                if d_end <= threshold_frames && best.is_none_or(|(bd, _, _)| d_end < bd) {
                    best = Some((d_end, t - clip_length, t));
                }
            }
        }

        if let Some((_, snapped, guide)) = best {
            (snapped, Some(guide))
        } else {
            (candidate_start, None)
        }
    }

    /// Magnetic snapping for a single timeline edge (playhead, trim edge).
    pub fn snap_edge(
        &self,
        candidate: u64,
        ignore_clip_id: u64,
        playhead: u64,
        threshold_frames: u64,
    ) -> (u64, Option<u64>) {
        self.snap_clip_start(candidate, 0, ignore_clip_id, playhead, threshold_frames)
    }
}

pub fn gain_to_db_label(gain: f32) -> String {
    if gain <= 0.0005 {
        "-∞ dB".into()
    } else {
        let db = 20.0 * gain.log10();
        if db >= 0.05 {
            format!("+{db:.1} dB")
        } else if db <= -0.05 {
            format!("{db:.1} dB")
        } else {
            "0.0 dB".into()
        }
    }
}
