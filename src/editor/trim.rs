//! A drag edits an isolated preview. The pointer delta always uses the scale
//! at mouse-down, even when trimming the last clip changes the duration.
use super::{history::Position, snap, view};
use anyhow::Result;
use rust_video_engine::{decode::Decoder, timeline::Project};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Edge {
    Start,
    End,
}

pub(super) fn handle_width(width: f32) -> f32 {
    (width * 0.25).min(10.)
}

pub(super) fn hit(
    project: &Project,
    lane: usize,
    x: f32,
    scale: view::Scale,
) -> Option<(usize, Edge)> {
    if !(scale.left..scale.right()).contains(&x) {
        return None;
    }
    let track = project.tracks.get(lane)?;
    let pixel = |at: u32| scale.x_of(f64::from(at));
    let index = track.partition_point(|clip| pixel(clip.end()) <= x);
    let clip = track.get(index)?;
    let left = pixel(clip.at);
    let right = pixel(clip.end());
    let handle = handle_width(right - left);
    if (left..left + handle).contains(&x) {
        Some((index, Edge::Start))
    } else if (right - handle..right).contains(&x) {
        Some((index, Edge::End))
    } else {
        None
    }
}

pub(super) struct Trim {
    pub preview: Project,
    pub scale: view::Scale,
    pub snapped: Option<u32>,
    lane: usize,
    index: usize,
    edge: Edge,
    origin: f32,
    targets: Vec<u32>,
    initial: u32,
    min: u32,
    max: u32,
}

impl Trim {
    pub fn start(
        project: &Project,
        lane: usize,
        index: usize,
        edge: Edge,
        x: f32,
        scale: view::Scale,
        playhead: u32,
    ) -> Result<Self> {
        let track = &project.tracks[lane];
        let clip = &track[index];
        let timeline_frames = project.info().frames;
        let (initial, min, max) = match edge {
            Edge::Start => {
                let previous = if index == 0 {
                    0
                } else {
                    track[index - 1].end()
                };
                (
                    clip.at,
                    previous.max(clip.at.saturating_sub(clip.source)),
                    clip.end() - 1,
                )
            }
            Edge::End => {
                let next = track.get(index + 1).map_or(u32::MAX, |c| c.at);
                let limit = if next == clip.end() {
                    next
                } else if clip.audio_only {
                    timeline_frames.min(clip.at.saturating_add(u32::MAX - clip.source))
                } else {
                    let frames = rust_video_engine::timeline::media_frames_at_rate(
                        Decoder::open(&clip.path)?.info(),
                        project.rate,
                    );
                    clip.at.saturating_add(frames.saturating_sub(clip.source))
                };
                (clip.end(), clip.at + 1, next.min(limit.max(clip.end())))
            }
        };
        let targets = snap::targets(project, playhead, Some((lane, index)));
        Ok(Self {
            preview: project.clone(),
            scale,
            snapped: None,
            lane,
            index,
            edge,
            origin: x,
            targets,
            initial,
            min,
            max,
        })
    }

    pub fn update(&mut self, x: f32, snap_enabled: bool) -> bool {
        let raw = f64::from(self.initial) + f64::from(x - self.origin) / self.scale.px_per_frame;
        let (at, guide) = if snap_enabled {
            snap::snap_edge(
                raw,
                self.min,
                self.max,
                &self.targets,
                self.scale.px_per_frame,
            )
        } else {
            (
                raw.round().clamp(self.min.into(), self.max.into()) as u32,
                None,
            )
        };
        let guide_changed = self.snapped != guide;
        self.snapped = guide;
        let clip = &mut self.preview.tracks[self.lane][self.index];
        let clip_changed = match self.edge {
            Edge::Start => {
                if clip.at == at {
                    false
                } else {
                    let source_end = clip.source + clip.length;
                    clip.length = clip.end() - at;
                    clip.source = source_end - clip.length;
                    clip.at = at;
                    true
                }
            }
            Edge::End => {
                if clip.end() == at {
                    false
                } else {
                    clip.length = at - clip.at;
                    true
                }
            }
        };
        clip_changed || guide_changed
    }

    pub fn position(&self) -> Position {
        let clip = &self.preview.tracks[self.lane][self.index];
        Position {
            lane: self.lane,
            frame: match self.edge {
                Edge::Start => clip.at,
                Edge::End => clip.end() - 1,
            },
        }
    }

