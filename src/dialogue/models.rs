use super::{check_cancel, hex_digest, process};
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
    time::{Duration, UNIX_EPOCH},
};

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum DialoguePreset {
    #[default]
    Bandit,
    Vocals,
}

impl DialoguePreset {
    pub const ALL: [Self; 2] = [Self::Bandit, Self::Vocals];

    pub fn id(self) -> &'static str {
        match self {
            Self::Bandit => "bandit",
            Self::Vocals => "vocals",
        }
    }

    pub fn filename(self) -> &'static str {
        match self {
            Self::Bandit => "bandit_v2_speech.onnx",
            Self::Vocals => "UVR-MDX-NET-Voc_FT.onnx",
        }
    }

    pub fn size_bytes(self) -> u64 {
        match self {
            Self::Bandit => 80_780_627,
            Self::Vocals => 66_762_795,
        }
    }

    pub fn sha256(self) -> &'static str {
        match self {
            Self::Bandit => "33a0c717281c33d582a6d958da12c7e50aa2a91281f0e8e525784b236bf509fb",
            Self::Vocals => "e411182ce2c53541fefdcc99a8f46f2fe03978eb22038b9497c1d9d95a00fad4",
        }
    }

    pub fn license(self) -> &'static str {
        match self {
            Self::Bandit => "CC-BY-SA-4.0",
            Self::Vocals => "MIT",
        }
    }

    pub fn native_sample_rate(self) -> u32 {
        match self {
            Self::Bandit => 48_000,
            Self::Vocals => 44_100,
        }
    }

    pub fn url(self) -> &'static str {
        match self {
            Self::Bandit => {
                "https://huggingface.co/rostrumstudios/bandit-v2/resolve/45ebc82c605dd67b730a357ff0917cf1add6e2a6/bandit_v2_speech.onnx"
            }
            Self::Vocals => {
                "https://github.com/k2-fsa/sherpa-onnx/releases/download/source-separation-models/UVR-MDX-NET-Voc_FT.onnx"
            }
        }
    }

    pub fn worker_kind(self) -> &'static str {
        match self {
            Self::Bandit => "bandit",
            Self::Vocals => "vocals",
        }
    }

    pub fn is_installed(self) -> bool {
        let path = model_dir().join(self.filename());
        has_valid_onnx_file(&path, Some(self.size_bytes()))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModelSpec {
    Preset(DialoguePreset),
    Custom(PathBuf),
}

impl Default for ModelSpec {
    fn default() -> Self {
        Self::Preset(DialoguePreset::Bandit)
    }
}

impl ModelSpec {
    pub(crate) fn is_path(raw: &str) -> bool {
        let s = raw.trim();
        s.ends_with(".onnx") || s.contains('/') || s.contains('\\')
    }

    pub fn parse(raw: &str) -> Result<Self> {
        let s = raw.trim();
        ensure!(!s.is_empty(), "Dialogue model cannot be empty");
        match s.to_ascii_lowercase().as_str() {
            "bandit" | "bandit-v2" | "dialogue" => Ok(Self::Preset(DialoguePreset::Bandit)),
            "vocals" | "voc-ft" | "uvr" | "mdx" => Ok(Self::Preset(DialoguePreset::Vocals)),
            _ if Self::is_path(s) => Ok(Self::Custom(PathBuf::from(s))),
            _ => bail!("Unknown dialogue model '{s}'. Use bandit, vocals, or a .onnx path"),
        }
    }

    pub fn from_env_or_default() -> Result<Self> {
        match std::env::var("RVE_DIALOGUE_MODEL") {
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

    pub fn license(&self) -> &'static str {
        match self {
            Self::Preset(p) => p.license(),
            Self::Custom(_) => "custom",
        }
    }

    pub fn worker_kind(&self) -> &'static str {
        match self {
            Self::Preset(p) => p.worker_kind(),
            Self::Custom(_) => "auto",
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
    pub license: String,
    pub native_sample_rate: u32,
    pub installed: bool,
    pub path: PathBuf,
}

pub fn model_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("RVE_DIALOGUE_MODEL_DIR").filter(|s| !s.is_empty()) {
        return PathBuf::from(dir);
    }
    if let Some(home) = std::env::var_os("HOME").filter(|s| !s.is_empty()) {
        return PathBuf::from(home).join("Library/Caches/bee-editor/dialogue-models");
    }
    std::env::temp_dir().join("rust-video-engine-dialogue-models")
}

pub fn model_statuses() -> Vec<ModelStatus> {
    let dir = model_dir();
    DialoguePreset::ALL
        .into_iter()
        .map(|preset| {
            let path = dir.join(preset.filename());
            let installed = has_valid_onnx_file(&path, Some(preset.size_bytes()));
            ModelStatus {
                id: preset.id().into(),
                filename: preset.filename().into(),
                size_bytes: preset.size_bytes(),
                sha256: preset.sha256().into(),
                license: preset.license().into(),
                native_sample_rate: preset.native_sample_rate(),
                installed,
                path,
            }
        })
        .collect()
}

pub fn ort_library_path() -> Result<PathBuf> {
    for var in ["RVE_ORT_DYLIB", "RVE_ORT_LIB"] {
        if let Some(override_lib) = std::env::var_os(var).filter(|s| !s.is_empty()) {
            let path = PathBuf::from(override_lib);
            ensure!(path.is_file(), "{var} does not exist: {}", path.display());
            return Ok(path);
        }
    }
    for candidate in [
        "/opt/homebrew/lib/libonnxruntime.dylib",
        "/opt/homebrew/opt/onnxruntime/lib/libonnxruntime.dylib",
        "/usr/local/lib/libonnxruntime.dylib",
        "/usr/local/opt/onnxruntime/lib/libonnxruntime.dylib",
    ] {
        let path = PathBuf::from(candidate);
        if path.is_file() {
            return Ok(path);
        }
    }
    bail!(
        "Cannot find libonnxruntime.dylib. Install ONNX Runtime with: brew install onnxruntime (or set RVE_ORT_DYLIB)"
    )
}

/// Check ONNX protobuf `ModelProto` header: field 1 (`ir_version`) varint tag `0x08`
/// followed by a single-byte version in `1..=32`.
pub(super) fn has_onnx_header(path: &Path) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut header = [0u8; 2];
    if file.read_exact(&mut header).is_err() {
        return false;
    }
    header[0] == 0x08 && (1..=32).contains(&header[1])
}

pub(super) fn has_valid_onnx_file(path: &Path, expected_size: Option<u64>) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    match expected_size {
        Some(expected) if meta.len() != expected => return false,
        None if meta.len() < 16 => return false,
        _ => {}
    }
    has_onnx_header(path)
}

