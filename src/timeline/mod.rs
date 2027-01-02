//! Frame-based editing. A lane holds disjoint clips. Higher lanes draw last.
use crate::decode::{Decoder, Info};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    io::Write,
    path::{Path, PathBuf},
};

pub const MAX_TRACKS: usize = 16;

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
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Project {
    version: u32,
    pub size: [u32; 2],
    pub rate: [i32; 2],
    pub tracks: Vec<Vec<Clip>>,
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
        };
        Ok(Self {
            version: 1,
            size: info.size(0),
            rate: info.rate,
            tracks: vec![vec![clip]],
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
                        && (0.0..=1.).contains(&c.gain)
                        && (0.0..=1.).contains(&c.opacity),
                    "Invalid placement, rotation or levels"
                );
            }
        }
        Ok(())
    }

    pub fn check_media(&self) -> Result<()> {
        self.validate()?;
        let mut known = HashMap::new();
        for c in self.tracks.iter().flatten() {
            ensure!(c.path.is_file(), "Missing media: {}", c.path.display());
            if c.audio_only {
                continue;
            }
            if !known.contains_key(&c.path) {
                known.insert(c.path.clone(), Decoder::open(&c.path)?.info());
            }
            let info = known[&c.path];
            ensure!(
                i64::from(info.rate[0]) * i64::from(self.rate[1])
                    == i64::from(self.rate[0]) * i64::from(info.rate[1]),
                "Clip frame rate differs from project"
            );
            ensure!(
                c.source + c.length <= info.frames,
                "Clip exceeds video length"
            );
        }
        Ok(())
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

    fn find_detach_lane(&self, lane: usize, at: u32, end: u32) -> Option<usize> {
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
        };
        let video = &mut draft.tracks[lane][index];
        video.gain = 0.;
        video.muted = false;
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
                ..detached.clone()
            }]],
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
                        && c.audio_only == right.audio_only,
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

    pub fn open(path: &Path) -> Result<Self> {
        let path = path.canonicalize()?;
        let mut project: Self = serde_json::from_reader(std::fs::File::open(&path)?)?;
        for c in project.tracks.iter_mut().flatten() {
            c.path = path.parent().unwrap().join(&c.path).canonicalize()?;
        }
        project.check_media()?;
        Ok(project)
    }

    pub fn save(&self, path: &Path, replace: bool) -> Result<()> {
        ensure!(
            path.extension().is_some_and(|s| s == "rvt"),
            "Expected a .rvt project"
        );
        self.check_media()?;
        let dir = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
            .canonicalize()?;
        let mut copy = self.clone();
        for c in copy.tracks.iter_mut().flatten() {
            let source = c.path.canonicalize()?;
            ensure!(
                source != dir.join(path.file_name().unwrap()),
                "Cannot replace source media"
            );
            c.path = pathdiff::diff_paths(source, &dir).context("Cannot make relative path")?;
        }
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer_pretty(&mut file, &copy)?;
        writeln!(file)?;
        file.as_file().sync_all()?;
        if replace {
            file.persist(path)?;
        } else {
            file.persist_noclobber(path)?;
        }
        Ok(())
    }
}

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
            }]],
        }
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
}
pub mod mp4;
pub mod video;
