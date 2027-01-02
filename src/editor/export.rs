use super::history::Position;
use anyhow::{Result, ensure};
use rust_video_engine::timeline::{Project, ProjectFile, mp4};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    thread::{self, JoinHandle},
};

fn destination(project: &Path) -> Result<PathBuf> {
    rust_video_engine::timeline::output_path(project, "-export", "mp4")
}

#[derive(Default)]
struct Progress {
    cancel: AtomicBool,
    frames: AtomicU32,
}

pub(super) struct Job {
    progress: Arc<Progress>,
    total: u32,
    worker: JoinHandle<Result<(PathBuf, mp4::ExportMode)>>,
}

impl Job {
    pub fn start(
        project: Project,
        file: &mut ProjectFile,
        saved: &Project,
        cursor: Position,
    ) -> Result<Self> {
        let output = destination(file.path())?;
        if &project != saved {
            file.autosave(saved, &project, cursor.lane, cursor.frame)?;
        }
        let total = project.info().frames;
        let progress = Arc::<Progress>::default();
        let state = progress.clone();
        let worker = thread::Builder::new()
            .name("mp4-export".into())
            .spawn(move || {
                let report = mp4::export_with_report(&project, &output, |done| {
                    ensure!(!state.cancel.load(Ordering::Relaxed), "Export canceled");
                    state.frames.store(done, Ordering::Relaxed);
                    Ok(())
                })?;
                Ok((output, report.mode))
            })?;
        Ok(Self {
            progress,
            total,
            worker,
        })
    }

    pub fn cancel(&self) {
        self.progress.cancel.store(true, Ordering::Relaxed);
    }

    pub fn finished(&self) -> bool {
        self.worker.is_finished()
    }

    pub fn status(&self) -> String {
        if self.progress.cancel.load(Ordering::Relaxed) {
            return "Canceling export...".into();
        }
        let done = self.progress.frames.load(Ordering::Relaxed);
        let step = match done {
            0 => "Preparing audio and video".into(),
            n if n == self.total => "Finishing file".into(),
            _ => format!(
                "{}%    {done} / {} frames",
                u64::from(done) * 100 / u64::from(self.total),
                self.total
            ),
        };
        format!("Exporting MP4     |     {step}     |     Esc  Cancel")
    }

    pub fn finish(self) -> String {
        match self.worker.join() {
            Ok(Ok((path, mp4::ExportMode::StreamCopy))) => format!(
                "Exported (fast streamcopy)     |     {}",
                super::typeface::ascii_label(&path.file_name().unwrap().to_string_lossy())
            ),
            Ok(Ok((path, mp4::ExportMode::Render))) => format!(
                "Exported to project folder     |     {}",
                super::typeface::ascii_label(&path.file_name().unwrap().to_string_lossy())
            ),
            Ok(Err(err)) => super::typeface::ascii_label(&err.to_string()),
            Err(_) => "MP4 export worker failed".into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context;

    #[test]
    #[ignore = "requires VIDEO_SAMPLE, Metal and FFmpeg"]
    fn export_job_includes_unsaved_cuts() -> Result<()> {
        let source = std::env::var_os("VIDEO_SAMPLE").context("Set VIDEO_SAMPLE")?;
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("cut.rvt");
        let mut project = Project::demo(Path::new(&source), 1, 30, false)?;
        project.save(&path, false)?;
        let saved = project.clone();
        let mut file = ProjectFile::new(&path, &saved)?;
        let cursor = Position { lane: 0, frame: 8 };
        project.tracks[0][0].length = 12;
        let job = Job::start(project.clone(), &mut file, &saved, cursor)?;
        let recovery = Project::load_autosave(&path, &saved)?.expect("Autosave before export");
        assert_eq!(recovery.project, project);
        assert_eq!(recovery.frame, cursor.frame);
        assert!(job.finish().contains("cut-export.mp4"));
        assert_eq!(Project::open(&path)?.info().frames, 30);
        let movie = Project::from_video(&dir.path().join("cut-export.mp4"))?;
        assert_eq!(movie.info().frames, 12);
        let canceled = Job::start(project, &mut file, &saved, cursor)?;
        canceled.cancel();
        assert_eq!(canceled.finish(), "Export canceled");
        assert!(!dir.path().join("cut-export-2.mp4").exists());
        Ok(())
    }

    #[test]
    fn exports_keep_existing_files_and_project_name() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let project = dir.path().join("My cut.v2.rvt");
        let first = destination(&project)?;
        assert_eq!(first, dir.path().join("My cut.v2-export.mp4"));
        std::fs::write(&first, "previous")?;
        assert_eq!(
            destination(&project)?,
            dir.path().join("My cut.v2-export-2.mp4")
        );
        assert_eq!(std::fs::read(first)?, b"previous");
        Ok(())
    }
}
