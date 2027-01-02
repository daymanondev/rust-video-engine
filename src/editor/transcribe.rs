//! Non-blocking background job running local `whisper.cpp` automatic captions.
use super::{
    captions::{WhisperLang, WhisperModelUi},
    history::Position,
};
use anyhow::Result;
use rust_video_engine::{
    timeline::{Caption, Project},
    whisper::{self, ModelSpec, ProgressStage, Scope, TranscribeOptions, TranscribeReport},
};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering},
    },
    thread::{self, JoinHandle},
};

#[derive(Clone, Debug, PartialEq)]
struct ClipKey {
    path: PathBuf,
    at: u32,
    source: u32,
    length: u32,
    gain_bits: u32,
    muted: bool,
    audio_only: bool,
}

fn tracks_key(project: &Project) -> Vec<Vec<ClipKey>> {
    project
        .tracks
        .iter()
        .map(|track| {
            track
                .iter()
                .map(|c| ClipKey {
                    path: c.path.clone(),
                    at: c.at,
                    source: c.source,
                    length: c.length,
                    gain_bits: c.gain.to_bits(),
                    muted: c.muted,
                    audio_only: c.audio_only,
                })
                .collect()
        })
        .collect()
}

pub(super) struct Job {
    cancel: Arc<AtomicBool>,
    stage: Arc<AtomicU8>,
    percent: Arc<AtomicU32>,
    base_tracks: Vec<Vec<ClipKey>>,
    base_captions: Vec<Caption>,
    pub cursor: Position,
    pub model: WhisperModelUi,
    worker: Option<JoinHandle<Result<TranscribeReport>>>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

impl Job {
    pub fn start(
        project: Project,
        cursor: Position,
        lang: WhisperLang,
        model: WhisperModelUi,
    ) -> Result<Self> {
        let base_tracks = tracks_key(&project);
        let base_captions = project.captions.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let stage = Arc::new(AtomicU8::new(ProgressStage::PreparingAudio as u8));
        let percent = Arc::new(AtomicU32::new(0));

        let c_flag = cancel.clone();
        let st = stage.clone();
        let pct = percent.clone();
        let opts = TranscribeOptions {
            language: lang.code().into(),
            model: ModelSpec::Preset(model.preset()),
            scope: Scope::Auto,
            ..Default::default()
        };
        let worker = thread::Builder::new()
            .name("whisper-transcribe".into())
            .spawn(move || {
                whisper::transcribe_project(&project, &opts, &c_flag, |s, p| {
                    st.store(s as u8, Ordering::Relaxed);
                    pct.store(p, Ordering::Relaxed);
                })
            })?;
        Ok(Self {
            cancel,
            stage,
            percent,
            base_tracks,
            base_captions,
            cursor,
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

    pub fn status(&self) -> String {
        if self.is_canceling() {
            return "Canceling automatic captions...".into();
        }
        let (stage, pct) = self.ui_progress();
        let label = match ProgressStage::from_u8(stage) {
            ProgressStage::PreparingAudio => "Preparing audio".into(),
            ProgressStage::DownloadingModel => {
                format!("Downloading {} model ({pct}%)", self.model.pill_label())
            }
            ProgressStage::Transcribing => {
                format!("Transcribing ({}, {pct}%)", self.model.pill_label())
            }
        };
        format!("{label}     |     Esc  Cancel")
    }

    pub fn matches_project(&self, project: &Project) -> bool {
        tracks_key(project) == self.base_tracks && project.captions == self.base_captions
    }

    pub fn finish(mut self) -> Result<TranscribeReport> {
        let handle = self
            .worker
            .take()
            .ok_or_else(|| anyhow::anyhow!("Transcription worker missing"))?;
        handle
            .join()
            .map_err(|_| anyhow::anyhow!("Transcription worker failed"))?
    }
}
