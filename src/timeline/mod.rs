//! Frame-based editing. A lane holds disjoint clips. Higher lanes draw last.
use crate::decode::{Decoder, Info};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    path::{Component, Path, PathBuf},
};

#[derive(Clone, Debug, PartialEq)]
pub struct Recovered {
    pub project: Project,
    pub lane: usize,
    pub frame: u32,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Autosave {
    version: u32,
    base: Project,
    project: Project,
    #[serde(default)]
    lane: usize,
    #[serde(default)]
    frame: u32,
}

fn resolve_clip_path(base_dir: &Path, raw: &Path) -> Result<PathBuf> {
    let joined = base_dir.join(raw);
    if joined.is_file() {
        return Ok(joined.canonicalize()?);
    }
    let mut normalized = PathBuf::new();
    for comp in joined.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    Ok(normalized)
}

pub const MAX_TRACKS: usize = 16;
pub const MAX_ENVELOPE_POINTS: usize = 16_384;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct GainPoint {
    /// Frame index in the clip's source media timeline.
    pub source: u32,
    /// Linear gain multiplier in 0.0..=1.0 applied on top of `Clip::gain`.
    pub gain: f32,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Clip {
    pub path: PathBuf,
    pub at: u32,
    pub source: u32,
    pub length: u32,
    pub gain: f32,
    #[serde(default)]
    pub muted: bool,
    pub opacity: f32,
    /// Normalized left, top, width and height within the output canvas.
    pub rect: [f32; 4],
    /// Clockwise quarter-turns (0..4) for video clips. Always 0 for audio-only clips.
    #[serde(default)]
    pub turn: u8,
    pub audio_only: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dialogue: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub envelope: Vec<GainPoint>,
}

impl Clip {
    pub fn end(&self) -> u32 {
        self.at.saturating_add(self.length)
    }
    pub fn contains(&self, frame: u32) -> bool {
        self.at <= frame && frame < self.end()
    }
    pub fn source_frame(&self, frame: u32) -> u32 {
        self.source + (frame - self.at)
    }
    pub fn is_ducked(&self) -> bool {
        !self.envelope.is_empty()
    }
    pub fn envelope_at_source(&self, source_frame: f64) -> f32 {
        if self.envelope.is_empty() {
            return 1.0;
        }
        if source_frame <= f64::from(self.envelope[0].source) {
            return self.envelope[0].gain;
        }
        let last = *self.envelope.last().unwrap();
        if source_frame >= f64::from(last.source) {
            return last.gain;
        }
        let hi = self
            .envelope
            .partition_point(|p| f64::from(p.source) <= source_frame);
        let a = self.envelope[hi - 1];
        let b = self.envelope[hi];
        let t = (source_frame - f64::from(a.source)) / f64::from(b.source - a.source);
        (f64::from(a.gain) + (f64::from(b.gain) - f64::from(a.gain)) * t).clamp(0.0, 1.0) as f32
    }
    pub fn envelope_at_frame(&self, frame: u32) -> f32 {
        let clamped = frame.clamp(self.at, self.end());
        self.envelope_at_source(f64::from(self.source.saturating_add(clamped - self.at)))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Project {
    version: u32,
    pub size: [u32; 2],
    pub rate: [i32; 2],
    pub tracks: Vec<Vec<Clip>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub captions: Vec<Caption>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hide_captions: bool,
}

#[derive(Clone, Debug)]
pub enum Edit {
    ToggleMute,
    Split,
    Join,
    Remove,
    /// Remove the clip and advance later clips on this track by its duration.
    RippleDelete,
    Move {
        lane: usize,
        at: u32,
    },
    Trim {
        skip: u32,
        length: u32,
    },
    Levels {
        opacity: f32,
        gain: f32,
    },
    /// Rotate a video clip 90 degrees clockwise.
    Rotate,
    /// Remove any gain envelope from the selected clip.
    ClearEnvelope,
    /// Set or insert a gain envelope keypoint at a timeline frame.
    SetEnvelopePoint {
        at: u32,
        gain: f32,
    },
    /// Nudge the gain envelope keypoint at a timeline frame by delta.
    NudgeEnvelopePoint {
        at: u32,
        delta: f32,
    },
}

pub fn media_frames_at_rate(media: Info, project_rate: [i32; 2]) -> u32 {
    if i64::from(media.rate[0]) * i64::from(project_rate[1])
        == i64::from(project_rate[0]) * i64::from(media.rate[1])
    {
        return media.frames;
    }
    let den = media.rate[0] as u128 * project_rate[1] as u128;
    let num = u128::from(media.frames) * media.rate[1] as u128 * project_rate[0] as u128;
    ((num + den / 2) / den).clamp(1, u32::MAX as u128) as u32
}

pub fn map_frame_to_media(project_source_frame: u32, project_rate: [i32; 2], media: Info) -> u32 {
    if i64::from(media.rate[0]) * i64::from(project_rate[1])
        == i64::from(project_rate[0]) * i64::from(media.rate[1])
    {
        return project_source_frame.min(media.frames.saturating_sub(1));
    }
    let den = project_rate[0] as u128 * media.rate[1] as u128;
    let num = u128::from(project_source_frame) * project_rate[1] as u128 * media.rate[0] as u128;
    ((num / den).min(u128::from(media.frames.saturating_sub(1)))) as u32
}

impl Project {
    pub fn info(&self) -> Info {
        Info {
            width: self.size[0],
            height: self.size[1],
            rate: self.rate,
            frames: self
                .tracks
                .iter()
                .flatten()
                .map(Clip::end)
                .max()
                .unwrap_or(0),
            rotation: 0,
            full_range: false,
            matrix: crate::decode::ColorMatrix::Bt709,
        }
    }
    pub fn active(&self, lane: usize, frame: u32) -> Option<&Clip> {
        let clips = self.tracks.get(lane)?;
        let past = clips.partition_point(|c| c.at <= frame);
        clips
            .get(past.checked_sub(1)?)
            .filter(|c| c.contains(frame))
    }
    pub fn from_video(path: &Path) -> Result<Self> {
        let path = path.canonicalize()?;
        let info = Decoder::open(&path)?.info();
        let clip = Clip {
            path,
            at: 0,
            source: 0,
            length: info.frames,
            gain: 1.,
            opacity: 1.,
            rect: [0., 0., 1., 1.],
            turn: 0,
            muted: false,
            audio_only: false,
            dialogue: false,
            envelope: Vec::new(),
        };
        Ok(Self {
            version: 1,
            size: info.size(0),
            rate: info.rate,
            tracks: vec![vec![clip]],
            captions: Vec::new(),
            hide_captions: false,
        })
    }
    fn grid(count: usize) -> (usize, usize) {
        let cols = if count == 8 {
            4
        } else {
            (count as f32).sqrt().ceil() as usize
        };
        (cols, count.div_ceil(cols))
    }
    pub fn grid_rect(count: usize, i: usize) -> [f32; 4] {
        let (cols, rows) = Self::grid(count);
        [
            (i % cols) as f32 / cols as f32,
            (i / cols) as f32 / rows as f32,
            1. / cols as f32,
            1. / rows as f32,
        ]
    }
    /// Time-shift each independent track. In stack mode, source-over with
    /// opacity 1/n gives each of the first n clips equal weight.
    pub fn demo(path: &Path, count: usize, length: u32, grid: bool) -> Result<Self> {
        ensure!(
            (1..=MAX_TRACKS).contains(&count),
            "Invalid number of tracks"
        );
        let mut p = Self::from_video(path)?;
        let template = p.tracks[0][0].clone();
        ensure!(
            length > 0 && template.length >= length && template.length - length >= count as u32 - 1,
            "Source too short for distinct offsets"
        );
        if grid {
            let (cols, rows) = Self::grid(count);
            p.size[0] = (p.size[0] * cols as u32 / rows as u32) & !1;
        }
        p.tracks = (0..count)
            .map(|i| {
                let mut c = template.clone();
                c.length = length;
                c.source = (i as u64 * u64::from(template.length - length)
                    / (count - 1).max(1) as u64) as u32;
                c.gain = 1. / count as f32;
                if grid {
                    c.rect = Self::grid_rect(count, i);
                } else {
                    c.opacity = 1. / (i + 1) as f32;
                }
                vec![c]
            })
            .collect();
        p.validate()?;
        Ok(p)
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            self.version == 1
                && self
                    .size
                    .iter()
                    .all(|n| (2..=8192).contains(n) && n % 2 == 0)
                && self.rate.iter().all(|&n| n > 0)
                && (1.0..=240.).contains(&self.info().fps()),
            "Unsupported canvas, frame rate or version"
        );
        ensure!(
            (1..=MAX_TRACKS).contains(&self.tracks.len()) && self.info().frames > 0,
            "Expected 1 to 16 lanes and at least one clip"
        );
        for clips in &self.tracks {
            let mut next = 0;
            for c in clips {
                ensure!(
                    c.length > 0
                        && c.at.checked_add(c.length).is_some()
                        && c.source.checked_add(c.length).is_some(),
                    "Invalid frame range"
                );
                ensure!(
                    c.at >= next,
                    "Clips overlap or are out of order in one lane"
                );
                next = c.end();
                let [x, y, w, h] = c.rect;
                ensure!(
                    x >= 0.
                        && y >= 0.
                        && w > 0.
                        && h > 0.
                        && x + w <= 1.000001
                        && y + h <= 1.000001
                        && c.turn < 4
                        && (!c.audio_only || c.turn == 0)
                        && (!c.dialogue || c.audio_only)
                        && (0.0..=1.).contains(&c.gain)
                        && (0.0..=1.).contains(&c.opacity),
                    "Invalid placement, rotation or levels"
                );
                ensure!(
                    c.envelope.len() <= MAX_ENVELOPE_POINTS
                        && c.envelope
                            .iter()
                            .all(|pt| pt.gain.is_finite() && (0.0..=1.0).contains(&pt.gain))
                        && c.envelope.windows(2).all(|w| w[0].source < w[1].source),
                    "Invalid gain envelope"
                );
            }
        }
        let mut next_caption = 0u32;
        for cap in &self.captions {
            ensure!(
                cap.length > 0 && cap.at.checked_add(cap.length).is_some(),
                "Invalid caption frame range"
            );
            ensure!(
                cap.at >= next_caption,
                "Captions overlap or are out of order"
            );
            srt::validate_text(&cap.text)?;
            next_caption = cap.end();
        }
        Ok(())
    }

    pub fn active_caption(&self, frame: u32) -> Option<(usize, &Caption)> {
        let past = self.captions.partition_point(|c| c.at <= frame);
        let index = past.checked_sub(1)?;
        let cap = self.captions.get(index)?;
        cap.contains(frame).then_some((index, cap))
    }

    pub fn visible_caption(&self, frame: u32) -> Option<&str> {
        if self.hide_captions {
            return None;
        }
        self.active_caption(frame).map(|(_, cap)| cap.text.as_str())
    }

    pub fn next_caption_slot(&self, frame: u32) -> Option<(u32, u32)> {
        if self.active_caption(frame).is_some() {
            return None;
        }
        let default_len = (2.0 * self.info().fps()).round().max(1.0) as u32;
        let next_start = self.captions.iter().find(|c| c.at > frame).map(|c| c.at);
        let max_by_next = next_start.map(|s| s.saturating_sub(frame));
        let total = self.info().frames;
        let max_by_end = (frame < total).then(|| total - frame);
        let len = match (max_by_next, max_by_end) {
            (Some(n), Some(e)) => default_len.min(n).min(e),
            (Some(n), None) => default_len.min(n),
            (None, Some(e)) => default_len.min(e),
            (None, None) => default_len,
        };
        (len > 0 && frame.checked_add(len).is_some()).then_some((frame, len))
    }

    pub fn add_caption(&mut self, at: u32, length: u32, text: &str) -> Result<usize> {
        let normalized = srt::normalize_text(text);
        srt::validate_text(&normalized)?;
        ensure!(
            length > 0 && at.checked_add(length).is_some(),
            "Invalid caption frame range"
        );
        let mut draft = self.clone();
        let index = draft.captions.partition_point(|c| c.at < at);
        draft.captions.insert(
            index,
            Caption {
                at,
                length,
                text: normalized,
            },
        );
        draft.validate()?;
        *self = draft;
        Ok(index)
    }

    pub fn edit_caption_at(&mut self, frame: u32, text: &str) -> Result<usize> {
        let (index, _) = self
            .active_caption(frame)
            .context("No caption at playhead")?;
        self.set_caption_text(index, text)?;
        Ok(index)
    }

    pub fn set_caption_text(&mut self, index: usize, text: &str) -> Result<()> {
        let normalized = srt::normalize_text(text);
        srt::validate_text(&normalized)?;
        let mut draft = self.clone();
        let cap = draft
            .captions
            .get_mut(index)
            .context("Caption index out of range")?;
        cap.text = normalized;
        draft.validate()?;
        *self = draft;
        Ok(())
    }

    pub fn retime_caption_at(&mut self, frame: u32, new_at: u32, new_length: u32) -> Result<usize> {
        let (index, _) = self
            .active_caption(frame)
            .context("No caption at playhead")?;
        ensure!(
            new_length > 0 && new_at.checked_add(new_length).is_some(),
            "Invalid caption frame range"
        );
        let mut draft = self.clone();
        let mut cap = draft.captions.remove(index);
        cap.at = new_at;
        cap.length = new_length;
        let dest = draft.captions.partition_point(|c| c.at < cap.at);
        draft.captions.insert(dest, cap);
        draft.validate()?;
        *self = draft;
        Ok(dest)
    }

    pub fn remove_caption_index(&mut self, index: usize) -> Result<Caption> {
        ensure!(index < self.captions.len(), "Caption index out of range");
        let mut draft = self.clone();
        let removed = draft.captions.remove(index);
        draft.validate()?;
        *self = draft;
        Ok(removed)
    }

    pub fn remove_caption_at(&mut self, frame: u32) -> Result<Caption> {
        let (index, _) = self
            .active_caption(frame)
            .context("No caption at playhead")?;
        self.remove_caption_index(index)
    }

    pub fn clear_captions(&mut self) {
        self.captions.clear();
    }

    pub fn apply_transcribed_captions(&mut self, captions: Vec<Caption>) -> Result<usize> {
        let count = captions.len();
        if count == 0 {
            return Ok(0);
        }
        let mut draft = self.clone();
        draft.captions = captions;
        draft.hide_captions = false;
        draft.validate()?;
        *self = draft;
        Ok(count)
    }

    pub fn import_srt(&mut self, path: &Path) -> Result<usize> {
        let imported = srt::read_srt(path, self.rate)?;
        let count = imported.len();
        let mut draft = self.clone();
        draft.captions = imported;
        draft.hide_captions = false;
        draft.validate()?;
        *self = draft;
        Ok(count)
    }

    pub fn export_srt(&self, path: &Path, replace: bool) -> Result<usize> {
        ensure!(!self.captions.is_empty(), "No captions to export");
        srt::write_srt(path, &self.captions, self.rate, replace)?;
        Ok(self.captions.len())
    }

    pub fn check_media(&self) -> Result<()> {
        self.validate_media(false)
    }

    pub fn check_present_media(&self) -> Result<()> {
        self.validate_media(true)
    }

    fn validate_media(&self, allow_missing: bool) -> Result<()> {
        self.validate()?;
        let mut known = HashMap::new();
        for c in self.tracks.iter().flatten() {
            if !c.path.is_file() {
                ensure!(allow_missing, "Missing media: {}", c.path.display());
                continue;
            }
            if c.audio_only {
                continue;
            }
            if !known.contains_key(&c.path) {
                known.insert(c.path.clone(), Decoder::open(&c.path)?.info());
            }
            let info = known[&c.path];
            ensure!(
                c.source + c.length <= media_frames_at_rate(info, self.rate),
                "Clip exceeds video length"
            );
        }
        Ok(())
    }

    pub fn missing_media(&self) -> Vec<PathBuf> {
        let mut seen = HashSet::new();
        let mut missing = Vec::new();
        for c in self.tracks.iter().flatten() {
            if !c.path.is_file() && seen.insert(c.path.clone()) {
                missing.push(c.path.clone());
            }
        }
        missing
    }

    pub fn has_missing_media(&self) -> bool {
        self.tracks.iter().flatten().any(|c| !c.path.is_file())
    }

    pub(crate) fn verify_clip_media(&self, clip: &Clip) -> Result<()> {
        ensure!(
            clip.path.is_file(),
            "Missing media: {}",
            clip.path.display()
        );
        if !clip.audio_only {
            let info = Decoder::open(&clip.path)?.info();
            ensure!(
                clip.source + clip.length <= media_frames_at_rate(info, self.rate),
                "Clip exceeds video length"
            );
        } else {
            let probe = Self {
                version: 1,
                size: self.size,
                rate: self.rate,
                tracks: vec![vec![Clip {
                    muted: false,
                    gain: 1.,
                    envelope: Vec::new(),
                    ..clip.clone()
                }]],
                captions: Vec::new(),
                hide_captions: false,
            };
            crate::audio::timeline::TimelineMix::open(&probe, crate::audio::EXPORT_RATE)?;
        }
        Ok(())
    }

    pub fn relink_path(&mut self, old_path: &Path, replacement: &Path) -> Result<usize> {
        ensure!(
            replacement.is_file(),
            "Missing media: {}",
            replacement.display()
        );
        let canonical = replacement.canonicalize()?;
        let mut draft = self.clone();
        let mut replaced = 0usize;
        let mut touched = Vec::new();
        for (ti, track) in draft.tracks.iter_mut().enumerate() {
            for (ci, c) in track.iter_mut().enumerate() {
                if c.path == old_path {
                    c.path = canonical.clone();
                    touched.push((ti, ci));
                    replaced += 1;
                }
            }
        }
        ensure!(replaced > 0, "No clips matched {}", old_path.display());
        for (ti, ci) in touched {
            draft.verify_clip_media(&draft.tracks[ti][ci])?;
        }
        draft.check_present_media()?;
        *self = draft;
        Ok(replaced)
    }

    pub fn relink(&mut self, target: &str, replacement: &Path) -> Result<usize> {
        let mut seen = HashSet::new();
        let mut matched = Vec::new();
        let target_path = Path::new(target);
        for c in self.tracks.iter().flatten() {
            let hit = (target == "--all-missing" && !c.path.is_file())
                || c.path == target_path
                || c.path.file_name().and_then(|s| s.to_str()) == Some(target);
            if hit && seen.insert(c.path.clone()) {
                matched.push(c.path.clone());
            }
        }
        ensure!(!matched.is_empty(), "No clips matched {target}");
        let mut draft = self.clone();
        let mut total = 0usize;
        for old in matched {
            total += draft.relink_path(&old, replacement)?;
        }
        *self = draft;
        Ok(total)
    }

    fn insert(&mut self, lane: usize, c: Clip) -> Result<()> {
        ensure!(lane < MAX_TRACKS, "Lane outside project limit");
        if self.tracks.len() <= lane {
            self.tracks.resize_with(lane + 1, Vec::new);
        }
        let clips = &mut self.tracks[lane];
        clips.insert(clips.partition_point(|other| other.at < c.at), c);
        Ok(())
    }

    pub fn add(&mut self, lane: usize, clip: Clip) -> Result<()> {
        let mut draft = self.clone();
        draft.insert(lane, clip)?;
        draft.check_media()?;
        *self = draft;
        Ok(())
    }

    pub(crate) fn find_detach_lane(&self, lane: usize, at: u32, end: u32) -> Option<usize> {
        ((lane + 1)..self.tracks.len())
            .find(|&t| {
                let track = &self.tracks[t];
                track.iter().all(|other| other.audio_only)
                    && track
                        .iter()
                        .all(|other| other.end() <= at || end <= other.at)
            })
            .or_else(|| (self.tracks.len() < MAX_TRACKS).then_some(self.tracks.len()))
    }

    pub fn can_detach_audio(&self, lane: usize, frame: u32) -> bool {
        self.active(lane, frame).is_some_and(|c| {
            !c.audio_only && c.gain > 0. && self.find_detach_lane(lane, c.at, c.end()).is_some()
        })
    }

    pub fn can_duck(&self, lane: usize, frame: u32) -> bool {
        let Some(clip) = self.active(lane, frame) else {
            return false;
        };
        if !clip.envelope.is_empty() {
            return true;
        }
        if clip.gain <= 0.0 {
            return false;
        }
        let has_other_audio = self.tracks.iter().enumerate().any(|(l, track)| {
            l != lane
                && track
                    .iter()
                    .any(|o| !o.muted && o.gain > 0.0 && o.end() > clip.at && o.at < clip.end())
        });
        let has_caption = self
            .captions
            .iter()
            .any(|cap| cap.end() > clip.at && cap.at < clip.end());
        has_other_audio || has_caption
    }

    pub fn duck_clip(&mut self, lane: usize, frame: u32, reduction_db: f32) -> Result<usize> {
        crate::audio::duck::duck_project_clip(self, lane, frame, reduction_db)
    }

    pub fn can_isolate_dialogue(&self, lane: usize, frame: u32) -> bool {
        let Some(c) = self.active(lane, frame) else {
            return false;
        };
        if c.muted || c.gain <= 0.0 {
            return false;
        }
        if c.audio_only {
            !c.dialogue
        } else {
            self.find_detach_lane(lane, c.at, c.end()).is_some()
        }
    }

    pub fn has_isolated_dialogue(&self, lane: usize, frame: u32) -> bool {
        let Some(c) = self.active(lane, frame) else {
            return false;
        };
        if c.dialogue {
            return true;
        }
        if c.audio_only || c.gain > 0.0 {
            return false;
        }
        self.tracks.iter().enumerate().any(|(l, track)| {
            l > lane
                && track.iter().any(|o| {
                    o.audio_only
                        && o.dialogue
                        && !o.muted
                        && o.gain > 0.0
                        && o.end() > c.at
                        && o.at < c.end()
                })
        })
    }

    pub fn first_isolatable_clip(&self) -> Option<(usize, usize)> {
        self.tracks.iter().enumerate().find_map(|(l, track)| {
            track
                .iter()
                .enumerate()
                .find(|(_, c)| self.can_isolate_dialogue(l, c.at))
                .map(|(idx, _)| (l, idx))
        })
    }

    pub fn validate_isolate_target(&self, lane: usize, frame: u32, commit: bool) -> Result<usize> {
        let track = self.tracks.get(lane).context("Missing lane")?;
        let index = track
            .iter()
            .position(|c| c.contains(frame))
            .context("No clip at playhead")?;
        let clip = &track[index];
        ensure!(!clip.dialogue, "Clip already contains isolated dialogue");
        ensure!(
            !self.has_isolated_dialogue(lane, frame),
            "Clip already has isolated dialogue"
        );
        ensure!(
            !clip.muted && clip.gain > 0.0,
            "Clip is muted or has 0% volume"
        );
        if commit && !clip.audio_only {
            ensure!(
                self.find_detach_lane(lane, clip.at, clip.end()).is_some(),
                "Maximum of 16 tracks reached"
            );
        }
        Ok(index)
    }

    /// Apply an isolated dialogue 48 kHz stereo WAV covering clip `[lane, frame]`.
    /// For video clips, places the dialogue clip on the first non-overlapping audio lane
    /// and zeroes the source video's gain to prevent audio doubling.
    pub fn apply_isolated_dialogue(
        &mut self,
        lane: usize,
        frame: u32,
        wav_path: PathBuf,
        gain_override: Option<f32>,
    ) -> Result<usize> {
        ensure!(wav_path.is_file(), "Missing media: {}", wav_path.display());
        let index = self.validate_isolate_target(lane, frame, true)?;
        let canonical = wav_path.canonicalize()?;
        let mut draft = self.clone();
        let clip = draft.tracks[lane][index].clone();
        let shift_envelope = |env: &[GainPoint], old_source: u32, len: u32| -> Vec<GainPoint> {
            let end_src = old_source.saturating_add(len);
            let mut out = Vec::with_capacity(env.len());
            for pt in env {
                if pt.source >= old_source && pt.source <= end_src {
                    out.push(GainPoint {
                        source: pt.source - old_source,
                        gain: pt.gain,
                    });
                }
            }
            out
        };
        let dest = if clip.audio_only {
            let target = &mut draft.tracks[lane][index];
            let shifted = shift_envelope(&target.envelope, target.source, target.length);
            target.path = canonical;
            target.source = 0;
            target.dialogue = true;
            target.muted = false;
            target.envelope = shifted;
            if let Some(g) = gain_override {
                target.gain = g;
            }
            lane
        } else {
            let dest = draft
                .find_detach_lane(lane, clip.at, clip.end())
                .context("Maximum of 16 tracks reached")?;
            let shifted = shift_envelope(&clip.envelope, clip.source, clip.length);
            let audio_clip = Clip {
                path: canonical,
                at: clip.at,
                source: 0,
                length: clip.length,
                gain: gain_override.unwrap_or(if clip.gain > 0.0 { clip.gain } else { 1.0 }),
                muted: false,
                opacity: 0.0,
                rect: [0.0, 0.0, 1.0, 1.0],
                turn: 0,
                audio_only: true,
                dialogue: true,
                envelope: shifted,
            };
            let video = &mut draft.tracks[lane][index];
            video.gain = 0.0;
            video.muted = false;
            video.envelope.clear();
            draft.insert(dest, audio_clip)?;
            dest
        };
        draft.validate()?;
        let probe_clip = draft
            .active(dest, frame)
            .context("Missing isolated dialogue clip")?;
        let probe = Self {
            version: 1,
            size: draft.size,
            rate: draft.rate,
            tracks: vec![vec![Clip {
                muted: false,
                gain: 1.0,
                envelope: Vec::new(),
                ..probe_clip.clone()
            }]],
            captions: Vec::new(),
            hide_captions: false,
        };
        crate::audio::timeline::TimelineMix::open(&probe, crate::audio::EXPORT_RATE)?;
        crate::audio::timeline::TimelineMix::open(&draft, crate::audio::EXPORT_RATE)?;
        *self = draft;
        Ok(dest)
    }

    /// Build an in-memory project substituting `wav_path` for `[start_frame, end_frame)`
    /// inside `(lane, clip_index)` for 10-second A/B preview playback.
    pub fn preview_isolated_dialogue(
        &self,
        lane: usize,
        clip_index: usize,
        start_frame: u32,
        end_frame: u32,
        wav_path: PathBuf,
    ) -> Result<Self> {
        let mut draft = self.clone();
        let clip = draft
            .tracks
            .get(lane)
            .and_then(|t| t.get(clip_index))
            .context("Selected clip does not exist")?;
        ensure!(
            start_frame >= clip.at && start_frame < end_frame && end_frame <= clip.end(),
            "Preview range outside clip"
        );
        if start_frame > clip.at {
            draft.edit(lane, start_frame, Edit::Split)?;
        }
        let target_end = draft
            .active(lane, start_frame)
            .context("Missing preview segment")?
            .end();
        if end_frame < target_end {
            draft.edit(lane, end_frame, Edit::Split)?;
        }
        draft.apply_isolated_dialogue(lane, start_frame, wav_path, None)?;
        Ok(draft)
    }

    /// Move a video clip's audio to an audio-only lane and silence the source clip.
    pub fn detach_audio(&mut self, lane: usize, frame: u32) -> Result<usize> {
        let mut draft = self.clone();
        let (index, clip) = {
            let track = draft.tracks.get(lane).context("Missing lane")?;
            let index = track
                .iter()
                .position(|c| c.contains(frame))
                .context("No clip at playhead")?;
            (index, track[index].clone())
        };
        ensure!(!clip.audio_only, "Clip is already audio-only");
        ensure!(clip.gain > 0., "Clip has no active audio to detach");
        let dest = draft
            .find_detach_lane(lane, clip.at, clip.end())
            .context("Maximum of 16 tracks reached")?;
        let audio_clip = Clip {
            path: clip.path,
            at: clip.at,
            source: clip.source,
            length: clip.length,
            gain: clip.gain,
            muted: clip.muted,
            opacity: 0.,
            rect: [0., 0., 1., 1.],
            turn: 0,
            audio_only: true,
            dialogue: clip.dialogue,
            envelope: clip.envelope,
        };
        let video = &mut draft.tracks[lane][index];
        video.gain = 0.;
        video.muted = false;
        video.envelope.clear();
        draft.insert(dest, audio_clip)?;
        draft.validate()?;
        *self = draft;
        Ok(dest)
    }

    /// Detach audio after verifying that the media contains samples at this range
    /// and that the resulting project fits within the timeline audio budget.
    pub fn detach_audio_checked(&mut self, lane: usize, frame: u32) -> Result<usize> {
        let mut draft = self.clone();
        let dest = draft.detach_audio(lane, frame)?;
        draft.check_media()?;
        let detached = draft
            .active(dest, frame)
            .context("Missing detached audio clip")?;
        let probe = Self {
            version: 1,
            size: draft.size,
            rate: draft.rate,
            tracks: vec![vec![Clip {
                muted: false,
                gain: 1.,
                envelope: Vec::new(),
                ..detached.clone()
            }]],
            captions: Vec::new(),
            hide_captions: false,
        };
        crate::audio::timeline::TimelineMix::open(&probe, crate::audio::EXPORT_RATE)?;
        crate::audio::timeline::TimelineMix::open(&draft, crate::audio::EXPORT_RATE)?;
        *self = draft;
        Ok(dest)
    }

    /// Apply a single edit transactionally. Invalid edits leave the project unchanged.
    pub fn edit(&mut self, lane: usize, frame: u32, op: Edit) -> Result<()> {
        let mut draft = self.clone();
        let track = draft.tracks.get_mut(lane).context("Missing lane")?;
        let i = track
            .iter()
            .position(|c| c.contains(frame))
            .context("No clip at playhead")?;
        let mut c = track.remove(i);
        match op {
            Edit::Remove => {}
            Edit::RippleDelete => {
                for later in &mut track[i..] {
                    later.at -= c.length;
                }
            }
            Edit::Move { lane, at } => {
                c.at = at;
                draft.insert(lane, c)?;
            }
            Edit::Trim { skip, length } => {
                ensure!(
                    skip < c.length && length <= c.length - skip,
                    "Trim exceeds clip"
                );
                c.at += skip;
                c.source += skip;
                c.length = length;
                track.insert(i, c);
            }
            Edit::Levels { opacity, gain } => {
                c.opacity = opacity;
                c.gain = gain;
                track.insert(i, c);
            }
            Edit::ToggleMute => {
                c.muted = !c.muted;
                track.insert(i, c);
            }
            Edit::Rotate => {
                ensure!(!c.audio_only, "Cannot rotate an audio-only clip");
                c.turn = (c.turn + 1) % 4;
                track.insert(i, c);
            }
            Edit::ClearEnvelope => {
                ensure!(!c.envelope.is_empty(), "Clip has no gain envelope");
                c.envelope.clear();
                track.insert(i, c);
            }
            Edit::SetEnvelopePoint { at, gain } => {
                ensure!(
                    (c.at..=c.end()).contains(&at),
                    "Envelope point outside clip"
                );
                ensure!(
                    gain.is_finite() && (0.0..=1.0).contains(&gain),
                    "Invalid envelope gain"
                );
                let source = c
                    .source
                    .checked_add(at - c.at)
                    .context("Invalid source frame")?;
                let gain = (gain * 10_000.0).round() / 10_000.0;
                match c.envelope.binary_search_by_key(&source, |p| p.source) {
                    Ok(idx) => c.envelope[idx].gain = gain,
                    Err(idx) => c.envelope.insert(idx, GainPoint { source, gain }),
                }
                track.insert(i, c);
            }
            Edit::NudgeEnvelopePoint { at, delta } => {
                ensure!(
                    (c.at..=c.end()).contains(&at) && delta.is_finite(),
                    "Envelope point outside clip"
                );
                let source = c
                    .source
                    .checked_add(at - c.at)
                    .context("Invalid source frame")?;
                let current = c.envelope_at_source(f64::from(source));
                let next = ((current + delta).clamp(0.0, 1.0) * 10_000.0).round() / 10_000.0;
                if c.envelope.is_empty() {
                    let end_src = c.source.saturating_add(c.length);
                    if source > c.source {
                        c.envelope.push(GainPoint {
                            source: c.source,
                            gain: 1.0,
                        });
                    }
                    c.envelope.push(GainPoint { source, gain: next });
                    if source < end_src {
                        c.envelope.push(GainPoint {
                            source: end_src,
                            gain: 1.0,
                        });
                    }
                } else {
                    match c.envelope.binary_search_by_key(&source, |p| p.source) {
                        Ok(idx) => c.envelope[idx].gain = next,
                        Err(idx) => c.envelope.insert(idx, GainPoint { source, gain: next }),
                    }
                }
                track.insert(i, c);
            }
            Edit::Split => {
                ensure!(frame > c.at, "Split inside a clip");
                let mut right = c.clone();
                right.source = c.source_frame(frame);
                right.length = c.end() - frame;
                right.at = frame;
                c.length = frame - c.at;
                track.insert(i, right);
                track.insert(i, c);
            }
            Edit::Join => {
                let right = track.get(i).context("No following clip")?;
                ensure!(
                    c.end() == right.at
                        && c.source + c.length == right.source
                        && c.path == right.path
                        && c.rect == right.rect
                        && c.turn == right.turn
                        && c.opacity == right.opacity
                        && c.gain == right.gain
                        && c.muted == right.muted
                        && c.audio_only == right.audio_only
                        && c.dialogue == right.dialogue
                        && c.envelope == right.envelope,
                    "Join requires adjacent pieces of the same source with matching levels and placement"
                );
                c.length += right.length;
                track[i] = c;
            }
        }
        draft.validate()?;
        *self = draft;
        Ok(())
    }
}

mod storage;
pub use storage::{ProjectFile, output_path};

#[cfg(test)]
mod tests {
    use super::*;
    fn project() -> Project {
        Project {
            version: 1,
            size: [640, 360],
            rate: [30, 1],
            tracks: vec![vec![Clip {
                path: "a.mp4".into(),
                at: 10,
                source: 7,
                length: 20,
                gain: 1.,
                opacity: 1.,
                rect: [0., 0., 1., 1.],
                turn: 0,
                muted: false,
                audio_only: false,
                dialogue: false,
                envelope: Vec::new(),
            }]],
            captions: Vec::new(),
            hide_captions: false,
        }
    }
    #[test]
    fn mixed_fps_frame_mapping_is_rational_and_bounded() {
        let info = |frames, rate| Info {
            width: 320,
            height: 180,
            frames,
            rate,
            rotation: 0,
            full_range: false,
            matrix: crate::decode::ColorMatrix::Bt709,
        };
        let c60 = info(60, [60, 1]);
        assert_eq!(media_frames_at_rate(c60, [30, 1]), 30);
        assert_eq!(map_frame_to_media(0, [30, 1], c60), 0);
        assert_eq!(map_frame_to_media(1, [30, 1], c60), 2);
        assert_eq!(map_frame_to_media(29, [30, 1], c60), 58);

        let c24 = info(24, [24, 1]);
        assert_eq!(media_frames_at_rate(c24, [30, 1]), 30);
        assert_eq!(map_frame_to_media(0, [30, 1], c24), 0);
        assert_eq!(map_frame_to_media(1, [30, 1], c24), 0);
        assert_eq!(map_frame_to_media(2, [30, 1], c24), 1);
        assert_eq!(map_frame_to_media(29, [30, 1], c24), 23);
        assert_eq!(map_frame_to_media(999, [30, 1], c24), 23);
    }

    #[test]
    fn ripple_delete_preserves_gaps_and_other_tracks() -> Result<()> {
        let mut p = project();
        let first = p.tracks[0][0].clone();
        p.tracks.push(vec![first.clone()]);
        p.edit(0, 15, Edit::Split)?;
        p.edit(0, 20, Edit::Split)?;
        p.edit(0, 26, Edit::Split)?;
        p.tracks[0][3].at += 2;
        let mut expected = p.tracks[0].clone();
        expected.remove(1);
        expected[1].at = 15;
        expected[2].at = 23;
        p.edit(0, 18, Edit::RippleDelete)?;
        assert_eq!(p.tracks[0], expected);
        assert_eq!(p.tracks[1], [first]);
        assert_eq!(p.active(0, 15).unwrap().source, 17);
        assert!(p.active(0, 22).is_none());
        Ok(())
    }

    #[test]
    fn ripple_delete_rejects_gaps_and_an_empty_project() -> Result<()> {
        let mut p = project();
        assert!(p.edit(0, 0, Edit::RippleDelete).is_err());
        assert!(p.edit(0, 10, Edit::RippleDelete).is_err());
        assert_eq!(p, project());
        Ok(())
    }

    #[test]
    fn split_move_trim_and_join_preserve_mapping() -> Result<()> {
        let mut p = project();
        p.edit(0, 20, Edit::Split)?;
        assert_eq!(p.active(0, 20).unwrap().source, 17);
        assert_eq!(p.active(0, 19).unwrap().source_frame(19), 16);
        p.edit(0, 10, Edit::Join)?;
        assert_eq!(p, project());
        p.edit(
            0,
            10,
            Edit::Trim {
                skip: 3,
                length: 11,
            },
        )?;
        p.edit(0, 13, Edit::Move { lane: 2, at: 4 })?;
        assert_eq!(p.active(2, 4).unwrap().source, 10);
        assert!(p.active(2, 15).is_none() && p.active(0, 14).is_none());
        Ok(())
    }
    #[test]
    fn mute_keeps_gain_and_prevents_a_lossy_join() -> Result<()> {
        let mut p = project();
        p.edit(
            0,
            10,
            Edit::Levels {
                opacity: 1.,
                gain: 0.125,
            },
        )?;
        let original = p.clone();
        p.edit(0, 11, Edit::Split)?;
        p.edit(0, 11, Edit::ToggleMute)?;
        assert!(p.active(0, 11).unwrap().muted);
        assert!(p.edit(0, 10, Edit::Join).is_err());
        p.edit(0, 11, Edit::ToggleMute)?;
        p.edit(0, 10, Edit::Join)?;
        assert_eq!(original, p);
        Ok(())
    }

    #[test]
    fn invalid_edits_roll_back() -> Result<()> {
        let mut p = project();
        p.edit(0, 15, Edit::Split)?;
        let initial = p.clone();
        for edit in [
            Edit::Move { lane: 0, at: 14 },
            Edit::Move {
                lane: 1,
                at: u32::MAX,
            },
            Edit::Trim {
                skip: 2,
                length: 19,
            },
            Edit::Levels {
                gain: f32::NAN,
                opacity: 1.,
            },
        ] {
            assert!(p.edit(0, 15, edit).is_err());
            assert_eq!(p, initial);
        }
        Ok(())
    }
    #[test]
    #[ignore = "Requires VIDEO_SAMPLE"]
    fn save_and_reopen_relative_paths() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let out = dir.path().join("test.rvt");
        let p = Project::demo(
            Path::new(&std::env::var_os("VIDEO_SAMPLE").unwrap()),
            8,
            300,
            true,
        )?;
        p.save(&out, false)?;
        assert!(p.save(&out, false).is_err());
        assert_eq!(Project::open(&out)?, p);
        Ok(())
    }

    #[test]
    fn rotate_cycles_quarter_turns_blocks_lossy_join_and_rejects_audio_only() -> Result<()> {
        let mut p = project();
        let legacy: Project = serde_json::from_str(
            r#"{
            "version":1,"size":[640,360],"rate":[30,1],
            "tracks":[[{"path":"a.mp4","at":10,"source":7,"length":20,
                "gain":1.0,"opacity":1.0,"rect":[0,0,1,1],"audio_only":false}]]
        }"#,
        )?;
        assert_eq!(legacy, p);
        assert!(
            serde_json::from_str::<Project>(
                r#"{
            "version":1,"size":[640,360],"rate":[30,1],
            "tracks":[[{"path":"a.mp4","at":10,"source":7,"length":20,
                "gain":1.0,"opacity":1.0,"rect":[0,0,1,1],"turn":4,"audio_only":false}]]
        }"#
            )
            .unwrap()
            .validate()
            .is_err()
        );

        for expected in [1, 2, 3, 0] {
            p.edit(0, 10, Edit::Rotate)?;
            assert_eq!(p.tracks[0][0].turn, expected);
        }
        p.edit(0, 20, Edit::Split)?;
        p.edit(0, 20, Edit::Rotate)?;
        assert_eq!(p.active(0, 20).unwrap().turn, 1);
        assert!(p.edit(0, 10, Edit::Join).is_err());
        for _ in 0..3 {
            p.edit(0, 20, Edit::Rotate)?;
        }
        p.edit(0, 10, Edit::Join)?;
        assert_eq!(p, project());

        let mut audio_only = project();
        audio_only.tracks[0][0].audio_only = true;
        assert!(audio_only.edit(0, 10, Edit::Rotate).is_err());
        audio_only.tracks[0][0].turn = 1;
        assert!(audio_only.validate().is_err());
        Ok(())
    }

