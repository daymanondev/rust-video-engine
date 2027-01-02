use super::{
    ProgressStage, file_fingerprint, hex_digest,
    process::{configure_process_group, kill_process_tree},
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::Duration,
};

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ModelPreset {
    Base,
    Small,
    #[default]
    Turbo,
}

impl ModelPreset {
    pub const ALL: [Self; 3] = [Self::Base, Self::Small, Self::Turbo];

    pub fn id(self) -> &'static str {
        match self {
            Self::Base => "base",
            Self::Small => "small",
            Self::Turbo => "turbo",
        }
    }

    pub fn filename(self) -> &'static str {
        match self {
            Self::Base => "ggml-base-q5_1.bin",
            Self::Small => "ggml-small-q5_1.bin",
            Self::Turbo => "ggml-large-v3-turbo-q5_0.bin",
        }
    }

    pub fn size_bytes(self) -> u64 {
        match self {
            Self::Base => 59_707_625,
            Self::Small => 190_085_487,
            Self::Turbo => 574_041_195,
        }
    }

    pub fn sha256(self) -> &'static str {
        match self {
            Self::Base => "422f1ae452ade6f30a004d7e5c6a43195e4433bc370bf23fac9cc591f01a8898",
            Self::Small => "ae85e4a935d7a567bd102fe55afc16bb595bdb618e11b2fc7591bc08120411bb",
            Self::Turbo => "394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2",
        }
    }

    pub fn url(self) -> String {
        format!(
            "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/{}",
            self.filename()
        )
    }

    pub fn is_installed(self) -> bool {
        let path = model_dir().join(self.filename());
        has_valid_model_file(&path, Some(self.size_bytes()))
    }
}

pub const SILERO_VAD_FILENAME: &str = "ggml-silero-v6.2.0.bin";
pub const SILERO_VAD_SIZE_BYTES: u64 = 885_098;
pub const SILERO_VAD_SHA256: &str =
    "2aa269b785eeb53a82983a20501ddf7c1d9c48e33ab63a41391ac6c9f7fb6987";
pub const SILERO_VAD_URL: &str =
    "https://huggingface.co/ggml-org/whisper-vad/resolve/main/ggml-silero-v6.2.0.bin";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModelSpec {
    Preset(ModelPreset),
    Custom(PathBuf),
}

impl Default for ModelSpec {
    fn default() -> Self {
        Self::Preset(ModelPreset::Turbo)
    }
}

impl ModelSpec {
    pub(crate) fn is_path(raw: &str) -> bool {
        let s = raw.trim();
        s.ends_with(".bin") || s.contains('/') || s.contains('\\')
    }

    pub fn parse(raw: &str) -> Result<Self> {
        let s = raw.trim();
        ensure!(!s.is_empty(), "Whisper model cannot be empty");
        match s.to_ascii_lowercase().as_str() {
            "turbo" | "large-v3-turbo" | "large-v3-turbo-q5_0" => {
                Ok(Self::Preset(ModelPreset::Turbo))
            }
            "small" | "small-q5_1" => Ok(Self::Preset(ModelPreset::Small)),
            "base" | "base-q5_1" => Ok(Self::Preset(ModelPreset::Base)),
            _ if Self::is_path(s) => Ok(Self::Custom(PathBuf::from(s))),
            _ => bail!("Unknown whisper model '{s}'. Use base, small, turbo, or a .bin path"),
        }
    }

    pub fn from_env_or_default() -> Result<Self> {
        match std::env::var("RVE_WHISPER_MODEL") {
            Ok(val) if !val.trim().is_empty() => Self::parse(&val),
            _ => Ok(Self::default()),
        }
    }

    pub fn label(&self) -> String {
        match self {
            Self::Preset(p) => p.id().to_owned(),
            Self::Custom(p) => p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| p.display().to_string()),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ModelStatus {
    pub id: String,
    pub filename: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub installed: bool,
    pub path: PathBuf,
}

pub fn model_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("RVE_WHISPER_MODEL_DIR").filter(|s| !s.is_empty()) {
        return PathBuf::from(dir);
    }
    if let Some(home) = std::env::var_os("HOME").filter(|s| !s.is_empty()) {
        return PathBuf::from(home).join("Library/Caches/bee-editor/whisper");
    }
    std::env::temp_dir().join("rust-video-engine-whisper-models")
}

pub fn model_statuses() -> Vec<ModelStatus> {
    let dir = model_dir();
    ModelPreset::ALL
        .into_iter()
        .map(|preset| {
            let path = dir.join(preset.filename());
            let installed = has_valid_model_file(&path, Some(preset.size_bytes()));
            ModelStatus {
                id: preset.id().into(),
                filename: preset.filename().into(),
                size_bytes: preset.size_bytes(),
                sha256: preset.sha256().into(),
                installed,
                path,
            }
        })
        .collect()
}

fn has_ggml_magic(path: &Path) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 4];
    if file.read_exact(&mut magic).is_err() {
        return false;
    }
    // whisper.cpp GGML models use little-endian 0x67676d6c ("lmgg"), older "ggml", or "GGUF".
    matches!(&magic, b"lmgg" | b"ggml" | b"GGUF" | b"ggjt" | b"ggmf")
}