    pub fn note(&self) -> String {
        let clip = &self.preview.tracks[self.lane][self.index];
        let label = match self.edge {
            Edge::Start => "Trim in",
            Edge::End => "Trim out",
        };
        let snap = if self.snapped.is_some() {
            "    |    Snapped"
        } else {
            ""
        };
        format!(
            "{label}    |    Source {} to {}    |    {} frames{snap}    |    Release to apply    |    Esc  Cancel",
            clip.source,
            clip.source + clip.length - 1,
            clip.length
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::{
        history::{Change, Direction, History},
        panel,
        view::View,
    };
    use rust_video_engine::timeline::{Edit, mp4};
    use std::path::Path;

    const WIDTH: f32 = 800.;

    fn fit_scale(p: &Project) -> view::Scale {
        View::fit().scale(p.info().frames, WIDTH)
    }

    fn fixture() -> Project {
        let mut p: Project = serde_json::from_str(
            r#"{
            "version":1,"size":[640,360],"rate":[30,1],
            "tracks":[[{"path":"clip.mp4","at":0,"source":0,"length":60,
                "gain":1.0,"opacity":1.0,"rect":[0,0,1,1],"audio_only":false}]]
        }"#,
        )
        .unwrap();
        p.edit(0, 30, Edit::Split).unwrap();
        p
    }

    #[test]
    fn handles_distinguish_adjacent_clips_from_move_targets() {
        let p = fixture();
        let scale = fit_scale(&p);
        assert_eq!(hit(&p, 0, 59., scale), None);
        assert_eq!(hit(&p, 0, 61., scale), Some((0, Edge::Start)));
        assert_eq!(hit(&p, 0, 200., scale), None);
        assert_eq!(hit(&p, 0, 419., scale), Some((0, Edge::End)));
        assert_eq!(hit(&p, 0, 420., scale), Some((1, Edge::Start)));
        assert_eq!(hit(&p, 0, 779., scale), Some((1, Edge::End)));
        assert_eq!(hit(&p, 0, 780., scale), None);
    }

    #[test]
    fn zoomed_hit_ignores_gutter_and_trims_at_zoom_scale() -> Result<()> {
        let p = fixture();
        let mut view = View::fit();
        view.zoom_on_frame(2.0, 30, WIDTH, p.info().frames);
        let scale = view.scale(p.info().frames, WIDTH);
        // Clip 0 starts off-screen left; pointer in the gutter must never grab it.
        assert_eq!(hit(&p, 0, panel::LEFT - 5., scale), None);
        assert_eq!(hit(&p, 0, scale.right() + 5., scale), None);
        let seam_x = scale.x_of(30.0);
        assert_eq!(hit(&p, 0, seam_x - 2., scale), Some((0, Edge::End)));
        assert_eq!(hit(&p, 0, seam_x + 2., scale), Some((1, Edge::Start)));

        let mut drag = Trim::start(&p, 0, 1, Edge::Start, seam_x + 2., scale, 50)?;
        let five_frames = (5.0 * scale.px_per_frame) as f32;
        assert!(drag.update(seam_x + 2. + five_frames, false));
        let clip = &drag.preview.tracks[0][1];
        assert_eq!((clip.at, clip.source, clip.length), (35, 35, 25));
        Ok(())
    }

    #[test]
    fn trim_snaps_to_playhead_and_respects_bypass() -> Result<()> {
        let mut p = fixture();
        p.edit(
            0,
            30,
            Edit::Trim {
                skip: 10,
                length: 20,
            },
        )?;
        let scale = fit_scale(&p);
        let origin = scale.x_of(40.0);
        // Playhead at frame 34. Drag to ~34.5 frames (6 px off? Wait: at 12 px/frame, 0.5 frame = 6 px <= 8 px).
        let mut drag = Trim::start(&p, 0, 1, Edge::Start, origin, scale, 34)?;
        let near = origin - (5.5 * scale.px_per_frame) as f32;
        assert!(drag.update(near, true));
        assert_eq!(drag.preview.tracks[0][1].at, 34);
        assert_eq!(drag.snapped, Some(34));
        assert!(drag.note().contains("Snapped"));
        // Bypass snap at exact same pointer position.
        assert!(drag.update(near, false));
        assert_eq!(drag.preview.tracks[0][1].at, 35);
        assert_eq!(drag.snapped, None);
        assert!(!drag.note().contains("Snapped"));
        Ok(())
    }

    #[test]
    fn moving_back_and_forth_keeps_the_source_mapping() -> Result<()> {
        let mut p = fixture();
        p.edit(
            0,
            30,
            Edit::Trim {
                skip: 5,
                length: 25,
            },
        )?;
        let mut drag = Trim::start(&p, 0, 1, Edge::Start, 483., fit_scale(&p), 45)?;
        assert!(!drag.update(483., false));
        assert!(drag.update(603., false));
        let clip = &drag.preview.tracks[0][1];
        assert_eq!((clip.at, clip.source, clip.length), (45, 45, 15));
        drag.update(1000., false);
        assert_eq!(drag.preview.tracks[0][1].length, 1);
        drag.update(0., false);
        assert_eq!(drag.preview, fixture());
        drag.update(483., false);
        assert_eq!(drag.preview, p);
        p.tracks[0][1].source = 2;
        let mut limited = Trim::start(&p, 0, 1, Edge::Start, 483., fit_scale(&p), 45)?;
        limited.update(0., false);
        let clip = &limited.preview.tracks[0][1];
        assert_eq!((clip.at, clip.source), (33, 0));
        Ok(())
    }

    #[test]
    fn end_stops_at_next_clip_and_cancel_keeps_redo() -> Result<()> {
        let mut p = fixture();
        let mut history = History::new(&p);
        let before = Position { lane: 0, frame: 45 };
        let mut drag = Trim::start(&p, 0, 0, Edge::End, 416., fit_scale(&p), 45)?;
        assert!(!drag.update(799., false));
        drag.update(0., false);
        assert_eq!(drag.preview.tracks[0][0].length, 1);
        drag.update(356., false);
        let after = drag.position();
        assert_eq!(after.frame, 24);
        history.record(&mut p, before, after, drag.preview);
        assert_eq!(p.tracks[0][1].at, 30);
        assert_eq!(history.restore(&mut p, Direction::Undo), Some(before));
        assert!(!history.available(Direction::Undo));
        let mut canceled = Trim::start(&p, 0, 0, Edge::End, 416., fit_scale(&p), 45)?;
        canceled.update(101., false);
        drop(canceled);
        assert_eq!(p, fixture());
        assert_eq!(history.restore(&mut p, Direction::Redo), Some(after));
        Ok(())
    }

    #[test]
    #[ignore = "requires VIDEO_SAMPLE with at least 60 frames, Metal and FFmpeg"]
    fn trim_and_ripple_round_trip_through_project_and_mp4() -> Result<()> {
        let source = std::env::var_os("VIDEO_SAMPLE").unwrap();
        let mut p = Project::demo(Path::new(&source), 1, 60, false)?;
        p.edit(0, 20, Edit::Split)?;
        p.edit(0, 40, Edit::Split)?;
        let mut history = History::new(&p);
        let before = Position { lane: 0, frame: 24 };
        let edge = history
            .apply(&mut p, before, Change::Clip(Edit::RippleDelete))?
            .unwrap();
        let mut drag = Trim::start(&p, 0, 1, Edge::End, 776., fit_scale(&p), edge.frame)?;
        drag.update(1e7, false);
        assert_eq!(
            drag.preview.tracks[0][1].length + 40,
            Decoder::open(Path::new(&source))?.info().frames
        );
        drag.update(596., false);
        assert_eq!(drag.position().frame, 29);
        history.record(&mut p, edge, drag.position(), drag.preview);
        assert_eq!(p.info().frames, 30);
        assert_eq!(p.active(0, 19).unwrap().source_frame(19), 19);
        assert_eq!(p.active(0, 20).unwrap().source_frame(20), 40);
        assert_eq!(p.active(0, 29).unwrap().source_frame(29), 49);
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("cut.rvt");
        p.save(&path, false)?;
        let saved = Project::open(&path)?;
        assert_eq!(saved, p);
        let movie = dir.path().join("cut.mp4");
        mp4::export(&saved, &movie, |_| Ok(()))?;
        assert_eq!(Decoder::open(&movie)?.info(), p.info());
        Ok(())
    }
}