    #[test]
    fn detach_audio_reuses_audio_lane_avoids_overlaps_and_silences_source() -> Result<()> {
        let mut p = project();
        p.edit(0, 20, Edit::Split)?;
        // Add a video overlay on lane 1 so detach must skip it.
        let mut overlay = p.tracks[0][0].clone();
        overlay.at = 10;
        overlay.length = 5;
        p.tracks.push(vec![overlay]);
        assert!(p.can_detach_audio(0, 10));

        // First detach creates a new audio-only lane 2 (skipping video lane 1).
        assert_eq!(p.detach_audio(0, 10)?, 2);
        assert_eq!(p.tracks[0][0].gain, 0.);
        assert!(!p.tracks[0][0].muted);
        assert!(!p.can_detach_audio(0, 10));
        assert!(p.detach_audio(0, 10).is_err());
        let a0 = &p.tracks[2][0];
        assert!(a0.audio_only);
        assert_eq!((a0.at, a0.source, a0.length, a0.turn), (10, 7, 10, 0));
        assert_eq!(a0.gain, 1.);

        // Second non-overlapping clip reuses audio lane 2.
        assert_eq!(p.detach_audio(0, 20)?, 2);
        assert_eq!(p.tracks.len(), 3);
        assert_eq!(p.tracks[2].len(), 2);

        // An overlapping video clip on lane 1 creates a new audio lane 3.
        p.tracks[1][0].gain = 0.5;
        assert_eq!(p.detach_audio(1, 10)?, 3);
        assert_eq!(p.tracks.len(), 4);
        assert_eq!(p.tracks[3][0].gain, 0.5);
        assert_eq!(p.tracks[1][0].gain, 0.);

        // Audio-only clip cannot be detached again.
        assert!(!p.can_detach_audio(2, 10));
        assert!(p.detach_audio(2, 10).is_err());

        // Enforce MAX_TRACKS when all following tracks are occupied video tracks.
        let mut full = project();
        let tmpl = full.tracks[0][0].clone();
        for _ in 1..MAX_TRACKS {
            full.tracks.push(vec![tmpl.clone()]);
        }
        assert!(!full.can_detach_audio(0, 10));
        assert!(full.detach_audio(0, 10).is_err());
        Ok(())
    }

