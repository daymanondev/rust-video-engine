//! Synchronized multi-track ripple cutting driven by caption cues, detected
//! silent pauses, or explicit `[start, end)` frame ranges.
//!
//! Video tracks, isolated/detached dialogue tracks, and captions ripple together
//! under a single monotonic frame map $M(t)$. Continuous background music beds
//! remain uncut, trim to the new synchronized timeline end, and automatically
//! re-duck when they already carry a speech-ducking gain envelope.
use super::{Caption, Clip, Project};
use crate::audio::{
    duck::{
        DEFAULT_REDUCTION_DB, MAX_REDUCTION_DB, MIN_REDUCTION_DB, detect_speech_from_rms,
        detect_speech_with_threshold, duck_project_clip,
    },
    sample_at,
    timeline::TimelineMix,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    ops::Range,
};

pub const DEFAULT_MIN_SILENCE_SEC: f64 = 0.50;
pub const MIN_ALLOWED_SILENCE_SEC: f64 = 0.15;
pub const MAX_ALLOWED_SILENCE_SEC: f64 = 30.0;
pub const DEFAULT_PADDING_SEC: f64 = 0.12;
pub const MAX_ALLOWED_PADDING_SEC: f64 = 5.0;
pub const MIN_THRESHOLD_DB: f32 = -80.0;
pub const MAX_THRESHOLD_DB: f32 = -6.0;

const ANALYSIS_RATE: u32 = 16_000;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SilenceOptions {
    pub min_silence_sec: f64,
    pub padding_sec: f64,
    pub threshold_db: Option<f32>,
    pub lane: Option<usize>,
    pub ripple_music: bool,
}

impl Default for SilenceOptions {
    fn default() -> Self {
        Self {
            min_silence_sec: DEFAULT_MIN_SILENCE_SEC,
            padding_sec: DEFAULT_PADDING_SEC,
            threshold_db: None,
            lane: None,
            ripple_music: false,
        }
    }
}

