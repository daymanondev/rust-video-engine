//! Non-blocking background job and 10-second A/B preview state for local
//! AI dialogue isolation ("Keep Voice").
use anyhow::{Result, anyhow};
use rust_video_engine::{
    dialogue::{self, DialoguePreset, IsolateReport, ModelSpec, ProgressStage},
    timeline::Project,
};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering},
    },
    thread::{self, JoinHandle},
};

pub(super) trait DialogueModelUi {
    fn label(self) -> &'static str;
    fn next(self) -> Self;
}

impl DialogueModelUi for DialoguePreset {
    fn label(self) -> &'static str {
        match self {
            Self::Bandit => "Bandit v2",
            Self::Vocals => "UVR Voc-FT",
        }
    }

    fn next(self) -> Self {
        match self {
            Self::Bandit => Self::Vocals,
            Self::Vocals => Self::Bandit,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Preview10s {
        lane: usize,
        clip_index: usize,
        start_frame: u32,
        end_frame: u32,
    },
    FullClip {
        lane: usize,
        clip_index: usize,
        frame: u32,
    },
}

pub(super) enum Completion {
    Canceled,
    Stale,
    Ready { kind: Kind, report: IsolateReport },
}

pub(super) struct Job {
    cancel: Arc<AtomicBool>,
    stage: Arc<AtomicU8>,
    percent: Arc<AtomicU32>,
    base_revision: String,
    pub kind: Kind,
    pub model: DialoguePreset,
    worker: Option<JoinHandle<Result<IsolateReport>>>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

impl Job {
    pub fn start(project: Project, kind: Kind, model: DialoguePreset) -> Result<Self> {
        let base_revision = project.revision();
        let cancel = Arc::new(AtomicBool::new(false));
        let stage = Arc::new(AtomicU8::new(ProgressStage::PreparingAudio as u8));
        let percent = Arc::new(AtomicU32::new(0));
        let (lane, clip_index, frame_range) = match kind {
            Kind::Preview10s {
                lane,
                clip_index,
                start_frame,
                end_frame,
            } => (lane, clip_index, Some((start_frame, end_frame))),
            Kind::FullClip {
                lane, clip_index, ..
            } => (lane, clip_index, None),
        };
        let c_flag = cancel.clone();
        let st = stage.clone();
        let pct = percent.clone();
        let spec = ModelSpec::Preset(model);
        let worker = thread::Builder::new()
            .name("dialogue-isolate".into())
            .spawn(move || {
                dialogue::isolate_clip_range(
                    &project,
                    lane,
                    clip_index,
                    frame_range,
                    &spec,
                    &c_flag,
                    |s, p| {
                        st.store(s as u8, Ordering::Relaxed);
                        pct.store(p, Ordering::Relaxed);
                    },
                )
            })?;
        Ok(Self {
            cancel,
            stage,
            percent,
            base_revision,
            kind,
            model,
            worker: Some(worker),
        })
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }

    pub fn is_canceling(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }

    pub fn finished(&self) -> bool {
        self.worker.as_ref().is_none_or(JoinHandle::is_finished)
    }

    pub fn ui_progress(&self) -> (u8, u32) {
        (
            self.stage.load(Ordering::Relaxed),
            self.percent.load(Ordering::Relaxed),
        )
    }

    pub fn button_label(&self) -> String {
        if self.is_canceling() {
            return "Cancel...".into();
        }
        let (stage, pct) = self.ui_progress();
        match ProgressStage::from_u8(stage) {
            ProgressStage::DownloadingModel => format!("Model {pct}%"),
            ProgressStage::PreparingAudio => "Prep...".into(),
            ProgressStage::Isolating => format!("Voice {pct}%"),
        }
    }

    pub fn status(&self) -> String {
        if self.is_canceling() {
            return "Canceling dialogue isolation...".into();
        }
        let (stage, pct) = self.ui_progress();
        let scope = match self.kind {
            Kind::Preview10s { .. } => "10s preview",
            Kind::FullClip { .. } => "full clip",
        };
        let label = match ProgressStage::from_u8(stage) {
            ProgressStage::PreparingAudio => format!("Preparing audio ({scope})"),
            ProgressStage::DownloadingModel => {
                format!("Downloading {} ({pct}%)", self.model.label())
            }
            ProgressStage::Isolating => {
                format!(
                    "Isolating dialogue ({scope}, {}, {pct}%)",
                    self.model.label()
                )
            }
        };
        format!("{label}     |     Esc  Cancel")
    }

    pub fn finish(mut self, project: &Project) -> Result<Completion> {
        if self.is_canceling() {
            return Ok(Completion::Canceled);
        }
        if project.revision() != self.base_revision {
            return Ok(Completion::Stale);
        }
        let handle = self
            .worker
            .take()
            .ok_or_else(|| anyhow!("Dialogue isolation worker missing"))?;
        let report = handle
            .join()
            .map_err(|_| anyhow!("Dialogue isolation worker failed"))??;
        Ok(Completion::Ready {
            kind: self.kind,
            report,
        })
    }
}

pub(super) struct AbPreview {
    pub base_revision: String,
    pub lane: usize,
    pub clip_index: usize,
    pub start_frame: u32,
    pub end_frame: u32,
    pub model: DialoguePreset,
    pub _wav_path: PathBuf,
    pub project_b: Project,
    pub mode_b: bool,
}

impl AbPreview {
    pub fn from_report(
        project: &Project,
        lane: usize,
        clip_index: usize,
        model: DialoguePreset,
        report: IsolateReport,
    ) -> Result<Self> {
        let project_b = project.preview_isolated_dialogue(
            lane,
            clip_index,
            report.start_frame,
            report.end_frame,
            report.wav_path.clone(),
        )?;
        Ok(Self {
            base_revision: project.revision(),
            lane,
            clip_index,
            start_frame: report.start_frame,
            end_frame: report.end_frame,
            model,
            _wav_path: report.wav_path,
            project_b,
            mode_b: true,
        })
    }

    pub fn matches(&self, project: &Project) -> bool {
        project.revision() == self.base_revision
    }

    pub fn matches_clip(&self, project: &Project, lane: usize, frame: u32) -> bool {
        self.matches(project)
            && self.lane == lane
            && project
                .tracks
                .get(self.lane)
                .and_then(|t| t.get(self.clip_index))
                .is_some_and(|c| c.contains(frame))
    }

    pub fn status(&self) -> String {
        let tag = if self.mode_b {
            "B: Dialogue"
        } else {
            "A: Original"
        };
        let dur =
            ((f64::from(self.end_frame - self.start_frame) / self.fps()) * 10.0).round() / 10.0;
        format!(
            "{dur:.1}s Preview [{tag}]     |     A  Toggle A/B     |     V  Apply Voice     |     Esc  Dismiss"
        )
    }

    fn fps(&self) -> f64 {
        self.project_b.info().fps().max(1.0)
    }
}