    #[test]
    fn autosave_round_trip_rejects_mismatched_base_and_cleans_up_on_match() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let unicode_dir = dir.path().join("Test project 🐝");
        std::fs::create_dir_all(&unicode_dir)?;
        let rvt = unicode_dir.join("Edit 🐝.rvt");
        let media = unicode_dir.join("Source 🐝.mp4");
        std::fs::write(&media, b"placeholder")?;

        let mut saved = project();
        saved.tracks[0][0].path = media.canonicalize()?;
        saved.tracks[0][0].audio_only = true;
        // Write raw JSON directly since media is a placeholder file.
        std::fs::write(&rvt, serde_json::to_string_pretty(&saved)?)?;

        let mut edited = saved.clone();
        edited.edit(0, 10, Edit::ToggleMute)?;
        Project::write_autosave(&rvt, &saved, &edited, 0, 14)?;
        let sidecar = Project::autosave_path(&rvt);
        assert!(sidecar.is_file());

        // Matching saved baseline recovers project and clamped cursor position.
        let rec = Project::load_autosave(&rvt, &saved)?.expect("expected recovered edits");
        assert_eq!(rec.project, edited);
        assert_eq!((rec.lane, rec.frame), (0, 14));

        // Different saved baseline rejects stale autosave.
        let mut diverged = saved.clone();
        diverged.edit(0, 10, Edit::ToggleMute)?;
        assert!(Project::load_autosave(&rvt, &diverged).is_err());