impl SilenceOptions {
    pub fn validate(&self, track_count: usize) -> Result<()> {
        ensure!(
            self.min_silence_sec.is_finite()
                && (MIN_ALLOWED_SILENCE_SEC..=MAX_ALLOWED_SILENCE_SEC)
                    .contains(&self.min_silence_sec),
            "minSilenceSec must be between {MIN_ALLOWED_SILENCE_SEC} and {MAX_ALLOWED_SILENCE_SEC}"
        );
        ensure!(
            self.padding_sec.is_finite()
                && (0.0..=MAX_ALLOWED_PADDING_SEC).contains(&self.padding_sec),
            "paddingSec must be between 0.0 and {MAX_ALLOWED_PADDING_SEC}"
        );
        if let Some(db) = self.threshold_db {
            ensure!(
                db.is_finite() && (MIN_THRESHOLD_DB..=MAX_THRESHOLD_DB).contains(&db),
                "thresholdDb must be between {MIN_THRESHOLD_DB} and {MAX_THRESHOLD_DB}"
            );
        }
        if let Some(lane) = self.lane {
            ensure!(
                lane < track_count,
                "Track {} does not exist in project ({track_count} track(s))",
                lane + 1
            );
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CutRangeInfo {
    pub start_frame: u32,
    pub end_frame: u32,
    pub frames: u32,
    pub start_sec: f64,
    pub end_sec: f64,
    pub duration_sec: f64,
    pub mapped_frame: u32,
    pub mapped_sec: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CutReport {
    pub ranges: Vec<CutRangeInfo>,
    pub frames_before: u32,
    pub frames_after: u32,
    pub frames_removed: u32,
    pub duration_removed_sec: f64,
    pub captions_removed: usize,
    /// Per lane, maps each surviving clip index back to its original clip index.
    pub surviving_clip_origins: Vec<Vec<usize>>,
    /// Maps each surviving caption index back to its original caption index.
    pub surviving_caption_origins: Vec<usize>,
}

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

fn frames_to_sec(frames: u32, fps: f64) -> f64 {
    if !fps.is_finite() || fps <= 0.0 {
        0.0
    } else {
        round3(f64::from(frames) / fps)
    }
}

fn build_range_infos(cuts: &[(u32, u32)], fps: f64) -> Vec<CutRangeInfo> {
    cuts.iter()
        .map(|&(s, e)| {
            let frames = e.saturating_sub(s);
            let mapped = map_frame(s, cuts);
            CutRangeInfo {
                start_frame: s,
                end_frame: e,
                frames,
                start_sec: frames_to_sec(s, fps),
                end_sec: frames_to_sec(e, fps),
                duration_sec: frames_to_sec(frames, fps),
                mapped_frame: mapped,
                mapped_sec: frames_to_sec(mapped, fps),
            }
        })
        .collect()
}

/// Validate, sort, and merge overlapping or contiguous half-open cut intervals `[start, end)`.
pub fn normalize_ranges(raw: &[(u32, u32)], horizon: u32) -> Result<Vec<(u32, u32)>> {
    ensure!(!raw.is_empty(), "No cut ranges specified");
    let mut sorted = Vec::with_capacity(raw.len());
    for &(s, e) in raw {
        ensure!(s < e, "Cut range [{s}, {e}) must be non-empty");
        ensure!(
            s < horizon,
            "Cut range [{s}, {e}) starts at or past project end ({horizon})"
        );
        sorted.push((s, e.min(horizon)));
    }
    sorted.sort_unstable();
    let mut merged: Vec<(u32, u32)> = Vec::with_capacity(sorted.len());
    for (s, e) in sorted {
        if let Some(prev) = merged.last_mut()
            && s <= prev.1
        {
            prev.1 = prev.1.max(e);
        } else {
            merged.push((s, e));
        }
    }
    Ok(merged)
}

/// Monotonic frame map $M(t)$ mapping an original timeline frame onto the post-cut timeline.
pub fn map_frame(frame: u32, cuts: &[(u32, u32)]) -> u32 {
    let mut removed = 0u32;
    for &(s, e) in cuts {
        if frame <= s {
            break;
        }
        removed = removed.saturating_add(frame.min(e) - s);
    }
    frame.saturating_sub(removed)
}

/// Inverse frame map projecting a post-cut frame back to its original timeline position.
pub fn unmap_frame(mapped: u32, cuts: &[(u32, u32)]) -> u32 {
    let mut orig = mapped;
    for &(s, e) in cuts {
        if orig >= s {
            orig = orig.saturating_add(e - s);
        } else {
            break;
        }
    }
    orig
}

fn subtract_intervals(start: u32, end: u32, cuts: &[(u32, u32)]) -> Vec<(u32, u32)> {
    let mut out = Vec::new();
    let mut cursor = start;
    for &(cs, ce) in cuts {
        if ce <= cursor {
            continue;
        }
        if cs >= end {
            break;
        }
        if cs > cursor {
            out.push((cursor, cs.min(end)));
        }
        cursor = cursor.max(ce);
        if cursor >= end {
            break;
        }
    }
    if cursor < end {
        out.push((cursor, end));
    }
    out
}

/// Classify project lanes into synchronized lanes (video, isolated/detached dialogue)
/// vs continuous background music beds.
pub(crate) fn synchronized_lanes(project: &Project, ripple_music: bool) -> HashSet<usize> {
    if ripple_music {
        return (0..project.tracks.len()).collect();
    }
    let has_video = project.tracks.iter().flatten().any(|c| !c.audio_only);
    let mut detached_sources: HashMap<&std::path::Path, Vec<Range<u32>>> = HashMap::new();
    for video in project
        .tracks
        .iter()
        .flatten()
        .filter(|c| !c.audio_only && c.gain == 0.0)
    {
        detached_sources
            .entry(video.path.as_path())
            .or_default()
            .push(video.source..video.source.saturating_add(video.length));
    }
    let is_detached = |c: &Clip| -> bool {
        c.audio_only
            && detached_sources
                .get(c.path.as_path())
                .is_some_and(|ranges| {
                    let end = c.source.saturating_add(c.length);
                    ranges.iter().any(|r| c.source < r.end && r.start < end)
                })
    };

    let mut sync = HashSet::new();
    if has_video {
        for (lane, track) in project.tracks.iter().enumerate() {
            let is_music_bed = !track.is_empty()
                && track
                    .iter()
                    .all(|c| c.audio_only && !c.dialogue && !is_detached(c));
            if !is_music_bed {
                sync.insert(lane);
            }
        }
        return sync;
    }

    // Audio-only project classification.
    let has_dialogue = project.tracks.iter().flatten().any(|c| c.dialogue);
    if has_dialogue {
        for (lane, track) in project.tracks.iter().enumerate() {
            let is_music_bed = !track.is_empty() && track.iter().all(|c| !c.dialogue);
            if !is_music_bed {
                sync.insert(lane);
            }
        }
        return sync;
    }

    let has_ducked_lane = project
        .tracks
        .iter()
        .any(|t| !t.is_empty() && t.iter().all(Clip::is_ducked));
    let has_non_ducked_lane = project
        .tracks
        .iter()
        .any(|t| !t.is_empty() && t.iter().any(|c| !c.is_ducked()));
    if has_ducked_lane && has_non_ducked_lane {
        for (lane, track) in project.tracks.iter().enumerate() {
            let is_music_bed = !track.is_empty() && track.iter().all(Clip::is_ducked);
            if !is_music_bed {
                sync.insert(lane);
            }
        }
    } else {
        for lane in 0..project.tracks.len() {
            sync.insert(lane);
        }
    }
    sync
}

fn identity_report(project: &Project) -> CutReport {
    let frames = project.info().frames;
    CutReport {
        ranges: Vec::new(),
        frames_before: frames,
        frames_after: frames,
        frames_removed: 0,
        duration_removed_sec: 0.0,
        captions_removed: 0,
        surviving_clip_origins: project
            .tracks
            .iter()
            .map(|t| (0..t.len()).collect())
            .collect(),
        surviving_caption_origins: (0..project.captions.len()).collect(),
    }
}

impl Project {
    /// Remove half-open timeline ranges `[start, end)` transactionally across all
    /// synchronized lanes and captions, keeping background music beds continuous
    /// unless `ripple_music` is true.
    pub fn cut_ranges(
        &mut self,
        raw_ranges: &[(u32, u32)],
        ripple_music: bool,
    ) -> Result<CutReport> {
        self.validate()?;
        let frames_before = self.info().frames;
        let caption_end = self.captions.last().map_or(0, Caption::end);
        let horizon = frames_before.max(caption_end);
        ensure!(horizon > 0, "Empty timeline");
        let cuts = normalize_ranges(raw_ranges, horizon)?;
        let fps = self.info().fps();

        let sync_lanes = synchronized_lanes(self, ripple_music);
        let old_sync_end = self
            .tracks
            .iter()
            .enumerate()
            .filter(|(l, _)| sync_lanes.contains(l))
            .flat_map(|(_, t)| t.iter())
            .map(Clip::end)
            .max()
            .unwrap_or(frames_before);

        let mut draft = self.clone();
        let mut surviving_clip_origins: Vec<Vec<usize>> = vec![Vec::new(); self.tracks.len()];

        for &lane in &sync_lanes {
            let mut next_track = Vec::new();
            for (orig_idx, clip) in self.tracks[lane].iter().enumerate() {
                for (u, v) in subtract_intervals(clip.at, clip.end(), &cuts) {
                    let mut piece = clip.clone();
                    piece.at = map_frame(u, &cuts);
                    piece.source = clip.source.saturating_add(u - clip.at);
                    piece.length = v - u;
                    next_track.push(piece);
                    surviving_clip_origins[lane].push(orig_idx);
                }
            }
            draft.tracks[lane] = next_track;
        }

        let new_sync_end = draft
            .tracks
            .iter()
            .enumerate()
            .filter(|(l, _)| sync_lanes.contains(l))
            .flat_map(|(_, t)| t.iter())
            .map(Clip::end)
            .max()
            .unwrap_or(0);
        ensure!(
            new_sync_end > 0,
            "Cut removes all video or dialogue frames; keep at least one frame"
        );

        let mut next_captions = Vec::with_capacity(self.captions.len());
        let mut surviving_caption_origins = Vec::with_capacity(self.captions.len());
        let mut captions_removed = 0usize;
        for (orig_idx, cap) in self.captions.iter().enumerate() {
            let new_at = map_frame(cap.at, &cuts);
            let new_end = map_frame(cap.end(), &cuts);
            if new_end > new_at {
                next_captions.push(Caption {
                    at: new_at,
                    length: new_end - new_at,
                    text: cap.text.clone(),
                });
                surviving_caption_origins.push(orig_idx);
            } else {
                captions_removed += 1;
            }
        }
        draft.captions = next_captions;

        // Trim continuous background music beds to the new synchronized end
        // and collect any ducked clips to re-align against post-cut dialogue.
        let mut to_reduck: Vec<(usize, u32, f32)> = Vec::new();
        if !ripple_music {
            for (lane, track) in self.tracks.iter().enumerate() {
                if sync_lanes.contains(&lane) {
                    continue;
                }
                let mut next_track = Vec::new();
                for (orig_idx, clip) in track.iter().enumerate() {
                    let target_end = if old_sync_end > new_sync_end {
                        if clip.end() > old_sync_end {
                            new_sync_end.saturating_add(clip.end() - old_sync_end)
                        } else {
                            new_sync_end
                        }
                    } else {
                        clip.end()
                    };
                    if clip.at >= target_end {
                        continue;
                    }
                    let mut kept = clip.clone();
                    if kept.end() > target_end {
                        kept.length = target_end - kept.at;
                    }
                    if !kept.envelope.is_empty() {
                        let min_gain = kept.envelope.iter().map(|p| p.gain).fold(1.0_f32, f32::min);
                        let db = if min_gain < 0.98 {
                            (-20.0 * min_gain.max(1e-4).log10())
                                .clamp(MIN_REDUCTION_DB, MAX_REDUCTION_DB)
                        } else {
                            DEFAULT_REDUCTION_DB
                        };
                        to_reduck.push((lane, kept.at, db));
                    }
                    next_track.push(kept);
                    surviving_clip_origins[lane].push(orig_idx);
                }
                draft.tracks[lane] = next_track;
            }
        }

        // Re-duck retained music clips against the new synchronized dialogue positions.
        for (lane, clip_at, db) in to_reduck {
            if duck_project_clip(&mut draft, lane, clip_at, db).is_err()
                && !draft.has_missing_media()
                && let Some(c) = draft.tracks[lane].iter_mut().find(|c| c.at == clip_at)
            {
                c.envelope.clear();
            }
        }

        draft.validate()?;
        let frames_after = draft.info().frames;
        let frames_removed = frames_before.saturating_sub(frames_after);
        let ranges = build_range_infos(&cuts, fps);
        let duration_removed_sec = frames_to_sec(frames_removed, fps);
        *self = draft;
        Ok(CutReport {
            ranges,
            frames_before,
            frames_after,
            frames_removed,
            duration_removed_sec,
            captions_removed,
            surviving_clip_origins,
            surviving_caption_origins,
        })
    }

    pub fn cut_caption_index(&mut self, index: usize, ripple_music: bool) -> Result<CutReport> {
        self.cut_caption_indices(&[index], ripple_music)
    }

    pub fn cut_caption_indices(
        &mut self,
        indices: &[usize],
        ripple_music: bool,
    ) -> Result<CutReport> {
        ensure!(!indices.is_empty(), "No caption indices specified");
        let mut ranges = Vec::with_capacity(indices.len());
        for &idx in indices {
            let cap = self
                .captions
                .get(idx)
                .with_context(|| format!("Caption index {} out of range", idx + 1))?;
            ranges.push((cap.at, cap.end()));
        }
        self.cut_ranges(&ranges, ripple_music)
    }

    pub fn cut_caption_at(&mut self, frame: u32, ripple_music: bool) -> Result<CutReport> {
        let (index, _) = self
            .active_caption(frame)
            .context("No caption at playhead")?;
        self.cut_caption_index(index, ripple_music)
    }

    /// Analyze dialogue / synchronized tracks (excluding background music beds
    /// unless a specific track is requested) and return silent pause ranges.
    pub fn detect_silence(&self, opts: &SilenceOptions) -> Result<Vec<CutRangeInfo>> {
        opts.validate(self.tracks.len())?;
        self.validate()?;
        let info = self.info();
        let fps = info.fps();

        let analysis_tracks: Vec<Vec<Clip>> = if let Some(lane) = opts.lane {
            let chosen: Vec<Clip> = self.tracks[lane]
                .iter()
                .filter(|c| !c.muted && c.gain > 0.0)
                .cloned()
                .map(|mut c| {
                    c.envelope.clear();
                    c
                })
                .collect();
            ensure!(
                !chosen.is_empty(),
                "No active audio clips on track {}",
                lane + 1
            );
            vec![chosen]
        } else {
            let sync = synchronized_lanes(self, opts.ripple_music);
            let mut tracks = Vec::new();
            for (lane, track) in self.tracks.iter().enumerate() {
                if !sync.contains(&lane) {
                    continue;
                }
                let active: Vec<Clip> = track
                    .iter()
                    .filter(|c| !c.muted && c.gain > 0.0)
                    .cloned()
                    .map(|mut c| {
                        c.envelope.clear();
                        c
                    })
                    .collect();
                if !active.is_empty() {
                    tracks.push(active);
                }
            }
            ensure!(
                !tracks.is_empty(),
                "No active dialogue or video audio clips to analyze for silence"
            );
            tracks
        };

        for c in analysis_tracks.iter().flatten() {
            ensure!(c.path.is_file(), "Missing media: {}", c.path.display());
        }
        let sync_end = analysis_tracks
            .iter()
            .flatten()
            .map(Clip::end)
            .max()
            .unwrap_or(0);
        ensure!(sync_end > 0, "Empty dialogue timeline");

        let mut analysis_project = self.clone();
        analysis_project.tracks = analysis_tracks;
        analysis_project.captions.clear();
        let mix = TimelineMix::open(&analysis_project, ANALYSIS_RATE)?;
        ensure!(
            !mix.is_silent(),
            "No audible dialogue audio to analyze for silence"
        );

        let mut frame_rms = Vec::with_capacity(sync_end as usize);
        let mut block = Vec::new();
        for f in 0..sync_end {
            let s0 = sample_at(f, info, ANALYSIS_RATE);
            let s1 = sample_at(f + 1, info, ANALYSIS_RATE).max(s0.saturating_add(1));
            let frames = s1 - s0;
            block.resize(frames * 2, 0.0);
            mix.render(s0, &mut block);
            let mut sum_sq = 0.0_f64;
            for pair in block.chunks_exact(2) {
                let l = f64::from(pair[0]);
                let r = f64::from(pair[1]);
                sum_sq += 0.5 * (l * l + r * r);
            }
            frame_rms.push((sum_sq / frames as f64).sqrt() as f32);
        }

        let speech = match opts.threshold_db {
            Some(db) => detect_speech_with_threshold(&frame_rms, fps, db),
            None => detect_speech_from_rms(&frame_rms, fps),
        };
        if speech.is_empty() {
            return Ok(Vec::new());
        }

        let min_frames = (opts.min_silence_sec * fps).round().max(1.0) as u32;
        let pad_frames = (opts.padding_sec * fps).round().max(0.0) as u32;
        let mut raw_cuts = Vec::new();
        let mut cursor = 0u32;
        for (sp_start, sp_end) in speech {
            if sp_start > cursor && sp_start - cursor >= min_frames {
                let cut_s = if cursor == 0 {
                    0
                } else {
                    cursor.saturating_add(pad_frames)
                };
                let cut_e = if sp_start >= sync_end {
                    sync_end
                } else {
                    sp_start.saturating_sub(pad_frames)
                };
                if cut_e > cut_s {
                    raw_cuts.push((cut_s, cut_e));
                }
            }
            cursor = cursor.max(sp_end);
        }
        if sync_end > cursor && sync_end - cursor >= min_frames {
            let cut_s = cursor.saturating_add(pad_frames);
            if sync_end > cut_s {
                raw_cuts.push((cut_s, sync_end));
            }
        }
        if raw_cuts.is_empty() || raw_cuts == [(0, sync_end)] {
            return Ok(Vec::new());
        }
        Ok(build_range_infos(&raw_cuts, fps))
    }

    /// Detect and ripple-cut silent pauses in a single transactional step.
    /// Returns a zero-change report when no silent pauses match `opts`.
    pub fn strip_silence(&mut self, opts: &SilenceOptions) -> Result<CutReport> {
        let detected = self.detect_silence(opts)?;
        if detected.is_empty() {
            return Ok(identity_report(self));
        }
        let pairs: Vec<(u32, u32)> = detected
            .iter()
            .map(|r| (r.start_frame, r.end_frame))
            .collect();
        self.cut_ranges(&pairs, opts.ripple_music)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::timeline::GainPoint;

    fn video_clip(at: u32, source: u32, length: u32, gain: f32) -> Clip {
        Clip {
            path: "video.mp4".into(),
            at,
            source,
            length,
            gain,
            muted: false,
            opacity: 1.0,
            rect: [0.0, 0.0, 1.0, 1.0],
            turn: 0,
            audio_only: false,
            dialogue: false,
            envelope: Vec::new(),
        }
    }

    fn audio_clip(path: &str, at: u32, source: u32, length: u32, dialogue: bool) -> Clip {
        Clip {
            path: path.into(),
            at,
            source,
            length,
            gain: 0.5,
            muted: false,
            opacity: 0.0,
            rect: [0.0, 0.0, 1.0, 1.0],
            turn: 0,
            audio_only: true,
            dialogue,
            envelope: Vec::new(),
        }
    }

    fn project_with(tracks: Vec<Vec<Clip>>, captions: Vec<Caption>) -> Project {
        Project {
            version: 1,
            size: [640, 360],
            rate: [30, 1],
            tracks,
            captions,
            hide_captions: false,
        }
    }

    fn write_burst_wav(
        path: &std::path::Path,
        rate: u32,
        bursts_sec: &[(f64, f64)],
        total_sec: f64,
    ) -> Result<()> {
        let frames = (total_sec * f64::from(rate)).round() as usize;
        let data_bytes = (frames * 4) as u32;
        let mut buf = Vec::with_capacity(44 + data_bytes as usize);
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&(36 + data_bytes).to_le_bytes());
        buf.extend_from_slice(b"WAVEfmt ");
        buf.extend_from_slice(&16u32.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&2u16.to_le_bytes());
        buf.extend_from_slice(&rate.to_le_bytes());
        buf.extend_from_slice(&(rate * 4).to_le_bytes());
        buf.extend_from_slice(&4u16.to_le_bytes());
        buf.extend_from_slice(&16u16.to_le_bytes());
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&data_bytes.to_le_bytes());
        for i in 0..frames {
            let t = i as f64 / f64::from(rate);
            let active = bursts_sec.iter().any(|&(a, b)| t >= a && t < b);
            let sample = if active {
                (2.0 * std::f64::consts::PI * 300.0 * t).sin() * 0.45
            } else {
                0.0
            };
            let q = (sample.clamp(-1.0, 1.0) * 32767.0).round() as i16;
            buf.extend_from_slice(&q.to_le_bytes());
            buf.extend_from_slice(&q.to_le_bytes());
        }
        std::fs::write(path, buf)?;
        Ok(())
    }

    #[test]
    fn normalize_and_map_frame_merge_overlaps_and_invert_cleanly() -> Result<()> {
        let merged = normalize_ranges(&[(60, 90), (20, 40), (35, 50), (90, 100)], 120)?;
        assert_eq!(merged, vec![(20, 50), (60, 100)]);
        assert_eq!(map_frame(0, &merged), 0);
        assert_eq!(map_frame(20, &merged), 20);
        assert_eq!(map_frame(35, &merged), 20);
        assert_eq!(map_frame(50, &merged), 20);
        assert_eq!(map_frame(55, &merged), 25);
        assert_eq!(map_frame(60, &merged), 30);
        assert_eq!(map_frame(100, &merged), 30);
        assert_eq!(map_frame(115, &merged), 45);
        assert_eq!(unmap_frame(45, &merged), 115);
        assert_eq!(unmap_frame(25, &merged), 55);
        assert!(normalize_ranges(&[], 100).is_err());
        assert!(normalize_ranges(&[(50, 50)], 100).is_err());
        assert!(normalize_ranges(&[(100, 110)], 100).is_err());
        Ok(())
    }

    #[test]
    fn cut_ranges_ripples_video_dialogue_detached_and_keeps_music_continuous() -> Result<()> {
        let mut music = audio_clip("missing_music.wav", 0, 0, 180, false);
        music.envelope = vec![
            GainPoint {
                source: 0,
                gain: 0.5,
            },
            GainPoint {
                source: 170,
                gain: 1.0,
            },
        ];
        let detached = audio_clip("video.mp4", 0, 0, 180, false);
        let iso = audio_clip("dialogue.wav", 0, 0, 180, true);
        let captions = vec![
            Caption {
                at: 0,
                length: 30,
                text: "First".into(),
            },
            Caption {
                at: 30,
                length: 30,
                text: "Drop me".into(),
            },
            Caption {
                at: 60,
                length: 35,
                text: "After".into(),
            },
            Caption {
                at: 100,
                length: 30,
                text: "Tail".into(),
            },
        ];
        let mut p = project_with(
            vec![
                vec![video_clip(0, 0, 180, 0.0)],
                vec![detached],
                vec![iso],
                vec![music],
            ],
            captions,
        );

        let before = p.clone();
        assert!(p.cut_ranges(&[(0, 180)], false).is_err());
        assert_eq!(p, before);

        let report = p.cut_caption_index(1, false)?;
        assert_eq!(report.frames_before, 180);
        assert_eq!(report.frames_after, 150);
        assert_eq!(report.frames_removed, 30);
        assert_eq!(report.captions_removed, 1);

        // Video, detached, and dialogue tracks all split cleanly into [0, 30) and [30, 150).
        for lane in 0..3 {
            assert_eq!(p.tracks[lane].len(), 2);
            assert_eq!(
                (
                    p.tracks[lane][0].at,
                    p.tracks[lane][0].source,
                    p.tracks[lane][0].length
                ),
                (0, 0, 30)
            );
            assert_eq!(
                (
                    p.tracks[lane][1].at,
                    p.tracks[lane][1].source,
                    p.tracks[lane][1].length
                ),
                (30, 60, 120)
            );
            assert_eq!(report.surviving_clip_origins[lane], vec![0, 0]);
        }
        // Music track stays one continuous clip trimmed to 150 frames.
        assert_eq!(p.tracks[3].len(), 1);
        assert_eq!(
            (
                p.tracks[3][0].at,
                p.tracks[3][0].source,
                p.tracks[3][0].length
            ),
            (0, 0, 150)
        );
        assert_eq!(report.surviving_clip_origins[3], vec![0]);

        // Captions: cue 1 removed, cue 2 shifted from [60, 95) -> [30, 65), cue 3 shifted to [70, 100).
        assert_eq!(p.captions.len(), 3);
        assert_eq!(report.surviving_caption_origins, vec![0, 2, 3]);
        assert_eq!((p.captions[0].at, p.captions[0].length), (0, 30));
        assert_eq!((p.captions[1].at, p.captions[1].length), (30, 35));
        assert_eq!((p.captions[2].at, p.captions[2].length), (70, 30));

        // Internal cut across a spanning caption shrinks it cleanly.
        let report2 = p.cut_ranges(&[(40, 50)], false)?;
        assert_eq!(report2.frames_after, 140);
        assert_eq!((p.captions[1].at, p.captions[1].length), (30, 25));
        // Partial overlap at the start of a caption trims its leading frames.
        let report3 = p.cut_ranges(&[(20, 35)], false)?;
        assert_eq!(report3.frames_after, 125);
        assert_eq!((p.captions[0].at, p.captions[0].length), (0, 20));
        assert_eq!((p.captions[1].at, p.captions[1].length), (20, 20));
        Ok(())
    }

    #[test]
    fn strip_silence_ignores_music_bed_reducks_and_handles_noise_floor() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let voice = dir.path().join("voice.wav");
        let music = dir.path().join("music.wav");
        let quiet = dir.path().join("quiet.wav");
        // 6s audio: speech [0.5, 1.5) and [3.0, 4.5), silent pauses at [0, 0.5), [1.5, 3.0), [4.5, 6.0).
        write_burst_wav(&voice, 48_000, &[(0.5, 1.5), (3.0, 4.5)], 6.0)?;
        // Continuous loud music bed must NOT hide pauses in dialogue!
        write_burst_wav(&music, 48_000, &[(0.0, 6.0)], 6.0)?;
        write_burst_wav(&quiet, 48_000, &[], 3.0)?;

        let mut p = project_with(
            vec![
                vec![audio_clip(voice.to_str().unwrap(), 0, 0, 180, true)],
                vec![audio_clip(music.to_str().unwrap(), 0, 0, 180, false)],
            ],
            vec![
                Caption {
                    at: 15,
                    length: 30,
                    text: "One".into(),
                },
                Caption {
                    at: 90,
                    length: 45,
                    text: "Two".into(),
                },
            ],
        );
        // Duck the music track against pre-cut speech.
        p.duck_clip(1, 0, DEFAULT_REDUCTION_DB)?;
        let orig_env_len = p.tracks[1][0].envelope.len();
        assert!(orig_env_len >= 4);

        let opts = SilenceOptions {
            min_silence_sec: 0.5,
            padding_sec: 0.12,
            threshold_db: None,
            lane: None,
            ripple_music: false,
        };
        let detected = p.detect_silence(&opts)?;
        assert_eq!(
            detected.len(),
            3,
            "expected leading, middle, and trailing pauses: {detected:?}"
        );
        // Middle pause is around [45, 90); padding 0.12s = 4 frames leaves ~[49, 86).
        assert!(detected[1].start_frame > 45 && detected[1].end_frame < 90);

        let report = p.strip_silence(&opts)?;
        assert!(report.frames_removed >= 60);
        assert_eq!(report.frames_after, p.info().frames);
        // Music track stayed 1 continuous clip trimmed to the new duration and re-ducked!
        assert_eq!(p.tracks[1].len(), 1);
        assert_eq!(p.tracks[1][0].length, report.frames_after);
        assert!(p.tracks[1][0].is_ducked());
        // Captions stay aligned with the surviving dialogue bursts.
        assert_eq!(p.captions.len(), 2);
        assert!(p.captions[0].at < p.captions[1].at);
        assert!(p.captions[1].end() <= report.frames_after);

        // Pure silence returns empty cut list without failing or deleting all frames.
        let mut quiet_proj = project_with(
            vec![vec![audio_clip(quiet.to_str().unwrap(), 0, 0, 90, true)]],
            Vec::new(),
        );
        assert!(quiet_proj.detect_silence(&opts)?.is_empty());

        // Low-level noise floor returns empty cuts safely.
        write_burst_wav(&quiet, 48_000, &[], 2.0)?;
        let noise_bytes = {
            let frames = 2 * 48_000usize;
            let data_bytes = (frames * 4) as u32;
            let mut buf = Vec::with_capacity(44 + data_bytes as usize);
            buf.extend_from_slice(b"RIFF");
            buf.extend_from_slice(&(36 + data_bytes).to_le_bytes());
            buf.extend_from_slice(b"WAVEfmt ");
            buf.extend_from_slice(&16u32.to_le_bytes());
            buf.extend_from_slice(&1u16.to_le_bytes());
            buf.extend_from_slice(&2u16.to_le_bytes());
            buf.extend_from_slice(&48_000u32.to_le_bytes());
            buf.extend_from_slice(&(48_000u32 * 4).to_le_bytes());
            buf.extend_from_slice(&4u16.to_le_bytes());
            buf.extend_from_slice(&16u16.to_le_bytes());
            buf.extend_from_slice(b"data");
            buf.extend_from_slice(&data_bytes.to_le_bytes());
            for i in 0..frames {
                let s = ((i as f64) * 0.01).sin() * 0.002;
                let q = (s * 32767.0).round() as i16;
                buf.extend_from_slice(&q.to_le_bytes());
                buf.extend_from_slice(&q.to_le_bytes());
            }
            buf
        };
        std::fs::write(&quiet, noise_bytes)?;
        quiet_proj.tracks[0][0].length = 60;
        let report_quiet = quiet_proj.strip_silence(&opts)?;
        assert!(report_quiet.ranges.is_empty());
        assert_eq!(report_quiet.frames_removed, 0);
        assert_eq!(quiet_proj.info().frames, 60);
        Ok(())
    }
}