pub(super) fn has_valid_model_file(path: &Path, expected_size: Option<u64>) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    match expected_size {
        Some(expected) if meta.len() != expected => return false,
        None if meta.len() < 1024 => return false,
        _ => {}
    }
    has_ggml_magic(path)
}

fn sha256_file_hex(path: &Path, cancel: &AtomicBool) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        super::check_cancel(cancel)?;
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex_digest(hasher.finalize()))
}

fn download_verified_artifact(
    url: &str,
    target: &Path,
    expected_size: u64,
    expected_sha256: &str,
    cancel: &AtomicBool,
    on_progress: &mut impl FnMut(ProgressStage, u32),
) -> Result<PathBuf> {
    super::check_cancel(cancel)?;
    if has_valid_model_file(target, Some(expected_size)) {
        return Ok(target.to_path_buf());
    }
    let dir = target.parent().context("Missing model parent directory")?;
    fs::create_dir_all(dir)?;
    let tmp = tempfile::Builder::new()
        .prefix(".tmp-whisper-model-")
        .suffix(".bin")
        .tempfile_in(dir)?;
    let tmp_path = tmp.path().to_path_buf();
    let log = tempfile::Builder::new()
        .prefix(".tmp-whisper-dl-")
        .suffix(".log")
        .tempfile_in(dir)?;
    on_progress(ProgressStage::DownloadingModel, 0);
    let mut cmd = Command::new("/usr/bin/curl");
    configure_process_group(&mut cmd);
    let mut child = cmd
        .args(["-fSL", "--connect-timeout", "15", "--retry", "2", "-o"])
        .arg(&tmp_path)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log.reopen()?)
        .spawn()
        .context("Cannot start /usr/bin/curl to download Whisper model")?;

    let status = loop {
        if cancel.load(Ordering::Acquire) {
            kill_process_tree(&mut child);
            bail!("Transcription canceled");
        }
        if let Ok(meta) = fs::metadata(&tmp_path)
            && expected_size > 0
        {
            let pct = ((u128::from(meta.len()) * 100) / u128::from(expected_size)).min(99) as u32;
            on_progress(ProgressStage::DownloadingModel, pct);
        }
        if let Some(status) = child.try_wait()? {
            break status;
        }
        thread::sleep(Duration::from_millis(50));
    };

    if !status.success() {
        let mut msg = String::new();
        let _ = File::open(log.path())?.take(1024).read_to_string(&mut msg);
        if !msg.trim().is_empty() {
            bail!("Model download failed: {}", msg.trim());
        }
        bail!("Model download failed with {status}");
    }

    let got_size = fs::metadata(&tmp_path)?.len();
    ensure!(
        got_size == expected_size,
        "Downloaded model size mismatch: expected {expected_size} bytes, got {got_size}"
    );
    let got_sha = sha256_file_hex(&tmp_path, cancel)?;
    ensure!(
        got_sha == expected_sha256,
        "Downloaded model SHA-256 mismatch: expected {expected_sha256}, got {got_sha}"
    );
    ensure!(
        has_ggml_magic(&tmp_path),
        "Downloaded file is not a valid GGML model"
    );

    if tmp.persist_noclobber(target).is_err() && !has_valid_model_file(target, Some(expected_size))
    {
        bail!("Failed to store downloaded model at {}", target.display());
    }
    on_progress(ProgressStage::DownloadingModel, 100);
    Ok(target.to_path_buf())
}

pub fn ensure_model(
    spec: &ModelSpec,
    cancel: &AtomicBool,
    on_progress: &mut impl FnMut(ProgressStage, u32),
) -> Result<(PathBuf, String)> {
    let dir = model_dir();
    match spec {
        ModelSpec::Custom(raw) => {
            ensure!(raw.is_file(), "Whisper model not found: {}", raw.display());
            ensure!(
                has_valid_model_file(raw, None),
                "Invalid GGML Whisper model file: {}",
                raw.display()
            );
            let (canon, len, mtime_ns) = file_fingerprint(raw)?;
            let mut hasher = Sha256::new();
            hasher.update(canon.as_os_str().as_encoded_bytes());
            hasher.update(len.to_le_bytes());
            hasher.update(mtime_ns.to_le_bytes());
            let fp = format!("custom-{}", &hex_digest(hasher.finalize())[..16]);
            Ok((canon, fp))
        }
        ModelSpec::Preset(preset) => {
            let target = dir.join(preset.filename());
            let path = download_verified_artifact(
                &preset.url(),
                &target,
                preset.size_bytes(),
                preset.sha256(),
                cancel,
                on_progress,
            )?;
            Ok((path, preset.sha256()[..16].to_owned()))
        }
    }
}

pub(super) fn ensure_vad_model(
    cancel: &AtomicBool,
    on_progress: &mut impl FnMut(ProgressStage, u32),
) -> Result<PathBuf> {
    let target = model_dir().join(SILERO_VAD_FILENAME);
    download_verified_artifact(
        SILERO_VAD_URL,
        &target,
        SILERO_VAD_SIZE_BYTES,
        SILERO_VAD_SHA256,
        cancel,
        on_progress,
    )
}
