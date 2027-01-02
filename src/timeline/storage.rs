//! Shared project persistence for the editor, CLI and MCP.
use super::*;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::Write,
};

/// A snapshot of the on-disk revision and the recovery file this writer owns.
pub struct ProjectFile {
    path: PathBuf,
    revision: String,
    recovery: Option<[u8; 32]>,
}

impl ProjectFile {
    pub fn new(path: &Path, saved: &Project) -> Result<Self> {
        Ok(Self {
            path: path.canonicalize()?,
            revision: saved.revision(),
            recovery: None,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    // Lock the stable directory inode. An atomic rename replaces the project
    // inode, so a lock on the project itself would leave a race between writers.
    fn lock_revision(&self) -> Result<File> {
        let lock = File::open(self.path.parent().context("Missing project directory")?)?;
        lock.lock()?;
        let (_, saved) = Project::parse_at(&self.path)?;
        ensure!(
            saved.revision() == self.revision,
            "Revision mismatch. Reopen the project before saving"
        );
        Ok(lock)
    }

    fn recovery_hash(&self) -> Result<Option<[u8; 32]>> {
        let path = Project::autosave_path(&self.path);
        ensure!(!path.is_symlink(), "Refusing to modify a linked autosave");
        match fs::read(path) {
            Ok(data) => Ok(Some(Sha256::digest(data).into())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    fn lock_for_write(&self) -> Result<File> {
        let lock = self.lock_revision()?;
        ensure!(
            self.recovery_hash()? == self.recovery,
            "Pending or changed autosave. Reopen the project or use timeline recover before editing in place"
        );
        Ok(lock)
    }

    /// Adopt only an autosave that was successfully read against this base.
    pub fn recovery(&mut self, saved: &Project) -> Result<Option<Recovered>> {
        ensure!(saved.revision() == self.revision, "Revision mismatch");
        let _lock = self.lock_revision()?;
        ensure!(
            !Project::autosave_path(&self.path).is_symlink(),
            "Refusing to modify a linked autosave"
        );
        let recovered = Project::read_autosave(&self.path, saved)?;
        self.recovery = self.recovery_hash()?;
        Ok(recovered)
    }

    pub fn autosave(
        &mut self,
        saved: &Project,
        current: &Project,
        lane: usize,
        frame: u32,
    ) -> Result<()> {
        ensure!(saved.revision() == self.revision, "Revision mismatch");
        let _lock = self.lock_for_write()?;
        Project::persist_autosave(&self.path, saved, current, lane, frame)?;
        self.recovery = self.recovery_hash()?;
        Ok(())
    }

    pub fn discard(&mut self) -> Result<()> {
        if self.recovery.is_some() {
            let _lock = self.lock_for_write()?;
            Project::delete_sidecar(&self.path)?;
            self.recovery = None;
        }
        Ok(())
    }

    pub fn save(&mut self, project: &Project) -> Result<()> {
        project.check_present_media()?;
        let _lock = self.lock_for_write()?;
        project.persist(&self.path, true)?;
        self.revision = project.revision();
        if self.recovery.take().is_some() {
            Project::delete_sidecar(&self.path)
                .context("Project saved but autosave cleanup failed")?;
        }
        Ok(())
    }
}

impl Project {
    fn parse_at(path: &Path) -> Result<(PathBuf, Self)> {
        let path = path.canonicalize()?;
        let mut project: Self = serde_json::from_reader(std::fs::File::open(&path)?)?;
        let base_dir = path.parent().unwrap();
        for c in project.tracks.iter_mut().flatten() {
            c.path = resolve_clip_path(base_dir, &c.path)?;
        }
        Ok((path, project))
    }

    pub fn open(path: &Path) -> Result<Self> {
        let (_, project) = Self::parse_at(path)?;
        project.check_media()?;
        Ok(project)
    }

    pub fn open_allowing_missing(path: &Path) -> Result<Self> {
        let (_, project) = Self::parse_at(path)?;
        project.check_present_media()?;
        Ok(project)
    }

    fn relativize(&self, dir: &Path, forbid: Option<&Path>) -> Result<Self> {
        let mut copy = self.clone();
        for c in copy.tracks.iter_mut().flatten() {
            let source = resolve_clip_path(dir, &c.path)?;
            if let Some(out_file) = forbid {
                ensure!(source != out_file, "Cannot replace source media");
            }
            c.path = pathdiff::diff_paths(&source, dir).context("Cannot make relative path")?;
        }
        Ok(copy)
    }

    pub fn autosave_path(path: &Path) -> PathBuf {
        let mut name = path.as_os_str().to_owned();
        name.push(".autosave");
        PathBuf::from(name)
    }

    /// Explicitly discard a recovery file belonging to the current revision.
    /// Editors should use the existing ProjectFile to also check ownership.
    pub fn remove_autosave(path: &Path) -> Result<bool> {
        let saved = Self::open_allowing_missing(path)?;
        let mut file = ProjectFile::new(path, &saved)?;
        let existed = Self::autosave_path(file.path()).try_exists()?;
        file.recovery(&saved)?;
        file.discard()?;
        Ok(existed)
    }

    fn delete_sidecar(path: &Path) -> Result<bool> {
        let sidecar = Self::autosave_path(path);
        match std::fs::remove_file(&sidecar) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    pub fn write_autosave(
        path: &Path,
        saved: &Self,
        current: &Self,
        lane: usize,
        frame: u32,
    ) -> Result<()> {
        let mut file = ProjectFile::new(path, saved)?;
        file.recovery(saved)?;
        file.autosave(saved, current, lane, frame)
    }

    fn persist_autosave(
        path: &Path,
        saved: &Self,
        current: &Self,
        lane: usize,
        frame: u32,
    ) -> Result<()> {
        ensure!(
            path.extension().is_some_and(|s| s == "rvt"),
            "Expected a .rvt project"
        );
        if current == saved {
            Self::delete_sidecar(path)?;
            return Ok(());
        }
        saved.validate()?;
        current.validate()?;
        let dir = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
            .canonicalize()?;
        let payload = Autosave {
            version: 1,
            base: saved.relativize(&dir, None)?,
            project: current.relativize(&dir, None)?,
            lane,
            frame,
        };
        let mut file = tempfile::NamedTempFile::new_in(&dir)?;
        serde_json::to_writer_pretty(&mut file, &payload)?;
        writeln!(file)?;
        file.as_file().sync_all()?;
        file.persist(Self::autosave_path(path))?;
        Ok(())
    }

    pub fn load_autosave(path: &Path, saved: &Self) -> Result<Option<Recovered>> {
        ProjectFile::new(path, saved)?.recovery(saved)
    }

    fn read_autosave(path: &Path, saved: &Self) -> Result<Option<Recovered>> {
        let path = path.canonicalize()?;
        let sidecar = Self::autosave_path(&path);
        if !sidecar.is_file() {
            return Ok(None);
        }
        let mut data: Autosave = serde_json::from_reader(std::fs::File::open(&sidecar)?)?;
        ensure!(data.version == 1, "Unsupported autosave version");
        let base_dir = path.parent().unwrap();
        for c in data.base.tracks.iter_mut().flatten() {
            c.path = resolve_clip_path(base_dir, &c.path)?;
        }
        for c in data.project.tracks.iter_mut().flatten() {
            c.path = resolve_clip_path(base_dir, &c.path)?;
        }
        data.project.check_present_media()?;
        ensure!(
            &data.base == saved,
            "Autosave belongs to a different saved revision"
        );
        if &data.project == saved {
            let _ = Self::delete_sidecar(&path);
            return Ok(None);
        }
        let lane = data.lane.min(data.project.tracks.len() - 1);
        let frame = data.frame.min(data.project.info().frames - 1);
        Ok(Some(Recovered {
            project: data.project,
            lane,
            frame,
        }))
    }

    pub fn recover(path: &Path) -> Result<()> {
        let saved = Self::open_allowing_missing(path)?;
        let mut file = ProjectFile::new(path, &saved)?;
        let rec = file
            .recovery(&saved)?
            .with_context(|| format!("No matching autosave for {}", path.display()))?;
        let mut recovered_proj = rec.project;
        let mut wavs = crate::dialogue::PublishedWavs::default();
        wavs.materialize_project_dialogue(&mut recovered_proj, file.path())?;
        file.save(&recovered_proj)?;
        wavs.commit();
        Ok(())
    }

    pub fn save(&self, path: &Path, replace: bool) -> Result<()> {
        if replace && path.try_exists()? {
            let base = Self::open_allowing_missing(path)?;
            return ProjectFile::new(path, &base)?.save(self);
        }
        self.check_media()?;
        self.persist(path, false)
    }

    fn persist(&self, path: &Path, replace: bool) -> Result<()> {
        ensure!(
            path.extension().is_some_and(|s| s == "rvt"),
            "Expected a .rvt project"
        );
        let dir = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
            .canonicalize()?;
        let forbid = dir.join(path.file_name().unwrap());
        let copy = self.relativize(&dir, Some(&forbid))?;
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

/// Suggest a filename only. Every writer must still publish without overwriting.
pub fn output_path(project: &Path, suffix: &str, ext: &str) -> Result<PathBuf> {
    let stem = project.file_stem().context("Missing project name")?;
    for n in 1..=9999 {
        let mut name = stem.to_owned();
        name.push(suffix);
        if n > 1 {
            name.push(format!("-{n}"));
        }
        name.push(format!(".{ext}"));
        let path = project.with_file_name(name);
        if !path.is_symlink() && !path.try_exists()? {
            return Ok(path);
        }
    }
    anyhow::bail!("Too many outputs in the project folder")
}
