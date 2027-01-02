//! Session history holds edit metadata only. A step owns whichever version
//! of the project is not current, so undo and redo can swap it in place.
use anyhow::Result;
use rust_video_engine::{
    audio::{EXPORT_RATE, timeline::TimelineMix},
    timeline::{Clip, Edit, Project, agent::Patch},
};
use std::collections::VecDeque;

const LIMIT: usize = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Position {
    pub lane: usize,
    pub frame: u32,
}

pub(super) enum Change {
    Clip(Edit),
    Move { from: Position, to: Position },
    Grid,
    Add(Clip),
    DetachAudio,
    Duck { reduction_db: f32 },
    Patch(Box<Patch>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Direction {
    Undo,
    Redo,
}

struct Step {
    other: Project,
    before: Position,
    after: Position,
}

pub(super) struct History {
    past: VecDeque<Step>,
    future: Vec<Step>,
    saved: Project,
}

impl History {
    pub fn new(project: &Project) -> Self {
        Self {
            past: VecDeque::new(),
            future: Vec::new(),
            saved: project.clone(),
        }
    }

    pub fn mark_saved(&mut self, project: &Project) {
        self.saved.clone_from(project);
    }

    pub fn rewrite_clip_paths(
        &mut self,
        rewrites: &std::collections::HashMap<std::path::PathBuf, std::path::PathBuf>,
    ) {
        if rewrites.is_empty() {
            return;
        }
        for proj in self
            .past
            .iter_mut()
            .map(|s| &mut s.other)
            .chain(self.future.iter_mut().map(|s| &mut s.other))
            .chain(std::iter::once(&mut self.saved))
        {
            for c in proj.tracks.iter_mut().flatten() {
                if let Some(dest) = rewrites.get(&c.path) {
                    c.path = dest.clone();
                }
            }
        }
    }

    pub fn saved(&self) -> &Project {
        &self.saved
    }

    pub fn dirty(&self, project: &Project) -> bool {
        project != &self.saved
    }

    pub fn available(&self, direction: Direction) -> bool {
        match direction {
            Direction::Undo => !self.past.is_empty(),
            Direction::Redo => !self.future.is_empty(),
        }
    }

    pub fn apply(
        &mut self,
        project: &mut Project,
        before: Position,
        change: Change,
    ) -> Result<Option<Position>> {
        let mut draft = project.clone();
        let mut after = before;
        match change {
            Change::Clip(op) => {
                if let Edit::Move { lane, at } = op {
                    after = Position { lane, frame: at };
                }
                if let Edit::RippleDelete = op
                    && let Some(clip) = project.active(before.lane, before.frame)
                {
                    after.frame = clip.at;
                }
                draft.edit(before.lane, before.frame, op)?;
            }
            Change::Move { from, to } => {
                draft.edit(
                    from.lane,
                    from.frame,
                    Edit::Move {
                        lane: to.lane,
                        at: to.frame,
                    },
                )?;
                after = to;
            }
            Change::Grid => {
                let n = draft.tracks.len();
                for (i, track) in draft.tracks.iter_mut().enumerate() {
                    for c in track.iter_mut().filter(|c| !c.audio_only) {
                        c.rect = Project::grid_rect(n, i);
                        c.opacity = 1.;
                    }
                }
            }
            Change::Add(mut clip) => {
                clip.at = before.frame;
                after.lane = draft.tracks.len();
                draft.add(after.lane, clip)?;
                TimelineMix::open(&draft, EXPORT_RATE)?;
            }
            Change::DetachAudio => {
                let dest = draft.detach_audio_checked(before.lane, before.frame)?;
                after.lane = dest;
            }
            Change::Duck { reduction_db } => {
                draft.duck_clip(before.lane, before.frame, reduction_db)?;
            }
            Change::Patch(patch) => {
                let mut outcome = project.apply_patch(&patch)?;
                if !outcome.pending_dialogue_wavs.is_empty() {
                    let mut wavs = rust_video_engine::dialogue::PublishedWavs::default();
                    outcome.commit_dialogue_wavs(&mut wavs, None)?;
                    TimelineMix::open(&outcome.project, EXPORT_RATE)?;
                    wavs.commit();
                }
                if let Some((lane, frame)) = outcome.focus {
                    after = Position { lane, frame };
                }
                draft = outcome.project;
            }
        }
        Ok(self.record(project, before, after, draft))
    }

    pub fn record_transcription(
        &mut self,
        project: &mut Project,
        pos: Position,
        captions: Vec<rust_video_engine::timeline::Caption>,
    ) -> Result<Option<Position>> {
        let mut draft = project.clone();
        draft.apply_transcribed_captions(captions)?;
        Ok(self.record(project, pos, pos, draft))
    }

    pub fn record_dialogue(
        &mut self,
        project: &mut Project,
        before: Position,
        lane: usize,
        frame: u32,
        wav_path: std::path::PathBuf,
    ) -> Result<Option<Position>> {
        let mut draft = project.clone();
        let dest = draft.apply_isolated_dialogue(lane, frame, wav_path, None)?;
        let after = Position { lane: dest, frame };
        Ok(self.record(project, before, after, draft))
    }

    pub fn record(
        &mut self,
        project: &mut Project,
        before: Position,
        mut after: Position,
        draft: Project,
    ) -> Option<Position> {
        // Rejected edits and changes at a slider limit preserve the redo branch.
        if &draft == project {
            return None;
        }
        after.frame = after.frame.min(draft.info().frames - 1);
        self.future.clear();
        if self.past.len() == LIMIT {
            self.past.pop_front();
        }
        self.past.push_back(Step {
            other: std::mem::replace(project, draft),
            before,
            after,
        });
        Some(after)
    }

    pub fn restore(&mut self, project: &mut Project, direction: Direction) -> Option<Position> {
        let mut step = match direction {
            Direction::Undo => self.past.pop_back()?,
            Direction::Redo => self.future.pop()?,
        };
        std::mem::swap(project, &mut step.other);
        match direction {
            Direction::Undo => {
                let position = step.before;
                self.future.push(step);
                Some(position)
            }
            Direction::Redo => {
                let position = step.after;
                self.past.push_back(step);
                Some(position)
            }
        }
    }
}

pub(super) fn shortcut(
    key: winit::keyboard::KeyCode,
    modifiers: winit::keyboard::ModifiersState,
) -> Option<Direction> {
    use winit::keyboard::{KeyCode::KeyZ, ModifiersState as Mods};
    if key != KeyZ {
        return None;
    }
    let command = modifiers - Mods::SHIFT;
    if command != Mods::SUPER && command != Mods::CONTROL {
        return None;
    }
    Some(if modifiers.shift_key() {
        Direction::Redo
    } else {
        Direction::Undo
    })
}

#[cfg(test)]
mod tests {
    use super::{Change::Clip, Direction::*, *};
    use winit::keyboard::{KeyCode, ModifiersState as Mods};

    const HERE: Position = Position { lane: 0, frame: 10 };

    fn fixture() -> Project {
        serde_json::from_str(
            r#"{
            "version":1,"size":[640,360],"rate":[30,1],
            "tracks":[[{"path":"sample.mp4","at":0,"source":3,"length":30,
                "gain":1.0,"opacity":1.0,"rect":[0,0,1,1],"audio_only":false}]]
        }"#,
        )
        .unwrap()
    }

    #[test]
    fn history_shortcuts_require_a_command_modifier() {
        for key in [Mods::SUPER, Mods::CONTROL] {
            assert_eq!(shortcut(KeyCode::KeyZ, key), Some(Undo));
            assert_eq!(shortcut(KeyCode::KeyZ, key | Mods::SHIFT), Some(Redo));
            assert_eq!(shortcut(KeyCode::KeyZ, key | Mods::ALT), None);
            assert_eq!(shortcut(KeyCode::KeyX, key), None);
        }
        assert_eq!(shortcut(KeyCode::KeyZ, Mods::empty()), None);
    }

    #[test]
    fn undo_and_redo_restore_the_saved_state_and_playhead() -> Result<()> {
        let mut p = fixture();
        let mut h = History::new(&p);
        assert_eq!(h.restore(&mut p, Undo), None);
        h.apply(&mut p, HERE, Clip(Edit::Split))?;
        let split = p.clone();
        h.mark_saved(&p);
        let last = Position { lane: 0, frame: 9 };
        assert_eq!(h.apply(&mut p, HERE, Clip(Edit::Remove))?, Some(last));
        assert!(h.dirty(&p));
        assert_eq!(h.restore(&mut p, Undo), Some(HERE));
        assert_eq!(p, split);
        assert!(!h.dirty(&p));
        assert_eq!(h.restore(&mut p, Undo), Some(HERE));
        assert!(h.dirty(&p));
        assert_eq!(p, fixture());
        assert_eq!(h.restore(&mut p, Redo), Some(HERE));
        assert!(!h.dirty(&p));
        assert_eq!(h.restore(&mut p, Redo), Some(last));
        assert_eq!(p.info().frames, 10);
        Ok(())
    }

    #[test]
    fn ripple_delete_restores_the_whole_track_in_one_step() -> Result<()> {
        let mut p = fixture();
        p.edit(0, 10, Edit::Split)?;
        p.edit(0, 20, Edit::Split)?;
        let original = p.clone();
        let mut h = History::new(&p);
        let inside = Position { lane: 0, frame: 17 };
        assert_eq!(
            h.apply(&mut p, inside, Clip(Edit::RippleDelete))?,
            Some(HERE)
        );
        assert_eq!(p.info().frames, 20);
        assert_eq!(p.active(0, 10).unwrap().source, 23);
        assert_eq!(h.restore(&mut p, Undo), Some(inside));
        assert_eq!(p, original);
        assert_eq!(h.restore(&mut p, Redo), Some(HERE));
        assert_eq!(p.info().frames, 20);
        Ok(())
    }

    #[test]
    fn only_a_new_change_discards_redo() -> Result<()> {
        let mut p = fixture();
        let mut h = History::new(&p);
        h.apply(&mut p, HERE, Clip(Edit::ToggleMute))?;
        h.restore(&mut p, Undo);
        assert!(h.apply(&mut p, HERE, Clip(Edit::Join)).is_err());
        assert_eq!(h.apply(&mut p, HERE, Change::Grid)?, None);
        assert_eq!(h.restore(&mut p, Redo), Some(HERE));
        assert!(p.tracks[0][0].muted);
        h.restore(&mut p, Undo);
        h.apply(
            &mut p,
            HERE,
            Clip(Edit::Trim {
                skip: 10,
                length: 20,
            }),
        )?;
        assert_eq!(h.restore(&mut p, Redo), None);
        assert_eq!(p.tracks[0][0].source, 13);
        assert!(!p.tracks[0][0].muted);
        Ok(())
    }

    #[test]
    fn moving_an_unselected_clip_preserves_pre_drag_position() -> Result<()> {
        let mut p = fixture();
        p.tracks.push(p.tracks[0].clone());
        let mut h = History::new(&p);
        let to = Position { lane: 1, frame: 20 };
        let from = Position { lane: 1, frame: 0 };
        assert_eq!(h.apply(&mut p, HERE, Change::Move { from, to })?, Some(to));
        assert_eq!(h.restore(&mut p, Undo), Some(HERE));
        assert_eq!(p.tracks[1][0].at, 0);
        assert_eq!(h.restore(&mut p, Redo), Some(to));
        Ok(())
    }

    #[test]
    fn move_and_grid_are_each_one_step() -> Result<()> {
        let mut p = fixture();
        let mut h = History::new(&p);
        let moved = Position { lane: 1, frame: 20 };
        assert_eq!(
            h.apply(&mut p, HERE, Clip(Edit::Move { lane: 1, at: 20 }))?,
            Some(moved)
        );
        let before_grid = p.clone();
        h.apply(&mut p, moved, Change::Grid)?;
        let grid = p.clone();
        assert_ne!(grid, before_grid);
        assert_eq!(h.restore(&mut p, Undo), Some(moved));
        assert_eq!(p, before_grid);
        assert_eq!(h.restore(&mut p, Undo), Some(HERE));
        assert_eq!(p, fixture());
        assert_eq!(h.restore(&mut p, Redo), Some(moved));
        h.restore(&mut p, Redo);
        assert_eq!(p, grid);
        Ok(())
    }

    #[test]
    fn old_steps_expire_without_losing_the_saved_checkpoint() -> Result<()> {
        let mut p = fixture();
        let mut h = History::new(&p);
        for _ in 0..LIMIT + 1 {
            h.apply(&mut p, HERE, Clip(Edit::ToggleMute))?;
        }
        for _ in 0..LIMIT {
            assert_eq!(h.restore(&mut p, Undo), Some(HERE));
        }
        assert_eq!(h.restore(&mut p, Undo), None);
        assert!(h.dirty(&p));
        h.apply(&mut p, HERE, Clip(Edit::ToggleMute))?;
        assert!(!h.dirty(&p));
        Ok(())
    }

    #[test]
    #[ignore = "requires VIDEO_SAMPLE with audio and at least 60 frames"]
    fn restore_dropped_media_and_levels_across_save() -> Result<()> {
        let source = std::env::var_os("VIDEO_SAMPLE").unwrap();
        let mut p = Project::demo(std::path::Path::new(&source), 1, 60, false)?;
        let mut h = History::new(&p);
        let added = Position { lane: 1, frame: 10 };
        let clip = p.tracks[0][0].clone();
        assert_eq!(h.apply(&mut p, HERE, Change::Add(clip))?, Some(added));
        h.apply(
            &mut p,
            added,
            Clip(Edit::Levels {
                gain: 0.25,
                opacity: 0.5,
            }),
        )?;
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("saved.rvt");
        p.save(&path, false)?;
        h.mark_saved(&p);
        h.restore(&mut p, Undo);
        assert_eq!(p.tracks[1][0].gain, 1.);
        assert_eq!(h.restore(&mut p, Undo), Some(HERE));
        assert_eq!(p.tracks.len(), 1);
        assert_eq!(h.restore(&mut p, Redo), Some(added));
        h.restore(&mut p, Redo);
        assert_eq!(p, Project::open(&path)?);
        assert!(!h.dirty(&p));
        Ok(())
    }

    #[test]
    fn rotate_and_detach_audio_are_single_undo_steps() -> Result<()> {
        let mut p = fixture();
        let original = p.clone();
        let mut h = History::new(&p);

        assert_eq!(h.apply(&mut p, HERE, Clip(Edit::Rotate))?, Some(HERE));
        assert_eq!(p.tracks[0][0].turn, 1);
        let rotated = p.clone();

        let mut detached_draft = p.clone();
        let dest = detached_draft.detach_audio(0, HERE.frame)?;
        let detached_pos = Position {
            lane: dest,
            frame: HERE.frame,
        };
        assert_eq!(
            h.record(&mut p, HERE, detached_pos, detached_draft),
            Some(detached_pos)
        );
        assert_eq!(p.tracks.len(), 2);
        assert_eq!(p.tracks[0][0].gain, 0.);
        assert!(p.tracks[1][0].audio_only);
        assert_eq!(p.tracks[1][0].gain, 1.);

        assert_eq!(h.restore(&mut p, Undo), Some(HERE));
        assert_eq!(p, rotated);
        assert_eq!(h.restore(&mut p, Undo), Some(HERE));
        assert_eq!(p, original);
        assert_eq!(h.restore(&mut p, Redo), Some(HERE));
        assert_eq!(p, rotated);
        assert_eq!(h.restore(&mut p, Redo), Some(detached_pos));
        assert_eq!(p.tracks[0][0].gain, 0.);
        assert!(p.tracks[1][0].audio_only);
        Ok(())
    }

    #[test]
    fn multi_operation_agent_patch_is_one_undo_step() -> Result<()> {
        use rust_video_engine::timeline::agent::Operation;
        let mut p = fixture();
        let original = p.clone();
        let mut h = History::new(&p);
        let patch = Patch {
            base_revision: p.revision(),
            assets: Default::default(),
            operations: vec![
                Operation::Split {
                    clip_id: "c1".into(),
                    at: 15,
                    right_id: Some("right".into()),
                },
                Operation::Rotate {
                    clip_id: "right".into(),
                    quarter_turns: Some(1),
                },
                Operation::AddCaption {
                    id: None,
                    at: 0,
                    length: 15,
                    text: "Agent cue".into(),
                },
            ],
        };
        let after = h
            .apply(&mut p, HERE, Change::Patch(Box::new(patch)))?
            .expect("expected applied patch");
        let patched = p.clone();
        assert_eq!(p.tracks[0].len(), 2);
        assert_eq!(p.tracks[0][1].turn, 1);
        assert_eq!(p.captions.len(), 1);
        assert_eq!(after.frame, 15);

        assert_eq!(h.restore(&mut p, Undo), Some(HERE));
        assert_eq!(p, original);
        assert_eq!(h.restore(&mut p, Redo), Some(after));
        assert_eq!(p, patched);
        Ok(())
    }

    #[test]
    fn rewrite_clip_paths_keeps_history_and_saved_state_clean() -> Result<()> {
        use std::{collections::HashMap, path::PathBuf};
        let mut p = fixture();
        let mut h = History::new(&p);
        h.apply(&mut p, HERE, Clip(Edit::ToggleMute))?;
        h.mark_saved(&p);
        let old_path = p.tracks[0][0].path.clone();
        let new_path = PathBuf::from("materialized-dialogue.wav");
        p.tracks[0][0].path = new_path.clone();
        let mut rewrites = HashMap::new();
        rewrites.insert(old_path.clone(), new_path.clone());
        h.rewrite_clip_paths(&rewrites);
        h.mark_saved(&p);
        assert!(!h.dirty(&p));
        assert_eq!(h.restore(&mut p, Undo), Some(HERE));
        assert_eq!(p.tracks[0][0].path, new_path);
        assert!(h.dirty(&p));
        assert_eq!(h.restore(&mut p, Redo), Some(HERE));
        assert_eq!(p.tracks[0][0].path, new_path);
        assert!(!h.dirty(&p));
        Ok(())
    }

    #[test]
    fn ab_preview_matches_only_selected_clip_range() {
        let mut p = fixture();
        let mut second = p.tracks[0][0].clone();
        second.at = 30;
        second.source = 33;
        p.tracks[0].push(second);
        p.tracks.push(vec![p.tracks[0][0].clone()]);
        let ab = super::super::dialogue::AbPreview {
            base_revision: p.revision(),
            lane: 0,
            clip_index: 0,
            start_frame: 0,
            end_frame: 30,
            model: rust_video_engine::dialogue::DialoguePreset::Bandit,
            project_b: p.clone(),
            mode_b: true,
        };
        assert!(ab.matches_clip(&p, 0, 10));
        assert!(!ab.matches_clip(&p, 0, 35));
        assert!(!ab.matches_clip(&p, 1, 10));
    }
}