        // Writing autosave equal to saved removes sidecar.
        Project::write_autosave(&rvt, &saved, &saved, 0, 0)?;
        assert!(!sidecar.exists());
        assert!(Project::load_autosave(&rvt, &saved)?.is_none());
        Ok(())
    }

    #[test]
    fn open_reports_missing_media_path_and_allows_missing_inspection() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let rvt = dir.path().join("offline.rvt");
        let mut p = project();
        p.tracks[0][0].path = PathBuf::from("../moved/clip 🐝.mp4");
        std::fs::write(&rvt, serde_json::to_string_pretty(&p)?)?;

        let err = Project::open(&rvt).unwrap_err().to_string();
        assert!(
            err.contains("Missing media:") && err.contains("clip 🐝.mp4"),
            "unexpected error: {err}"
        );

        let opened = Project::open_allowing_missing(&rvt)?;
        assert!(opened.has_missing_media());
        let missing = opened.missing_media();
        assert_eq!(missing.len(), 1);
        assert!(missing[0].is_absolute());
        assert!(missing[0].ends_with("moved/clip 🐝.mp4"));
        Ok(())
    }

    #[test]
    fn captions_are_backward_compatible_and_transactional() -> Result<()> {
        let base = project();
        let json = serde_json::to_value(&base)?;
        assert!(json.get("captions").is_none());
        assert!(json.get("hide_captions").is_none());

        let legacy: Project = serde_json::from_str(
            r#"{
            "version":1,"size":[640,360],"rate":[30,1],
            "tracks":[[{"path":"a.mp4","at":10,"source":7,"length":20,
                "gain":1.0,"opacity":1.0,"rect":[0,0,1,1],"audio_only":false}]]
        }"#,
        )?;
        assert_eq!(legacy, base);

        let mut p = base.clone();
        assert_eq!(p.add_caption(0, 15, "  Hello!  ")?, 0);
        assert_eq!(p.add_caption(20, 15, "Second line")?, 1);
        assert_eq!(p.visible_caption(0), Some("Hello!"));
        assert_eq!(p.visible_caption(14), Some("Hello!"));
        assert_eq!(p.visible_caption(15), None);
        assert_eq!(p.next_caption_slot(15), Some((15, 5)));
        assert!(p.next_caption_slot(5).is_none());
        // Overlapping edit is rejected without mutating project.
        let snapshot = p.clone();
        assert!(p.add_caption(10, 10, "Overlap").is_err());
        assert_eq!(p, snapshot);
        assert!(p.retime_caption_at(0, 0, 21).is_err());
        assert_eq!(p, snapshot);
        // Edit, retime, hide, and remove.
        assert_eq!(p.edit_caption_at(5, "Updated line 🐝!")?, 0);
        assert_eq!(p.retime_caption_at(5, 0, 20)?, 0);
        p.hide_captions = true;
        assert_eq!(p.visible_caption(5), None);
        p.hide_captions = false;
        assert_eq!(p.visible_caption(5), Some("Updated line 🐝!"));
        assert_eq!(p.remove_caption_at(5)?.text, "Updated line 🐝!");
        assert_eq!(p.captions.len(), 1);
        // Captions past end of video remain valid after clip trimming.
        p.captions[0].at = 100;
        p.validate()?;
        Ok(())
    }

    #[test]
    fn envelope_is_backward_compatible_validated_and_preserved_on_detach_and_join() -> Result<()> {
        let base = project();
        let json = serde_json::to_value(&base)?;
        assert!(json["tracks"][0][0].get("envelope").is_none());

        let legacy: Project = serde_json::from_str(
            r#"{
            "version":1,"size":[640,360],"rate":[30,1],
            "tracks":[[{"path":"a.mp4","at":10,"source":7,"length":20,
                "gain":1.0,"opacity":1.0,"rect":[0,0,1,1],"audio_only":false}]]
        }"#,
        )?;
        assert_eq!(legacy, base);

        let mut p = base.clone();
        assert!(!p.can_duck(0, 10));
        // Nudge on unducked clip creates endpoint anchors at 1.0 around the edited point.
        p.edit(
            0,
            15,
            Edit::NudgeEnvelopePoint {
                at: 15,
                delta: -0.25,
            },
        )?;
        assert_eq!(
            p.tracks[0][0].envelope,
            vec![
                GainPoint {
                    source: 7,
                    gain: 1.0
                },
                GainPoint {
                    source: 12,
                    gain: 0.75
                },
                GainPoint {
                    source: 27,
                    gain: 1.0
                },
            ]
        );
        assert!((p.tracks[0][0].envelope_at_frame(15) - 0.75).abs() < 1e-4);
        assert!((p.tracks[0][0].envelope_at_frame(12) - 0.9).abs() < 1e-4);
        assert!(p.can_duck(0, 15));

        // Invalid unordered or out-of-range envelopes are rejected.
        let mut bad = p.clone();
        bad.tracks[0][0].envelope[1].source = 7;
        assert!(bad.validate().is_err());
        let mut bad_gain = p.clone();
        bad_gain.tracks[0][0].envelope[1].gain = 1.5;
        assert!(bad_gain.validate().is_err());

        // Split preserves envelope on both pieces; mismatched edit blocks Join until cleared.
        let ducked = p.clone();
        p.edit(0, 20, Edit::Split)?;
        assert_eq!(p.tracks[0][0].envelope, p.tracks[0][1].envelope);
        p.edit(0, 22, Edit::SetEnvelopePoint { at: 22, gain: 0.4 })?;
        assert!(p.edit(0, 10, Edit::Join).is_err());
        p.edit(0, 22, Edit::ClearEnvelope)?;
        assert!(p.edit(0, 10, Edit::Join).is_err());

        // Detach audio transfers the envelope to the detached audio lane and clears source.
        let mut detached = ducked.clone();
        let expected_env = detached.tracks[0][0].envelope.clone();
        let dest = detached.detach_audio(0, 15)?;
        assert!(detached.tracks[0][0].envelope.is_empty());
        assert_eq!(detached.tracks[dest][0].envelope, expected_env);
        Ok(())
    }
}
pub mod agent;
pub mod caption_overlay;
pub mod cuts;
pub mod mp4;
pub mod srt;
pub use srt::Caption;
pub mod video;