fn sha256_file_hex(path: &Path, cancel: &AtomicBool) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        check_cancel(cancel)?;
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
    on_progress: &mut impl FnMut(super::ProgressStage, u32),
) -> Result<PathBuf> {
    check_cancel(cancel)?;
    if has_valid_onnx_file(target, Some(expected_size)) {
        return Ok(target.to_path_buf());
    }
    let dir = target.parent().context("Missing model parent directory")?;
    fs::create_dir_all(dir)?;
    let tmp = tempfile::Builder::new()
        .prefix(".tmp-dialogue-model-")
        .suffix(".onnx")
        .tempfile_in(dir)?;
    let tmp_path = tmp.path().to_path_buf();
    let log = tempfile::Builder::new()
        .prefix(".tmp-dialogue-dl-")
        .suffix(".log")
        .tempfile_in(dir)?;
    on_progress(super::ProgressStage::DownloadingModel, 0);

    let mut cmd = Command::new("/usr/bin/curl");
    process::configure_process_group(&mut cmd);
    let mut child = cmd
        .args(["-fSL", "--connect-timeout", "15", "--retry", "2", "-o"])
        .arg(&tmp_path)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log.reopen()?)
        .spawn()
        .context("Cannot start /usr/bin/curl to download dialogue model")?;

    let status = loop {
        if cancel.load(Ordering::Acquire) {
            process::kill_process_tree(&mut child);
            bail!("Dialogue isolation canceled");
        }
        if let Ok(meta) = fs::metadata(&tmp_path)
            && expected_size > 0
        {
            let pct = ((u128::from(meta.len()) * 100) / u128::from(expected_size)).min(99) as u32;
            on_progress(super::ProgressStage::DownloadingModel, pct);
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
        has_onnx_header(&tmp_path),
        "Downloaded file is not a valid ONNX model"
    );

    if tmp.persist_noclobber(target).is_err() && !has_valid_onnx_file(target, Some(expected_size)) {
        bail!("Failed to store downloaded model at {}", target.display());
    }
    on_progress(super::ProgressStage::DownloadingModel, 100);
    Ok(target.to_path_buf())
}

pub fn ensure_model(
    spec: &ModelSpec,
    cancel: &AtomicBool,
    on_progress: &mut impl FnMut(super::ProgressStage, u32),
) -> Result<(PathBuf, String)> {
    match spec {
        ModelSpec::Custom(raw) => {
            ensure!(raw.is_file(), "Dialogue model not found: {}", raw.display());
            ensure!(
                has_onnx_header(raw),
                "Invalid ONNX dialogue model file: {}",
                raw.display()
            );
            let canon = raw.canonicalize()?;
            let meta = canon.metadata()?;
            let mtime_ns = meta
                .modified()?
                .duration_since(UNIX_EPOCH)
                .unwrap_or(Duration::ZERO)
                .as_nanos();
            let mut hasher = Sha256::new();
            hasher.update(canon.as_os_str().as_encoded_bytes());
            hasher.update(meta.len().to_le_bytes());
            hasher.update(mtime_ns.to_le_bytes());
            let fp = format!("custom-{}", &hex_digest(hasher.finalize())[..16]);
            Ok((canon, fp))
        }
        ModelSpec::Preset(preset) => {
            let target = model_dir().join(preset.filename());
            let path = download_verified_artifact(
                preset.url(),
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
