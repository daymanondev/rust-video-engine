//! Non-blocking background job running local `whisper.cpp` automatic captions.
use super::{
    captions::{CaptionEdit, ModelControls, ModelPreset, WhisperLang},
    history::Position,
};
use anyhow::Result;
use rust_video_engine::{
    timeline::Project,
    whisper::{self, ModelSpec, ProgressStage, Scope, TranscribeOptions, TranscribeReport},
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering},
    },
    thread::{self, JoinHandle},
};

pub(super) enum Completion {
    Canceled,
    Stale,
    Ready(TranscribeReport),
}

pub(super) struct Job {
    cancel: Arc<AtomicBool>,
    stage: Arc<AtomicU8>,
    percent: Arc<AtomicU32>,
    base_revision: String,
    pub cursor: Position,
    pub model: ModelPreset,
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
        model: ModelPreset,
    ) -> Result<Self> {
        let base_revision = project.revision();
        let cancel = Arc::new(AtomicBool::new(false));
        let stage = Arc::new(AtomicU8::new(ProgressStage::PreparingAudio as u8));
        let percent = Arc::new(AtomicU32::new(0));

        let c_flag = cancel.clone();
        let st = stage.clone();
        let pct = percent.clone();
        let opts = TranscribeOptions {
            language: lang.code().into(),
            model: ModelSpec::Preset(model),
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
            base_revision,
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

    pub fn finish(mut self, project: &Project, edit: Option<&CaptionEdit>) -> Result<Completion> {
        // Cancellation wins even after inference, before editor publication.
        if self.is_canceling() {
            return Ok(Completion::Canceled);
        }
        if edit.is_some() || project.revision() != self.base_revision {
            return Ok(Completion::Stale);
        }
        let handle = self
            .worker
            .take()
            .ok_or_else(|| anyhow::anyhow!("Transcription worker missing"))?;
        handle
            .join()
            .map_err(|_| anyhow::anyhow!("Transcription worker failed"))?
            .map(Completion::Ready)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_video_engine::timeline::GainPoint;
    use std::time::{Duration, Instant};

    #[test]
    #[ignore = "requires VIDEO_SAMPLE with speech, Metal and Whisper Turbo"]
    fn completed_transcription_respects_editor_changes_and_late_cancel() -> Result<()> {
        let source = std::env::var_os("VIDEO_SAMPLE").unwrap();
        let mut project = Project::demo(std::path::Path::new(&source), 1, 120, false)?;
        project.add_caption(0, 20, "Original")?;
        project.hide_captions = true;
        let run = || -> Result<Job> {
            let job = Job::start(
                project.clone(),
                Position { lane: 0, frame: 0 },
                WhisperLang::Auto,
                ModelPreset::Turbo,
            )?;
            let started = Instant::now();
            while !job.finished() {
                anyhow::ensure!(
                    started.elapsed() < Duration::from_secs(60),
                    "Transcription timed out"
                );
                thread::sleep(Duration::from_millis(10));
            }
            Ok(job)
        };
        use super::super::history::{Direction, History};
        let Completion::Ready(report) = run()?.finish(&project, None)? else {
            anyhow::bail!("Expected generated captions")
        };
        let mut current = project.clone();
        let mut history = History::new(&current);
        let pos = Position { lane: 0, frame: 0 };
        assert_eq!(
            history.record_transcription(&mut current, pos, report.captions)?,
            Some(pos)
        );
        assert!(!current.captions.is_empty() && !current.hide_captions);
        let generated = current.clone();
        assert_eq!(history.restore(&mut current, Direction::Undo), Some(pos));
        assert!(current == project && !history.available(Direction::Undo));
        assert_eq!(history.restore(&mut current, Direction::Redo), Some(pos));
        assert!(current == generated);

        let late = run()?;
        late.cancel();
        assert!(matches!(late.finish(&project, None)?, Completion::Canceled));
        let mut edit = CaptionEdit::new_cue(0, 30);
        edit.draft = "Typing".into();
        assert!(matches!(
            run()?.finish(&project, Some(&edit))?,
            Completion::Stale
        ));
        let mut ducked = project.clone();
        ducked.tracks[0][0].envelope.push(GainPoint {
            source: 0,
            gain: 0.4,
        });
        assert!(matches!(run()?.finish(&ducked, None)?, Completion::Stale));
        Ok(())
    }
}
