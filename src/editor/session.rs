//! Restore the same saved baseline on startup and when switching projects.
use super::{HELP, History, Position, Project, ProjectFile, missing_note, typeface};
use anyhow::Result;
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

pub(super) struct Session {
    pub file: ProjectFile,
    pub project: Project,
    pub history: History,
    pub lane: usize,
    pub frame: u32,
    pub missing: HashSet<PathBuf>,
    pub note: String,
}

impl Session {
    pub fn open(path: &Path, smoke: bool) -> Result<Self> {
        let mut project = if smoke {
            Project::open(path)?
        } else {
            Project::open_allowing_missing(path)?
        };
        let mut file = ProjectFile::new(path, &project)?;
        let mut history = History::new(&project);
        let start = Position { lane: 0, frame: 0 };
        let mut position = start;
        let mut note = None;
        if !smoke {
            match file.recovery(&project) {
                Ok(Some(rec)) => {
                    position = Position {
                        lane: rec.lane,
                        frame: rec.frame,
                    };
                    history.record(&mut project, start, position, rec.project);
                    note = Some(
                        concat!(
                            "Recovered unsaved edits    |    S  Save    |    ",
                            "Cmd+Z  Revert to saved    |    Esc twice  Discard"
                        )
                        .into(),
                    );
                }
                Ok(None) => (),
                Err(err) => {
                    note = Some(format!(
                        "Recovery file preserved ({}) | Opened saved project",
                        typeface::ascii_label(&err.to_string())
                    ))
                }
            }
        }
        let missing = project.missing_media().into_iter().collect::<HashSet<_>>();
        let note = note.unwrap_or_else(|| {
            if missing.is_empty() {
                HELP.into()
            } else {
                missing_note(&project)
            }
        });
        Ok(Self {
            file,
            project,
            history,
            lane: position.lane,
            frame: position.frame,
            missing,
            note,
        })
    }
}
