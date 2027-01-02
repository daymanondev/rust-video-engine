//! Interactive live Cut Preview state for caption-driven and silence-stripping
//! ripple cuts in the macOS timeline editor.
use super::history::Position;
use anyhow::{Context, Result};
use rust_video_engine::timeline::{Project, cuts::SilenceOptions};

const PREVIEW_LEAD_SEC: f64 = 1.5;
const SILENCE_TAIL_SEC: f64 = 4.5;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum SilencePreset {
    Fast03,
    #[default]
    Normal05,
    Relaxed08,
    Long10,
}

impl SilencePreset {
    pub fn min_silence_sec(self) -> f64 {
        match self {
            Self::Fast03 => 0.3,
            Self::Normal05 => 0.5,
            Self::Relaxed08 => 0.8,
            Self::Long10 => 1.0,
        }
    }

    pub fn pill_label(self) -> &'static str {
        match self {
            Self::Fast03 => "Pause: 0.3s",
            Self::Normal05 => "Pause: 0.5s",
            Self::Relaxed08 => "Pause: 0.8s",
            Self::Long10 => "Pause: 1.0s",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Fast03 => Self::Normal05,
            Self::Normal05 => Self::Relaxed08,
            Self::Relaxed08 => Self::Long10,
            Self::Long10 => Self::Fast03,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CutKind {
    Caption { index: usize },
    Silence { count: usize },
}

pub(super) struct CutPreview {
    pub base_revision: String,
    pub kind: CutKind,
    pub ranges: Vec<(u32, u32)>,
    pub seams: Vec<u32>,
    pub removed_sec: f64,
    pub project_after: Project,
    pub preview_cut: bool,
    pub before_pos: Position,
    pub after_pos: Position,
    pub window_cut: (u32, u32),
    pub window_orig: (u32, u32),
}

impl CutPreview {
    fn from_report(
        base: &Project,
        after: Project,
        kind: CutKind,
        report: rust_video_engine::timeline::cuts::CutReport,
        before_pos: Position,
    ) -> Self {
        let fps = base.info().fps().max(1.0);
        let lead = (PREVIEW_LEAD_SEC * fps).round().max(1.0) as u32;
        let tail = match kind {
            CutKind::Caption { .. } => lead,
            CutKind::Silence { .. } => (SILENCE_TAIL_SEC * fps).round().max(1.0) as u32,
        };
        let first = &report.ranges[0];
        let after_frames = after.info().frames;
        let before_frames = base.info().frames;
        let seam = first.mapped_frame.min(after_frames.saturating_sub(1));
        let cut_s = seam.saturating_sub(lead);
        let cut_e = seam
            .saturating_add(tail)
            .min(after_frames)
            .max(cut_s.saturating_add(1));
        let orig_s = first.start_frame.saturating_sub(lead);
        let orig_e = first
            .end_frame
            .saturating_add(tail)
            .min(before_frames)
            .max(orig_s.saturating_add(1));
        let after_pos = Position {
            lane: before_pos.lane.min(after.tracks.len().saturating_sub(1)),
            frame: seam,
        };
        let ranges = report
            .ranges
            .iter()
            .map(|r| (r.start_frame, r.end_frame))
            .collect();
        let seams = report.ranges.iter().map(|r| r.mapped_frame).collect();
        Self {
            base_revision: base.revision(),
            kind,
            ranges,
            seams,
            removed_sec: report.duration_removed_sec,
            project_after: after,
            preview_cut: true,
            before_pos,
            after_pos,
            window_cut: (cut_s, cut_e),
            window_orig: (orig_s, orig_e),
        }
    }

    pub fn for_caption(project: &Project, index: usize, before_pos: Position) -> Result<Self> {
        let mut draft = project.clone();
        let report = draft.cut_caption_index(index, false)?;
        let _ = report
            .ranges
            .first()
            .context("Caption cut produced no ranges")?;
        Ok(Self::from_report(
            project,
            draft,
            CutKind::Caption { index },
            report,
            before_pos,
        ))
    }

    pub fn for_silence(
        project: &Project,
        preset: SilencePreset,
        before_pos: Position,
    ) -> Result<Option<Self>> {
        let opts = SilenceOptions {
            min_silence_sec: preset.min_silence_sec(),
            ..SilenceOptions::default()
        };
        let mut draft = project.clone();
        let report = draft.strip_silence(&opts)?;
        if report.ranges.is_empty() {
            return Ok(None);
        }
        let count = report.ranges.len();
        Ok(Some(Self::from_report(
            project,
            draft,
            CutKind::Silence { count },
            report,
            before_pos,
        )))
    }

    pub fn matches(&self, project: &Project) -> bool {
        project.revision() == self.base_revision
    }

    pub fn active_window(&self) -> (u32, u32) {
        if self.preview_cut {
            self.window_cut
        } else {
            self.window_orig
        }
    }

    pub fn cue_index(&self) -> Option<usize> {
        match self.kind {
            CutKind::Caption { index } => Some(index),
            CutKind::Silence { .. } => None,
        }
    }

    pub fn status(&self) -> String {
        let mode = if self.preview_cut {
            "B: After Cut"
        } else {
            "A: Original"
        };
        match self.kind {
            CutKind::Caption { index } => format!(
                "Cut Cue #{} (-{:.1}s) [{mode}]     |     A  Toggle A/B     |     Enter / U  Apply     |     Esc  Cancel",
                index + 1,
                self.removed_sec
            ),
            CutKind::Silence { count } => format!(
                "Cut {count} Pause{} (-{:.1}s) [{mode}]     |     A  Toggle A/B     |     Enter / L  Apply     |     Esc  Cancel",
                if count == 1 { "" } else { "s" },
                self.removed_sec
            ),
        }
    }

    pub fn commit_label(&self) -> String {
        match self.kind {
            CutKind::Caption { index } => {
                format!("Cut caption #{} (-{:.1}s)", index + 1, self.removed_sec)
            }
            CutKind::Silence { count } => format!(
                "Stripped {count} silent pause{} (-{:.1}s)",
                if count == 1 { "" } else { "s" },
                self.removed_sec
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::history::{Direction, History};
    use rust_video_engine::timeline::Caption;

    fn sample_project() -> Project {
        serde_json::from_str(
            r#"{
            "version":1,"size":[640,360],"rate":[30,1],
            "tracks":[[{"path":"a.mp4","at":0,"source":0,"length":180,
                "gain":1.0,"opacity":1.0,"rect":[0,0,1,1],"audio_only":false}]],
            "captions":[
                {"at":0,"length":60,"text":"First"},
                {"at":60,"length":60,"text":"Remove this"},
                {"at":120,"length":60,"text":"Last"}
            ]
        }"#,
        )
        .unwrap()
    }

    #[test]
    fn cut_preview_toggles_ab_and_commits_in_one_undo_step() -> Result<()> {
        let mut p = sample_project();
        let original = p.clone();
        let before = Position { lane: 0, frame: 75 };
        let mut cp = CutPreview::for_caption(&p, 1, before)?;
        assert!(cp.matches(&p));
        assert!(cp.preview_cut);
        assert_eq!(cp.project_after.info().frames, 120);
        assert_eq!(cp.seams, vec![60]);
        assert!(cp.status().contains("B: After Cut"));
        assert_eq!(cp.active_window(), (15, 105));

        cp.preview_cut = false;
        assert!(cp.status().contains("A: Original"));
        assert_eq!(cp.active_window(), (15, 165));

        // Commit as a single undoable step.
        let mut history = History::new(&p);
        let after = history
            .record(&mut p, cp.before_pos, cp.after_pos, cp.project_after)
            .expect("expected recorded cut");
        assert_eq!(p.info().frames, 120);
        assert_eq!(p.captions.len(), 2);
        assert_eq!(after.frame, 60);
        assert_eq!(
            p.captions[1],
            Caption {
                at: 60,
                length: 60,
                text: "Last".into()
            }
        );

        let undone = history.restore(&mut p, Direction::Undo).unwrap();
        assert_eq!(undone, before);
        assert_eq!(p, original);
        let redone = history.restore(&mut p, Direction::Redo).unwrap();
        assert_eq!(redone, after);
        assert_eq!(p.info().frames, 120);
        Ok(())
    }
}
