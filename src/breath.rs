use crate::{
    audio::Track,
    edit::{Span, stamp},
};
use anyhow::{Result, ensure};
use std::{
    fmt,
    io::{Read, Write},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BreathPreset {
    Natural,
    Relaxed,
    Compact,
}

impl BreathPreset {
    pub const ALL: [Self; 3] = [Self::Natural, Self::Relaxed, Self::Compact];

    pub fn label(self) -> &'static str {
        match self {
            Self::Natural => "自然呼吸",
            Self::Relaxed => "舒缓叙事",
            Self::Compact => "紧凑干练",
        }
    }

    pub fn cli_name(self) -> &'static str {
        match self {
            Self::Natural => "natural",
            Self::Relaxed => "relaxed",
            Self::Compact => "compact",
        }
    }

    pub fn summary(self) -> &'static str {
        match self {
            Self::Natural => "句间留 0.35s，段落留 0.65s~0.90s",
            Self::Relaxed => "句间留 0.45s，段落留 0.80s~1.10s",
            Self::Compact => "句间留 0.24s，段落留 0.48s~0.68s",
        }
    }

    pub fn config(self) -> BreathConfig {
        match self {
            Self::Natural => BreathConfig {
                min_pause_s: 0.55,
                keep_breath_s: 0.35,
                paragraph_pause_s: 1.05,
                keep_paragraph_s: 0.65,
                section_pause_s: 1.80,
                keep_section_s: 0.90,
                lead_keep_s: 0.30,
                trail_keep_s: 0.50,
                crossfade_ms: 25,
            },
            Self::Relaxed => BreathConfig {
                min_pause_s: 0.70,
                keep_breath_s: 0.45,
                paragraph_pause_s: 1.25,
                keep_paragraph_s: 0.80,
                section_pause_s: 2.00,
                keep_section_s: 1.10,
                lead_keep_s: 0.35,
                trail_keep_s: 0.60,
                crossfade_ms: 25,
            },
            Self::Compact => BreathConfig {
                min_pause_s: 0.42,
                keep_breath_s: 0.24,
                paragraph_pause_s: 1.00,
                keep_paragraph_s: 0.48,
                section_pause_s: 1.60,
                keep_section_s: 0.68,
                lead_keep_s: 0.20,
                trail_keep_s: 0.35,
                crossfade_ms: 20,
            },
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct BreathConfig {
    /// Pauses shorter than this (seconds) are untouched.
    pub min_pause_s: f64,
    /// Target kept pause (seconds) for normal inter-clause/sentence breaths.
    pub keep_breath_s: f64,
    /// Pauses >= this (seconds) are treated as paragraph breaks.
    pub paragraph_pause_s: f64,
    /// Target kept pause (seconds) for paragraph breaks.
    pub keep_paragraph_s: f64,
    /// Pauses >= this (seconds) are treated as long section/topic transitions.
    pub section_pause_s: f64,
    /// Target kept pause (seconds) for section/topic transitions.
    pub keep_section_s: f64,
    /// Leading silence kept before the first utterance.
    pub lead_keep_s: f64,
    /// Trailing silence kept after the final utterance.
    pub trail_keep_s: f64,
    /// Raised-cosine crossfade duration in milliseconds (0 disables crossfade).
    pub crossfade_ms: u32,
}

impl Default for BreathConfig {
    fn default() -> Self {
        BreathPreset::Natural.config()
    }
}

impl BreathConfig {
    pub fn validate(&self) -> Result<()> {
        ensure!(self.min_pause_s > 0.1, "最小停顿阈值必须大于 0.1 秒");
        ensure!(
            self.keep_breath_s >= 0.05 && self.keep_breath_s < self.min_pause_s,
            "普通气口留白需大于 0.05 秒且小于最小停顿阈值"
        );
        ensure!(
            self.paragraph_pause_s >= self.min_pause_s
                && self.keep_paragraph_s >= self.keep_breath_s
                && self.keep_paragraph_s < self.paragraph_pause_s,
            "段落停顿参数范围无效"
        );
        ensure!(
            self.section_pause_s >= self.paragraph_pause_s
                && self.keep_section_s >= self.keep_paragraph_s
                && self.keep_section_s < self.section_pause_s,
            "大段落停顿参数范围无效"
        );
        ensure!(self.lead_keep_s >= 0.0 && self.trail_keep_s >= 0.0, "首尾留白不能为负");
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CutKind {
    Leading,
    Breath,
    Paragraph,
    Section,
    Trailing,
}

impl CutKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Leading => "开头空白",
            Self::Breath => "普通气口",
            Self::Paragraph => "段落停顿",
            Self::Section => "长段转场",
            Self::Trailing => "结尾空白",
        }
    }
}

impl fmt::Display for CutKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

#[derive(Clone, Debug)]
pub struct BreathCut {
    /// Original pause boundaries in sample frames.
    pub pause: Span,
    /// Exact frame range to delete on the original timeline.
    pub span: Span,
    /// Remaining gap length in frames after cutting.
    pub kept_gap_frames: u64,
    pub kind: CutKind,
}

#[derive(Clone, Debug, Default)]
pub struct BreathStats {
    pub total_frames: u64,
    pub removed_frames: u64,
    pub rate: u32,
    pub breath_cuts: usize,
    pub paragraph_cuts: usize,
    pub section_cuts: usize,
    pub lead_trail_cuts: usize,
    pub rejected_noise_islands: usize,
}

impl BreathStats {
    pub fn kept_frames(&self) -> u64 {
        self.total_frames.saturating_sub(self.removed_frames)
    }

    pub fn saved_percent(&self) -> f64 {
        if self.total_frames == 0 {
            0.0
        } else {
            100.0 * self.removed_frames as f64 / self.total_frames as f64
        }
    }
}

#[derive(Clone, Debug)]
pub struct BreathAnalysis {
    pub cuts: Vec<BreathCut>,
    pub stats: BreathStats,
}

impl BreathAnalysis {
    pub fn marks(&self) -> Vec<Span> {
        self.cuts.iter().map(|c| c.span.clone()).collect()
    }

    pub fn write_report(
        &self,
        mut w: impl Write,
        source_label: &str,
        preset_label: &str,
        cfg: &BreathConfig,
    ) -> Result<()> {
        let r = self.stats.rate;
        writeln!(w, "# 声剪 · 智能剪气口清单 ({preset_label})")?;
        writeln!(w, "源文件: {source_label}")?;
        writeln!(
            w,
            "参数: 触发停顿>={:.2}s | 气口留白={:.2}s | 段落(>={:.2}s)留白={:.2}s | 长段(>={:.2}s)留白={:.2}s | 接缝淡化={}ms",
            cfg.min_pause_s,
            cfg.keep_breath_s,
            cfg.paragraph_pause_s,
            cfg.keep_paragraph_s,
            cfg.section_pause_s,
            cfg.keep_section_s,
            cfg.crossfade_ms
        )?;
        writeln!(w, "原始时长: {}", stamp(self.stats.total_frames, r))?;
        writeln!(w, "剪后时长: {}", stamp(self.stats.kept_frames(), r))?;
        writeln!(
            w,
            "节省时长: {} (-{:.1}%) | 共 {} 处剪辑（普通气口 {}、段落停顿 {}、长段转场 {}、首尾 {}）| 过滤停顿杂音 {} 处",
            stamp(self.stats.removed_frames, r),
            self.stats.saved_percent(),
            self.cuts.len(),
            self.stats.breath_cuts,
            self.stats.paragraph_cuts,
            self.stats.section_cuts,
            self.stats.lead_trail_cuts,
            self.stats.rejected_noise_islands,
        )?;
        writeln!(
            w,
            "\n序号\t类型\t原停顿起止\t原停顿(s)\t剪去区间(原时间轴)\t剪去(s)\t保留留白(s)"
        )?;
        for (i, c) in self.cuts.iter().enumerate() {
            let pause_s = (c.pause.end - c.pause.start) as f64 / f64::from(r);
            let cut_s = (c.span.end - c.span.start) as f64 / f64::from(r);
            let kept_s = c.kept_gap_frames as f64 / f64::from(r);
            writeln!(
                w,
                "{:03}\t{}\t{}~{}\t{:.2}\t{}~{}\t{:.2}\t{:.2}",
                i + 1,
                c.kind.label(),
                stamp(c.pause.start, r),
                stamp(c.pause.end, r),
                pause_s,
                stamp(c.span.start, r),
                stamp(c.span.end, r),
                cut_s,
                kept_s,
            )?;
        }
        w.flush()?;
        Ok(())
    }
}

struct FrameFeatures {
    rms_db: Vec<f64>,
    low_db: Vec<f64>,
    hi_db: Vec<f64>,
    zcr: Vec<f64>,
    hop: usize,
}

fn extract_features_from_reader(
    mut reader: impl Read,
    rate: u32,
    channels: u16,
    total_frames: u64,
) -> Result<FrameFeatures> {
    let hop = ((rate as usize) / 100).max(1); // 10 ms frames
    let n_frames = (total_frames as usize) / hop;
    let mut rms_db = Vec::with_capacity(n_frames);
    let mut low_db = Vec::with_capacity(n_frames);
    let mut hi_db = Vec::with_capacity(n_frames);
    let mut zcr = Vec::with_capacity(n_frames);

    // 1st-order HPF at ~100 Hz and LPF at ~1200 Hz, adapted to any sample rate.
    let dt = 1.0 / f64::from(rate);
    let rc_hp = 1.0 / (2.0 * std::f64::consts::PI * 100.0);
    let hp_alpha = (rc_hp / (rc_hp + dt)) as f32;
    let rc_lp = 1.0 / (2.0 * std::f64::consts::PI * 1200.0);
    let lp_beta = (dt / (rc_lp + dt)) as f32;

    let mut hp_px = 0.0f32;
    let mut hp_py = 0.0f32;
    let mut lp_y = 0.0f32;

    let ch = usize::from(channels);
    let frame_bytes = hop * ch * 2;
    let mut buf = vec![0u8; frame_bytes];
    let inv_ch = 1.0f32 / (ch as f32);

    let to_db = |sum_sq: f64| -> f64 {
        let rms = (sum_sq / hop as f64).sqrt();
        if rms > 1e-10 {
            20.0 * rms.log10()
        } else {
            -120.0
        }
    };

    for _ in 0..n_frames {
        reader.read_exact(&mut buf)?;
        let mut s_all = 0.0f64;
        let mut s_low = 0.0f64;
        let mut s_hi = 0.0f64;
        let mut zc = 0usize;
        let mut prev = 0.0f32;

        for sample_frame in buf.chunks_exact(ch * 2) {
            let mut mono = 0.0f32;
            for c in sample_frame.chunks_exact(2) {
                mono += i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0;
            }
            let x = mono * inv_ch;
            let y = hp_alpha * (hp_py + x - hp_px);
            hp_px = x;
            hp_py = y;

            lp_y += lp_beta * (y - lp_y);
            let hi = y - lp_y;

            s_all += f64::from(y) * f64::from(y);
            s_low += f64::from(lp_y) * f64::from(lp_y);
            s_hi += f64::from(hi) * f64::from(hi);
            if (y >= 0.0) != (prev >= 0.0) {
                zc += 1;
            }
            prev = y;
        }

        rms_db.push(to_db(s_all));
        low_db.push(to_db(s_low));
        hi_db.push(to_db(s_hi));
        zcr.push(zc as f64 / hop as f64);
    }

    Ok(FrameFeatures {
        rms_db,
        low_db,
        hi_db,
        zcr,
        hop,
    })
}

struct Island {
    start: usize,
    end: usize,
    rejected: bool,
}

pub fn analyze_track(track: &Track, cfg: &BreathConfig) -> Result<BreathAnalysis> {
    cfg.validate()?;
    let reader = track.reader(&track.original(), 0)?;
    let feats = extract_features_from_reader(reader, track.rate, track.channels, track.frames)?;
    Ok(analyze_features(&feats, track.rate, track.frames, cfg))
}

/// Analyze raw mono i16 samples directly (also convenient for unit tests).
pub fn analyze_mono_i16(samples: &[i16], rate: u32, cfg: &BreathConfig) -> Result<BreathAnalysis> {
    cfg.validate()?;
    let mut bytes = Vec::with_capacity(samples.len() * 2);
    for &s in samples {
        bytes.extend_from_slice(&s.to_le_bytes());
    }
    let feats = extract_features_from_reader(bytes.as_slice(), rate, 1, samples.len() as u64)?;
    Ok(analyze_features(&feats, rate, samples.len() as u64, cfg))
}

fn analyze_features(
    feats: &FrameFeatures,
    rate: u32,
    total_frames: u64,
    cfg: &BreathConfig,
) -> BreathAnalysis {
    let n_frames = feats.rms_db.len();
    let hop = feats.hop as u64;
    let orig_dur_s = total_frames as f64 / f64::from(rate);

    let mut stats = BreathStats {
        total_frames,
        rate,
        ..Default::default()
    };

    if n_frames < 50 {
        return BreathAnalysis {
            cuts: Vec::new(),
            stats,
        };
    }

    // 1. Local adaptive noise floor (P10) and speech level (P80) on rolling 60s window
    let block_frames = 1000usize; // 10s step
    let n_blocks = n_frames.div_ceil(block_frames);
    let mut block_noise = vec![-65.0f64; n_blocks];
    let mut block_speech = vec![-28.0f64; n_blocks];

    for b in 0..n_blocks {
        let center = b * block_frames + block_frames / 2;
        let w0 = center.saturating_sub(3000);
        let w1 = (center + 3000).min(n_frames);
        let mut sub: Vec<f64> = feats.rms_db[w0..w1].to_vec();
        sub.sort_by(|a, b| a.total_cmp(b));
        let p10 = sub[sub.len() * 10 / 100].clamp(-74.0, -52.0);
        let p80 = sub[sub.len() * 80 / 100].clamp(-42.0, -10.0);
        block_noise[b] = p10;
        block_speech[b] = p80;
    }

    let get_thresh = |fi: usize| -> (f64, f64, f64, f64) {
        let b = (fi / block_frames).min(n_blocks - 1);
        let noise = block_noise[b];
        let speech = block_speech[b];
        let t_high = (noise + 20.0).max(speech - 14.5).min(speech - 9.0);
        let t_low = (noise + 12.0).max(speech - 22.0).min(t_high - 5.0);
        (t_high, t_low, speech, noise)
    };

    // 2. Hysteresis speech detection (protects soft consonants & trailing vowels)
    let mut active = vec![false; n_frames];
    for fi in 0..n_frames {
        let (t_high, _, _, _) = get_thresh(fi);
        if feats.rms_db[fi] >= t_high {
            active[fi] = true;
        }
    }
    let mut grown = active.clone();
    for fi in 0..n_frames {
        if active[fi] {
            let mut j = fi;
            while j > 0 && !grown[j - 1] {
                let (_, t_low, _, _) = get_thresh(j - 1);
                if feats.rms_db[j - 1] >= t_low {
                    grown[j - 1] = true;
                    j -= 1;
                } else {
                    break;
                }
            }
            let mut j = fi + 1;
            while j < n_frames && !grown[j] {
                let (_, t_low, _, _) = get_thresh(j);
                if feats.rms_db[j] >= t_low {
                    grown[j] = true;
                    j += 1;
                } else {
                    break;
                }
            }
        }
    }

    // Bridge short intra-word / plosive closures (<= 100 ms)
    let bridge_short = 10usize;
    let mut i = 0;
    while i < n_frames {
        if !grown[i] {
            let s = i;
            while i < n_frames && !grown[i] {
                i += 1;
            }
            let e = i;
            if s > 0 && e < n_frames && (e - s) <= bridge_short {
                grown[s..e].fill(true);
            }
        } else {
            i += 1;
        }
    }

    // 3. Extract islands and reject isolated clicks, breaths, and mic/splice thumps
    let mut islands: Vec<Island> = Vec::new();
    let mut i = 0;
    while i < n_frames {
        if grown[i] {
            let s = i;
            while i < n_frames && grown[i] {
                i += 1;
            }
            let e = i;
            let len = e - s;
            let mut max_rms = -120.0f64;
            let mut max_low = -120.0f64;
            let mut max_hi = -120.0f64;
            let mut sum_zcr = 0.0f64;
            let mut sum_hml = 0.0f64;
            for k in s..e {
                max_rms = max_rms.max(feats.rms_db[k]);
                max_low = max_low.max(feats.low_db[k]);
                max_hi = max_hi.max(feats.hi_db[k]);
                sum_zcr += feats.zcr[k];
                sum_hml += feats.hi_db[k] - feats.low_db[k];
            }
            let avg_zcr = sum_zcr / len as f64;
            let avg_hml = sum_hml / len as f64;
            let (_, _, speech_ref, _) = get_thresh((s + e) / 2);

            let candidate_noise = len <= 5
                || (len <= 7 && max_rms < speech_ref - 8.0)
                || (len <= 45
                    && max_low < speech_ref - 17.0
                    && max_rms < speech_ref - 10.0
                    && avg_zcr > 0.14
                    && avg_hml > -3.0)
                || (len <= 18 && max_rms < speech_ref - 11.0 && max_hi < -54.0)
                || (len <= 16 && max_rms < speech_ref - 12.5);

            islands.push(Island {
                start: s,
                end: e,
                rejected: candidate_noise,
            });
        } else {
            i += 1;
        }
    }

    // Reject only truly isolated non-speech islands (>= 180 ms gap from speech on both sides).
    // Start and end of file count as infinite silence so frame-0 mic pops are cleaned.
    let mut is_speech = vec![true; islands.len()];
    let mut rejected_mask = vec![false; n_frames];
    for idx in 0..islands.len() {
        if islands[idx].rejected {
            let gap_left = (0..idx)
                .rev()
                .find(|&p| is_speech[p])
                .map_or(usize::MAX, |p| islands[idx].start.saturating_sub(islands[p].end));
            let gap_right = ((idx + 1)..islands.len())
                .find(|&n| !islands[n].rejected)
                .map_or(usize::MAX, |n| islands[n].start.saturating_sub(islands[idx].end));
            if gap_left >= 18 && gap_right >= 18 {
                is_speech[idx] = false;
                stats.rejected_noise_islands += 1;
                rejected_mask[islands[idx].start..islands[idx].end].fill(true);
            }
        }
    }

    let speech_raw: Vec<(usize, usize)> = islands
        .iter()
        .enumerate()
        .filter(|(idx, _)| is_speech[*idx])
        .map(|(_, isl)| (isl.start, isl.end))
        .collect();

    if speech_raw.is_empty() {
        return BreathAnalysis {
            cuts: Vec::new(),
            stats,
        };
    }

    // Merge speech segments separated by < min_pause_s
    let min_pause_f = (cfg.min_pause_s * 100.0).round() as usize;
    let mut speech_segs: Vec<(usize, usize)> = Vec::new();
    for (s, e) in speech_raw {
        if let Some(last) = speech_segs.last_mut()
            && s.saturating_sub(last.1) < min_pause_f
        {
            last.1 = e;
            continue;
        }
        speech_segs.push((s, e));
    }

    let mut cuts: Vec<BreathCut> = Vec::new();

    // 4. Leading silence
    let first_s = speech_segs[0].0;
    let first_s_sec = first_s as f64 * 0.01;
    if first_s_sec > cfg.lead_keep_s + 0.12 {
        let keep_start = ((first_s_sec - cfg.lead_keep_s) * f64::from(rate)).round() as u64;
        let pause_end = (first_s as u64 * hop).min(total_frames);
        if keep_start > 0 && keep_start < pause_end {
            cuts.push(BreathCut {
                pause: 0..pause_end,
                span: 0..keep_start,
                kept_gap_frames: pause_end - keep_start,
                kind: CutKind::Leading,
            });
            stats.lead_trail_cuts += 1;
        }
    }

    // 5. Internal pauses with 3-tier natural pacing + noise-swallowing cut placement
    for pair in speech_segs.windows(2) {
        let prev_end_f = pair[0].1;
        let next_start_f = pair[1].0;
        let pause_f = next_start_f.saturating_sub(prev_end_f);
        let pause_s = pause_f as f64 * 0.01;

        let (target_gap_s, kind) = if pause_s >= cfg.section_pause_s {
            (cfg.keep_section_s, CutKind::Section)
        } else if pause_s >= cfg.paragraph_pause_s {
            (cfg.keep_paragraph_s, CutKind::Paragraph)
        } else {
            (cfg.keep_breath_s, CutKind::Breath)
        };

        let target_f = (target_gap_s * 100.0).round() as usize;
        // Require at least 80 ms of actual savings before making a splice
        if pause_f <= target_f + 8 {
            continue;
        }

        let remove_f = pause_f - target_f;
        // Never get closer than 100 ms to either speech edge so consonants/tails stay 100% intact
        let min_pad = 10usize.min(target_f / 2);
        let search_lo = prev_end_f + min_pad;
        let search_hi = next_start_f.saturating_sub(min_pad + remove_f);
        if search_lo > search_hi {
            continue;
        }

        // Preferred center keeps ~48% post-roll and ~52% pre-roll
        let pref_cs = prev_end_f + ((target_f as f64) * 0.48).round() as usize;
        let (_, _, _, local_noise) = get_thresh((prev_end_f + next_start_f) / 2);

        // Score every candidate deletion window [cs, cs + remove_f):
        //   - Strongly prefer deleting rejected noise/breath/thump frames inside the pause
        //   - Prefer quietest room tone right at the two splice edges (cs and ce)
        //   - Gently prefer staying near the balanced 48%/52% split
        // Precompute cumulative "noise penalty" inside this pause so evaluation is O(pause_f)
        let mut cum_noise = vec![0.0f64; pause_f + 1];
        for off in 0..pause_f {
            let fi = prev_end_f + off;
            let excess = (feats.rms_db[fi] - (local_noise + 8.0)).max(0.0);
            let rej_bonus = if rejected_mask[fi] { 25.0 } else { 0.0 };
            cum_noise[off + 1] = cum_noise[off] + excess + rej_bonus;
        }

        let mut best_cs = pref_cs.clamp(search_lo, search_hi);
        let mut best_score = f64::NEG_INFINITY;

        for cs in search_lo..=search_hi {
            let ce = cs + remove_f;
            let off_s = cs - prev_end_f;
            let off_e = ce - prev_end_f;
            let removed_noise = cum_noise[off_e] - cum_noise[off_s];
            let edge_quiet = -(feats.rms_db[cs].max(-75.0) + feats.rms_db[ce].max(-75.0)) * 0.6;
            let dist_penalty = ((cs as isize - pref_cs as isize).abs() as f64) * 0.12;
            let score = removed_noise + edge_quiet - dist_penalty;
            if score > best_score {
                best_score = score;
                best_cs = cs;
            }
        }

        let best_ce = best_cs + remove_f;
        let cs_sample = (best_cs as u64 * hop).min(total_frames);
        let ce_sample = (best_ce as u64 * hop).min(total_frames);
        let pause_start_sample = (prev_end_f as u64 * hop).min(total_frames);
        let pause_end_sample = (next_start_f as u64 * hop).min(total_frames);

        if ce_sample > cs_sample {
            cuts.push(BreathCut {
                pause: pause_start_sample..pause_end_sample,
                span: cs_sample..ce_sample,
                kept_gap_frames: (pause_end_sample - pause_start_sample)
                    .saturating_sub(ce_sample - cs_sample),
                kind,
            });
            match kind {
                CutKind::Breath => stats.breath_cuts += 1,
                CutKind::Paragraph => stats.paragraph_cuts += 1,
                CutKind::Section => stats.section_cuts += 1,
                _ => {}
            }
        }
    }

    // 6. Trailing silence
    let last_e = speech_segs.last().unwrap().1;
    let last_e_sec = last_e as f64 * 0.01;
    let trail_s = orig_dur_s - last_e_sec;
    if trail_s > cfg.trail_keep_s + 0.15 {
        let cut_start = ((last_e_sec + cfg.trail_keep_s) * f64::from(rate)).round() as u64;
        let pause_start = (last_e as u64 * hop).min(total_frames);
        if cut_start > pause_start && cut_start < total_frames {
            cuts.push(BreathCut {
                pause: pause_start..total_frames,
                span: cut_start..total_frames,
                kept_gap_frames: cut_start - pause_start,
                kind: CutKind::Trailing,
            });
            stats.lead_trail_cuts += 1;
        }
    }

    stats.removed_frames = cuts.iter().map(|c| c.span.end - c.span.start).sum();
    BreathAnalysis { cuts, stats }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synth_tone(samples: &mut Vec<i16>, rate: u32, secs: f64, amp: f32, freq: f64) {
        let n = (rate as f64 * secs).round() as usize;
        for i in 0..n {
            let s = (2.0 * std::f64::consts::PI * freq * i as f64 / f64::from(rate)).sin() as f32
                * amp;
            samples.push((s * 32767.0).round() as i16);
        }
    }

    fn synth_silence(samples: &mut Vec<i16>, rate: u32, secs: f64) {
        let n = (rate as f64 * secs).round() as usize;
        // Subtle deterministic room tone (~ -70 dBFS)
        for i in 0..n {
            let v = if i % 2 == 0 { 8 } else { -8 };
            samples.push(v);
        }
    }

    #[test]
    fn preserves_tiered_paragraph_and_section_pauses() {
        let rate = 16000;
        let mut pcm = Vec::new();
        // Leading silence 1.2s
        synth_silence(&mut pcm, rate, 1.2);
        // Sentence 1 (1.0s)
        synth_tone(&mut pcm, rate, 1.0, 0.08, 220.0);
        // Short natural pause 0.30s (must stay untouched!)
        synth_silence(&mut pcm, rate, 0.30);
        // Sentence 2 (1.0s)
        synth_tone(&mut pcm, rate, 1.0, 0.08, 240.0);
        // Breath pause 0.85s -> kept ~0.35s
        synth_silence(&mut pcm, rate, 0.85);
        // Sentence 3 (1.0s)
        synth_tone(&mut pcm, rate, 1.0, 0.08, 210.0);
        // Paragraph pause 1.40s with a 20ms click in the middle -> kept ~0.65s
        synth_silence(&mut pcm, rate, 0.65);
        synth_tone(&mut pcm, rate, 0.02, 0.04, 1500.0);
        synth_silence(&mut pcm, rate, 0.73);
        // Sentence 4 (1.0s)
        synth_tone(&mut pcm, rate, 1.0, 0.08, 230.0);
        // Section pause 2.40s -> kept ~0.90s
        synth_silence(&mut pcm, rate, 2.40);
        // Sentence 5 (1.0s)
        synth_tone(&mut pcm, rate, 1.0, 0.08, 200.0);
        // Trailing silence 1.5s -> kept ~0.50s
        synth_silence(&mut pcm, rate, 1.50);

        let cfg = BreathPreset::Natural.config();
        let res = analyze_mono_i16(&pcm, rate, &cfg).unwrap();

        assert_eq!(res.stats.lead_trail_cuts, 2);
        assert_eq!(res.stats.breath_cuts, 1);
        assert_eq!(res.stats.paragraph_cuts, 1);
        assert_eq!(res.stats.section_cuts, 1);
        assert!(res.stats.rejected_noise_islands >= 1);

        let breath = res.cuts.iter().find(|c| c.kind == CutKind::Breath).unwrap();
        let para = res.cuts.iter().find(|c| c.kind == CutKind::Paragraph).unwrap();
        let sect = res.cuts.iter().find(|c| c.kind == CutKind::Section).unwrap();

        let to_s = |f: u64| f as f64 / f64::from(rate);
        assert!((to_s(breath.kept_gap_frames) - cfg.keep_breath_s).abs() < 0.05);
        assert!((to_s(para.kept_gap_frames) - cfg.keep_paragraph_s).abs() < 0.05);
        assert!((to_s(sect.kept_gap_frames) - cfg.keep_section_s).abs() < 0.05);
        // Paragraph gap must be noticeably longer than breath gap, and section even longer
        assert!(para.kept_gap_frames > breath.kept_gap_frames + (rate as u64 / 5));
        assert!(sect.kept_gap_frames > para.kept_gap_frames + (rate as u64 / 6));
    }

    #[test]
    fn rejects_invalid_config() {
        let mut cfg = BreathConfig::default();
        cfg.keep_breath_s = 0.8;
        assert!(cfg.validate().is_err());
    }
}
