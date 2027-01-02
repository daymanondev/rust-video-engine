//! Local speech-to-text transcription powered by `whisper.cpp` (`whisper-cli`).
//!
//! Extracts 16 kHz mono PCM through FFmpeg `swresample`, downloads official
//! GGML models on demand with SHA-256 verification into a user cache outside
//! the repository, caches per-slice results atomically, and projects detected
//! speech cues back onto timeline frames using rational frame rounding.
use crate::{
    audio::{input, sample_at},
    timeline::{
        Caption, Project,
        srt::{self, normalize_text, resolve_overlaps, validate_text},
    },
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fmt::Write as _,
    fs::{self, File},
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, AtomicU32, Ordering},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub const WHISPER_RATE: u32 = 16_000;
pub const MAX_TRANSCRIPT_CACHE_BYTES: u64 = 64 << 20;
const SINGLE_PASS_MAX_SECS: usize = 180;
const CHUNK_SECS: usize = 120;
const CHUNK_OVERLAP_SECS: usize = 2;
const SILENCE_PEAK_THRESHOLD: f32 = 1e-4;
const LOW_SIGNAL_VAD_FALLBACK_PEAK: f32 = 1e-3;
const DEFAULT_MAX_CHARS: usize = 42;
const DEFAULT_THREADS: &str = "4";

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
    pub fn parse(raw: &str) -> Result<Self> {
        let s = raw.trim();
        ensure!(!s.is_empty(), "Whisper model cannot be empty");
        match s.to_ascii_lowercase().as_str() {
            "turbo" | "large-v3-turbo" | "large-v3-turbo-q5_0" => {
                Ok(Self::Preset(ModelPreset::Turbo))
            }
            "small" | "small-q5_1" => Ok(Self::Preset(ModelPreset::Small)),
            "base" | "base-q5_1" => Ok(Self::Preset(ModelPreset::Base)),
            _ if s.ends_with(".bin") || s.contains('/') || s.contains('\\') => {
                Ok(Self::Custom(PathBuf::from(s)))
            }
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ProgressStage {
    PreparingAudio = 0,
    DownloadingModel = 1,
    Transcribing = 2,
}

impl ProgressStage {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::DownloadingModel,
            2 => Self::Transcribing,
            _ => Self::PreparingAudio,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scope {
    Auto,
    Track(usize),
    Clip(usize, usize),
}

#[derive(Clone, Debug)]
pub struct TranscribeOptions {
    pub language: String,
    pub model: ModelSpec,
    pub translate: bool,
    pub max_chars: usize,
    pub vad: bool,
    pub scope: Scope,
    pub replace: Option<bool>,
}

impl Default for TranscribeOptions {
    fn default() -> Self {
        Self {
            language: "auto".into(),
            model: ModelSpec::default(),
            translate: false,
            max_chars: DEFAULT_MAX_CHARS,
            vad: true,
            scope: Scope::Auto,
            replace: None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RawSegment {
    pub from_ms: u64,
    pub to_ms: u64,
    pub text: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct CachedTranscript {
    detected_language: String,
    segments: Vec<RawSegment>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TranscribeReport {
    pub captions: Vec<Caption>,
    pub detected_language: String,
    pub model: String,
    pub clips_processed: usize,
    pub cache_hits: usize,
    pub elapsed_ms: u64,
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

pub fn cache_dir() -> PathBuf {
    std::env::var_os("RVE_WHISPER_CACHE_DIR")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("rust-video-engine-whisper-cache"))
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

fn extended_path() -> Option<std::ffi::OsString> {
    let mut paths = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .unwrap_or_default();
    for dir in ["/opt/homebrew/bin", "/usr/local/bin"] {
        let candidate = PathBuf::from(dir);
        if !paths.contains(&candidate) {
            paths.push(candidate);
        }
    }
    std::env::join_paths(paths).ok()
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Locate `whisper-cli` (or override from `RVE_WHISPER_BIN`), including standard
/// Homebrew directories so Finder-launched `.app` bundles work.
pub fn find_binary() -> Result<PathBuf> {
    if let Some(override_bin) = std::env::var_os("RVE_WHISPER_BIN").filter(|s| !s.is_empty()) {
        let path = PathBuf::from(override_bin);
        ensure!(
            is_executable_file(&path),
            "RVE_WHISPER_BIN is not an executable file: {}",
            path.display()
        );
        return Ok(path);
    }
    let search_dirs: Vec<PathBuf> = extended_path()
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    for name in ["whisper-cli", "whisper-cpp"] {
        for dir in &search_dirs {
            let candidate = dir.join(name);
            if is_executable_file(&candidate) {
                return Ok(candidate);
            }
        }
    }
    bail!(
        "Cannot find whisper-cli. Install whisper.cpp with: brew install whisper-cpp (or set RVE_WHISPER_BIN)"
    )
}

const KNOWN_LANGUAGES: &[&str] = &[
    "af", "am", "ar", "as", "az", "ba", "be", "bg", "bn", "bo", "br", "bs", "ca", "cs", "cy", "da",
    "de", "el", "en", "es", "et", "eu", "fa", "fi", "fo", "fr", "gl", "gu", "ha", "haw", "he",
    "hi", "hr", "ht", "hu", "hy", "id", "is", "it", "ja", "jw", "ka", "kk", "km", "kn", "ko", "la",
    "lb", "ln", "lo", "lt", "lv", "mg", "mi", "mk", "ml", "mn", "mr", "ms", "mt", "my", "ne", "nl",
    "nn", "no", "oc", "pa", "pl", "ps", "pt", "ro", "ru", "sa", "sd", "si", "sk", "sl", "sn", "so",
    "sq", "sr", "su", "sv", "sw", "ta", "te", "tg", "th", "tk", "tl", "tr", "tt", "uk", "ur", "uz",
    "vi", "yi", "yo", "yue", "zh",
];

pub fn validate_language(raw: &str) -> Result<String> {
    let code = raw.trim().to_ascii_lowercase();
    ensure!(!code.is_empty(), "Language code cannot be empty");
    ensure!(!code.starts_with('-'), "Invalid language code: {raw}");
    if code == "auto" || KNOWN_LANGUAGES.contains(&code.as_str()) {
        return Ok(code);
    }
    bail!("Unsupported whisper language code '{raw}'. Use 'auto' or an ISO code like 'vi' or 'en'")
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

fn has_valid_model_file(path: &Path, expected_size: Option<u64>) -> bool {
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

fn file_fingerprint(path: &Path) -> Result<(PathBuf, u64, u128)> {
    let canonical = path.canonicalize()?;
    let meta = canonical.metadata()?;
    let mtime_ns = meta
        .modified()?
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_nanos();
    Ok((canonical, meta.len(), mtime_ns))
}

fn sha256_file_hex(path: &Path, cancel: &AtomicBool) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        ensure!(!cancel.load(Ordering::Acquire), "Transcription canceled");
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok(hex)
}

#[cfg(unix)]
fn configure_process_group(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    cmd.process_group(0);
}

#[cfg(not(unix))]
fn configure_process_group(_cmd: &mut Command) {}

#[cfg(unix)]
fn kill_process_tree(child: &mut std::process::Child) {
    unsafe extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    const SIGKILL: i32 = 9;
    let pid = child.id() as i32;
    // SAFETY: `configure_process_group` put this child in its own process group.
    if pid > 0 {
        unsafe {
            let _ = kill(-pid, SIGKILL);
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(not(unix))]
fn kill_process_tree(child: &mut std::process::Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn download_verified_artifact(
    url: &str,
    target: &Path,
    expected_size: u64,
    expected_sha256: &str,
    cancel: &AtomicBool,
    on_progress: &mut impl FnMut(ProgressStage, u32),
) -> Result<PathBuf> {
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

fn ensure_vad_model(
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

fn hex_digest(digest: impl AsRef<[u8]>) -> String {
    let mut out = String::with_capacity(digest.as_ref().len() * 2);
    for b in digest.as_ref() {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn is_cache_transcript(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.strip_prefix("rve-whisper-")?.strip_suffix(".json"))
        .is_some_and(|hash| {
            hash.len() == 32
                && hash
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
}

#[allow(clippy::too_many_arguments)]
fn transcript_cache_path(
    cache_dir: &Path,
    canonical_source: &Path,
    source_len: u64,
    source_mtime_ns: u128,
    start_sample: usize,
    end_sample: usize,
    model_fp: &str,
    opts: &TranscribeOptions,
) -> PathBuf {
    let mut hasher = Sha256::new();
    hasher.update(b"bee-editor-whisper-cache-v1\0");
    hasher.update(canonical_source.as_os_str().as_encoded_bytes());
    hasher.update(b"\0");
    hasher.update(source_len.to_le_bytes());
    hasher.update(source_mtime_ns.to_le_bytes());
    hasher.update((start_sample as u64).to_le_bytes());
    hasher.update((end_sample as u64).to_le_bytes());
    hasher.update(model_fp.as_bytes());
    hasher.update(b"\0");
    hasher.update(opts.language.as_bytes());
    hasher.update(b"\0");
    hasher.update([u8::from(opts.translate), u8::from(opts.vad)]);
    hasher.update((opts.max_chars as u64).to_le_bytes());
    let hex = hex_digest(hasher.finalize());
    cache_dir.join(format!("rve-whisper-{}.json", &hex[..32]))
}

pub fn prune_cache_in(dir: &Path, max_bytes: u64, protected: &HashSet<PathBuf>) -> Result<usize> {
    if !dir.is_dir() {
        return Ok(0);
    }
    let mut entries: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    let mut total = 0u64;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if !is_cache_transcript(&path) {
            continue;
        }
        let meta = match entry.metadata() {
            Ok(m) if m.is_file() => m,
            _ => continue,
        };
        let len = meta.len();
        total = total.saturating_add(len);
        if !protected.contains(&path) {
            entries.push((path, len, meta.modified().unwrap_or(UNIX_EPOCH)));
        }
    }
    if total <= max_bytes {
        return Ok(0);
    }
    entries.sort_by_key(|(_, _, modified)| *modified);
    let mut removed = 0usize;
    for (path, len, _) in entries {
        if total <= max_bytes {
            break;
        }
        if fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
            removed += 1;
        }
    }
    Ok(removed)
}

pub fn clear_cache_in(dir: &Path) -> Result<usize> {
    if !dir.is_dir() {
        return Ok(0);
    }
    let mut removed = 0usize;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if !is_cache_transcript(&path) {
            continue;
        }
        if entry.metadata().is_ok_and(|m| m.is_file()) && fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    Ok(removed)
}

pub fn clear_cache() -> Result<usize> {
    clear_cache_in(&cache_dir())
}

fn read_cached_transcript(path: &Path) -> Option<CachedTranscript> {
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn write_cached_transcript(path: &Path, payload: &CachedTranscript) -> Result<()> {
    let dir = path.parent().context("Missing transcript cache dir")?;
    fs::create_dir_all(dir)?;
    let mut tmp = tempfile::Builder::new()
        .prefix(".tmp-whisper-cache-")
        .suffix(".json")
        .tempfile_in(dir)?;
    let json = serde_json::to_vec(payload)?;
    tmp.write_all(&json)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    Ok(())
}

/// Extract `[start_sample, end_sample)` at 16 kHz mono f32 and compute peak amplitude.
fn extract_mono_16k(
    path: &Path,
    start_sample: usize,
    end_sample: usize,
) -> Result<(Vec<f32>, f32)> {
    if end_sample <= start_sample {
        return Ok((Vec::new(), 0.0));
    }
    let cap = end_sample - start_sample;
    let mut mono = Vec::with_capacity(cap.min(WHISPER_RATE as usize * 300));
    let mut peak = 0.0_f32;
    let mut cursor = 0usize;
    input::decode(path, WHISPER_RATE, end_sample, |chunk| {
        let limit = cursor + chunk.len();
        if limit > start_sample && cursor < end_sample {
            let lo = start_sample.saturating_sub(cursor);
            let hi = end_sample.min(limit) - cursor;
            for &[l, r] in &chunk[lo..hi] {
                let s = 0.5 * (l + r);
                peak = peak.max(s.abs());
                mono.push(s);
            }
        }
        cursor = limit;
        Ok(())
    })?;
    Ok((mono, peak))
}

fn write_mono_wav_16k(path: &Path, samples: &[f32], peak: f32) -> Result<()> {
    ensure!(!samples.is_empty(), "Cannot write empty WAV slice");
    let data_bytes = u32::try_from(samples.len().checked_mul(2).context("WAV size overflow")?)
        .context("Audio slice exceeds RIFF WAV limit")?;
    let gain = if (SILENCE_PEAK_THRESHOLD..0.25).contains(&peak) {
        (0.5 / peak).min(8.0)
    } else {
        1.0
    };
    let mut file = std::io::BufWriter::with_capacity(64 * 1024, File::create(path)?);
    file.write_all(b"RIFF")?;
    file.write_all(&(36 + data_bytes).to_le_bytes())?;
    file.write_all(b"WAVEfmt ")?;
    file.write_all(&16u32.to_le_bytes())?;
    file.write_all(&1u16.to_le_bytes())?; // PCM
    file.write_all(&1u16.to_le_bytes())?; // Mono
    file.write_all(&WHISPER_RATE.to_le_bytes())?;
    file.write_all(&(WHISPER_RATE * 2).to_le_bytes())?;
    file.write_all(&2u16.to_le_bytes())?; // Block align
    file.write_all(&16u16.to_le_bytes())?; // Bits per sample
    file.write_all(b"data")?;
    file.write_all(&data_bytes.to_le_bytes())?;
    for &sample in samples {
        let clamped = (sample * gain).clamp(-1.0, 1.0);
        let q = (clamped * 32767.0).round() as i16;
        file.write_all(&q.to_le_bytes())?;
    }
    file.flush()?;
    Ok(())
}

/// Filter empty text, pure punctuation/music notes, and Whisper non-speech tags.
pub fn is_non_speech_hallucination(raw: &str) -> bool {
    let text = normalize_text(raw);
    if text.is_empty() {
        return true;
    }
    let trimmed = text.trim();
    if !trimmed.chars().any(|c| c.is_alphanumeric()) {
        return true;
    }
    if (trimmed.starts_with('[') && trimmed.ends_with(']'))
        || (trimmed.starts_with('(') && trimmed.ends_with(')'))
        || (trimmed.starts_with('*') && trimmed.ends_with('*'))
    {
        let inner = trimmed[1..trimmed.len() - 1].trim().to_ascii_lowercase();
        const TAGS: &[&str] = &[
            "blank_audio",
            "music",
            "playing music",
            "music playing",
            "background music",
            "instrumental",
            "silence",
            "silent",
            "inaudible",
            "applause",
            "laughter",
            "laughing",
            "sigh",
            "sighs",
            "cough",
            "cheering",
            "no audio",
            "no speech",
            "sound",
            "sfx",
            "intro",
            "outro",
        ];
        if TAGS.contains(&inner.as_str()) {
            return true;
        }
    }
    false
}

#[derive(Deserialize)]
struct WhisperJson {
    #[serde(default)]
    result: WhisperJsonResult,
    #[serde(default)]
    transcription: Vec<WhisperJsonSegment>,
}

#[derive(Default, Deserialize)]
struct WhisperJsonResult {
    #[serde(default)]
    language: String,
}

#[derive(Deserialize)]
struct WhisperJsonSegment {
    offsets: WhisperJsonOffsets,
    #[serde(default)]
    text: String,
}

#[derive(Deserialize)]
struct WhisperJsonOffsets {
    from: i64,
    to: i64,
}

pub fn parse_whisper_json(raw: &str) -> Result<(String, Vec<RawSegment>)> {
    let parsed: WhisperJson =
        serde_json::from_str(raw).context("Invalid whisper-cli JSON output")?;
    let mut segments = Vec::with_capacity(parsed.transcription.len());
    for seg in parsed.transcription {
        let text = normalize_text(&seg.text);
        if is_non_speech_hallucination(&text) {
            continue;
        }
        let from_ms = seg.offsets.from.max(0) as u64;
        let to_ms = seg.offsets.to.max(0) as u64;
        if to_ms <= from_ms {
            continue;
        }
        segments.push(RawSegment {
            from_ms,
            to_ms,
            text,
        });
    }
    Ok((parsed.result.language.trim().to_ascii_lowercase(), segments))
}

fn parse_progress_line(line: &str) -> Option<u32> {
    let idx = line.find("progress =")?;
    let rest = line[idx + "progress =".len()..].trim_start();
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    digits.parse::<u32>().ok().map(|v| v.min(100))
}

#[allow(clippy::too_many_arguments)]
fn run_whisper_cli_once(
    binary: &Path,
    model_path: &Path,
    vad_model_path: Option<&Path>,
    wav_path: &Path,
    out_prefix: &Path,
    opts: &TranscribeOptions,
    cancel: &AtomicBool,
    on_progress: &mut impl FnMut(u32),
) -> Result<(String, Vec<RawSegment>)> {
    let mut cmd = Command::new(binary);
    configure_process_group(&mut cmd);
    if let Some(path_env) = extended_path() {
        cmd.env("PATH", path_env);
    }
    cmd.args(["-m"])
        .arg(model_path)
        .args(["-f"])
        .arg(wav_path)
        .args(["-l", &opts.language])
        .args(["-t", DEFAULT_THREADS])
        .args(["-of"])
        .arg(out_prefix)
        .args([
            "-oj",
            "-pp",
            "--no-speech-thold",
            "0.60",
            "--logprob-thold",
            "-1.00",
            "--entropy-thold",
            "2.40",
            "-sns",
        ]);
    if opts.translate {
        cmd.arg("-tr");
    }
    if opts.max_chars > 0 {
        cmd.args(["-ml", &opts.max_chars.to_string(), "-sow"]);
    }
    if let Some(vad_path) = vad_model_path {
        cmd.args(["--vad", "-vm"])
            .arg(vad_path)
            .args(["-vt", "0.35", "-vspd", "200", "-vsd", "250", "-vp", "120"]);
    }
    if std::env::var("RVE_WHISPER_NO_GPU").is_ok_and(|v| v == "1") {
        cmd.arg("-ng");
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .with_context(|| format!("Failed to launch {}", binary.display()))?;
    let stderr = child.stderr.take().context("Missing whisper-cli stderr")?;
    let progress = std::sync::Arc::new(AtomicU32::new(0));
    let progress_reader = progress.clone();
    let stderr_tail = thread::spawn(move || -> String {
        let mut reader = BufReader::new(stderr);
        let mut buf = Vec::with_capacity(256);
        let mut tail = String::new();
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let chunk = String::from_utf8_lossy(&buf);
                    for piece in chunk.split('\r') {
                        if let Some(pct) = parse_progress_line(piece) {
                            progress_reader.store(pct, Ordering::Relaxed);
                        } else {
                            let trimmed = piece.trim();
                            if !trimmed.is_empty() && tail.len() < 2048 {
                                if !tail.is_empty() {
                                    tail.push('\n');
                                }
                                let rem = 2048 - tail.len();
                                let slice: String = trimmed.chars().take(rem).collect();
                                tail.push_str(&slice);
                            }
                        }
                    }
                }
            }
        }
        tail
    });

    let mut last_pct = u32::MAX;
    let status = loop {
        let pct = progress.load(Ordering::Relaxed);
        if pct != last_pct {
            on_progress(pct);
            last_pct = pct;
        }
        if cancel.load(Ordering::Acquire) {
            kill_process_tree(&mut child);
            let _ = stderr_tail.join();
            bail!("Transcription canceled");
        }
        if let Some(status) = child.try_wait()? {
            break status;
        }
        thread::sleep(Duration::from_millis(25));
    };
    let final_pct = progress.load(Ordering::Relaxed);
    if final_pct != last_pct {
        on_progress(final_pct);
    }
    let stderr_msg = stderr_tail.join().unwrap_or_default();
    if !status.success() {
        let detail = stderr_msg.trim();
        if !detail.is_empty() {
            bail!("whisper-cli failed: {detail}");
        }
        bail!("whisper-cli exited with {status}");
    }

    let mut json_path = out_prefix.as_os_str().to_owned();
    json_path.push(".json");
    let json_path = PathBuf::from(json_path);
    let raw = fs::read_to_string(&json_path)
        .with_context(|| format!("Missing whisper-cli JSON output: {}", json_path.display()))?;
    parse_whisper_json(&raw)
}

/// Merge overlapping transcription windows by splitting at the midpoint of each
/// overlap seam and dropping identical text straddling the boundary.
pub fn join_overlapping_chunks(
    chunks: &[(u64, u64, Vec<RawSegment>)],
    overlap_ms: u64,
) -> Vec<RawSegment> {
    let mut out: Vec<RawSegment> = Vec::new();
    for (idx, (start_ms, _end_ms, segs)) in chunks.iter().enumerate() {
        let min_mid = if idx == 0 {
            0
        } else {
            let prev_end = chunks[idx - 1].1;
            prev_end.saturating_sub(overlap_ms / 2)
        };
        let max_mid = if idx + 1 >= chunks.len() {
            u64::MAX
        } else {
            let cur_end = chunks[idx].1;
            cur_end.saturating_sub(overlap_ms / 2)
        };
        for seg in segs {
            let abs_from = start_ms.saturating_add(seg.from_ms);
            let abs_to = start_ms.saturating_add(seg.to_ms);
            if abs_to <= abs_from {
                continue;
            }
            let mid = abs_from + (abs_to - abs_from) / 2;
            if mid < min_mid || mid >= max_mid {
                continue;
            }
            if let Some(prev) = out.last() {
                let same_text = prev.text.eq_ignore_ascii_case(&seg.text);
                let close = abs_from <= prev.to_ms.saturating_add(overlap_ms / 2);
                if same_text && close {
                    continue;
                }
            }
            out.push(RawSegment {
                from_ms: abs_from,
                to_ms: abs_to,
                text: seg.text.clone(),
            });
        }
    }
    out
}

/// Identify which `(lane, clip_index)` entries should supply dialogue audio.
pub fn select_dialogue_clips(project: &Project, scope: &Scope) -> Result<Vec<(usize, usize)>> {
    match *scope {
        Scope::Clip(lane, idx) => {
            let clip = project
                .tracks
                .get(lane)
                .and_then(|t| t.get(idx))
                .context("Selected clip does not exist")?;
            ensure!(
                clip.path.is_file(),
                "Missing media: {}",
                clip.path.display()
            );
            ensure!(
                !clip.muted && clip.gain > 0.0,
                "Selected clip is muted or has 0% volume"
            );
            Ok(vec![(lane, idx)])
        }
        Scope::Track(lane) => {
            let track = project.tracks.get(lane).context("Track does not exist")?;
            let chosen: Vec<(usize, usize)> = track
                .iter()
                .enumerate()
                .filter(|(_, c)| !c.muted && c.gain > 0.0 && c.path.is_file())
                .map(|(i, _)| (lane, i))
                .collect();
            ensure!(
                !chosen.is_empty(),
                "No active audio clips on track {}",
                lane + 1
            );
            Ok(chosen)
        }
        Scope::Auto => {
            let mut active_video = Vec::new();
            let mut non_ducked_audio = Vec::new();
            let mut all_audio = Vec::new();
            for (lane, track) in project.tracks.iter().enumerate() {
                for (idx, c) in track.iter().enumerate() {
                    if c.muted || c.gain <= 0.0 || !c.path.is_file() {
                        continue;
                    }
                    if c.audio_only {
                        if !c.is_ducked() {
                            non_ducked_audio.push((lane, idx));
                        }
                        all_audio.push((lane, idx));
                    } else {
                        active_video.push((lane, idx));
                    }
                }
            }
            if !active_video.is_empty() {
                let mut audible_video = Vec::new();
                let info = project.info();
                for (lane, idx) in active_video {
                    let c = &project.tracks[lane][idx];
                    let s0 = sample_at(c.source, info, WHISPER_RATE);
                    let s1 = sample_at(c.source.saturating_add(c.length), info, WHISPER_RATE);
                    if let Ok((samples, peak)) = extract_mono_16k(&c.path, s0, s1)
                        && !samples.is_empty()
                        && peak >= SILENCE_PEAK_THRESHOLD
                    {
                        audible_video.push((lane, idx));
                    }
                }
                if !audible_video.is_empty() {
                    return Ok(audible_video);
                }
            }
            if !non_ducked_audio.is_empty() {
                return Ok(non_ducked_audio);
            }
            if !all_audio.is_empty() {
                return Ok(all_audio);
            }
            bail!("No active audio clips to transcribe (unmute dialogue or add audio)")
        }
    }
}

pub fn transcribe_project(
    project: &Project,
    opts: &TranscribeOptions,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(ProgressStage, u32),
) -> Result<TranscribeReport> {
    let started = Instant::now();
    let language = validate_language(&opts.language)?;
    let mut normalized_opts = opts.clone();
    normalized_opts.language = language;

    let selected = select_dialogue_clips(project, &normalized_opts.scope)?;
    let binary = find_binary()?;
    let (model_path, model_fp) = ensure_model(&normalized_opts.model, cancel, &mut on_progress)?;
    let vad_path = if normalized_opts.vad {
        Some(ensure_vad_model(cancel, &mut on_progress)?)
    } else {
        None
    };

    let info = project.info();
    let cdir = cache_dir();
    let scratch = tempfile::tempdir()?;
    let mut all_cues: Vec<Caption> = Vec::new();
    let mut detected_language = String::new();
    let mut cache_hits = 0usize;
    let mut protected_cache = HashSet::new();
    let total_clips = selected.len();

    for (pos, &(lane, idx)) in selected.iter().enumerate() {
        ensure!(!cancel.load(Ordering::Acquire), "Transcription canceled");
        let clip = &project.tracks[lane][idx];
        let s0 = sample_at(clip.source, info, WHISPER_RATE);
        let s1 = sample_at(clip.source.saturating_add(clip.length), info, WHISPER_RATE);
        let (canon_src, src_len, src_mtime) = file_fingerprint(&clip.path)?;
        let cache_file = transcript_cache_path(
            &cdir,
            &canon_src,
            src_len,
            src_mtime,
            s0,
            s1,
            &model_fp,
            &normalized_opts,
        );

        let result = if let Some(cached) = read_cached_transcript(&cache_file) {
            cache_hits += 1;
            protected_cache.insert(cache_file.clone());
            let pct = ((pos + 1) * 100 / total_clips) as u32;
            on_progress(ProgressStage::Transcribing, pct);
            cached
        } else {
            on_progress(
                ProgressStage::PreparingAudio,
                (pos * 100 / total_clips) as u32,
            );
            let (mono, peak) = extract_mono_16k(&canon_src, s0, s1)?;
            let cached = if mono.is_empty() || peak < SILENCE_PEAK_THRESHOLD {
                CachedTranscript {
                    detected_language: String::new(),
                    segments: Vec::new(),
                }
            } else {
                let single_max = SINGLE_PASS_MAX_SECS * WHISPER_RATE as usize;
                let chunk_len = CHUNK_SECS * WHISPER_RATE as usize;
                let overlap_len = CHUNK_OVERLAP_SECS * WHISPER_RATE as usize;
                let stride = chunk_len - overlap_len;

                let mut ranges = Vec::new();
                if mono.len() <= single_max {
                    ranges.push((0usize, mono.len()));
                } else {
                    let mut start = 0usize;
                    while start < mono.len() {
                        let end = (start + chunk_len).min(mono.len());
                        ranges.push((start, end));
                        if end == mono.len() {
                            break;
                        }
                        start = start.saturating_add(stride);
                    }
                }

                let mut chunks: Vec<(u64, u64, Vec<RawSegment>)> = Vec::with_capacity(ranges.len());
                let mut clip_lang = String::new();
                let n_ranges = ranges.len();

                for (ci, (r0, r1)) in ranges.into_iter().enumerate() {
                    ensure!(!cancel.load(Ordering::Acquire), "Transcription canceled");
                    let slice = &mono[r0..r1];
                    let slice_peak = slice.iter().fold(0.0_f32, |acc, &v| acc.max(v.abs()));
                    let wav_path = scratch.path().join(format!("clip-{pos}-{ci}.wav"));
                    let out_prefix = scratch.path().join(format!("clip-{pos}-{ci}-out"));
                    write_mono_wav_16k(&wav_path, slice, slice_peak)?;

                    let map_pct = |inner: u32| -> u32 {
                        let base = pos as f64 / total_clips as f64;
                        let part = ((ci as f64 + f64::from(inner) / 100.0) / n_ranges as f64)
                            / total_clips as f64;
                        ((base + part) * 100.0).round().clamp(0.0, 100.0) as u32
                    };

                    let (mut lang, mut segs) = run_whisper_cli_once(
                        &binary,
                        &model_path,
                        vad_path.as_deref(),
                        &wav_path,
                        &out_prefix,
                        &normalized_opts,
                        cancel,
                        &mut |p| on_progress(ProgressStage::Transcribing, map_pct(p)),
                    )?;

                    // If VAD stripped all speech on a music-heavy mix, retry once without VAD.
                    if segs.is_empty()
                        && vad_path.is_some()
                        && slice_peak >= LOW_SIGNAL_VAD_FALLBACK_PEAK
                    {
                        let retry_prefix = scratch.path().join(format!("clip-{pos}-{ci}-novad"));
                        let (lang2, segs2) = run_whisper_cli_once(
                            &binary,
                            &model_path,
                            None,
                            &wav_path,
                            &retry_prefix,
                            &normalized_opts,
                            cancel,
                            &mut |p| on_progress(ProgressStage::Transcribing, map_pct(p)),
                        )?;
                        if !segs2.is_empty() {
                            lang = lang2;
                            segs = segs2;
                        }
                    }

                    if clip_lang.is_empty() && !lang.is_empty() {
                        clip_lang = lang;
                    }
                    let start_ms = (r0 as u64 * 1000) / u64::from(WHISPER_RATE);
                    let end_ms = (r1 as u64 * 1000) / u64::from(WHISPER_RATE);
                    chunks.push((start_ms, end_ms, segs));
                }

                let merged = join_overlapping_chunks(&chunks, (CHUNK_OVERLAP_SECS as u64) * 1000);
                CachedTranscript {
                    detected_language: clip_lang,
                    segments: merged,
                }
            };
            let _ = write_cached_transcript(&cache_file, &cached);
            protected_cache.insert(cache_file);
            cached
        };

        if detected_language.is_empty() && !result.detected_language.is_empty() {
            detected_language = result.detected_language;
        }
        let clip_end = clip.end();
        for seg in result.segments {
            let text = normalize_text(&seg.text);
            if text.is_empty() || validate_text(&text).is_err() {
                continue;
            }
            let start = clip
                .at
                .saturating_add(srt::ms_to_frame(seg.from_ms, project.rate));
            if start >= clip_end {
                continue;
            }
            let raw_end = clip.at.saturating_add(srt::ms_to_frame(
                seg.to_ms.max(seg.from_ms + 1),
                project.rate,
            ));
            let end = raw_end.min(clip_end).max(start.saturating_add(1));
            let length = end - start;
            if length > 0 && start.checked_add(length).is_some() {
                all_cues.push(Caption {
                    at: start,
                    length,
                    text,
                });
            }
        }
    }

    let _ = prune_cache_in(&cdir, MAX_TRANSCRIPT_CACHE_BYTES, &protected_cache);

    let replace = normalized_opts
        .replace
        .unwrap_or(!matches!(normalized_opts.scope, Scope::Clip(_, _)));
    let combined = if !replace
        && let Scope::Clip(lane, idx) = normalized_opts.scope
        && let Some(target) = project.tracks.get(lane).and_then(|t| t.get(idx))
    {
        let (t0, t1) = (target.at, target.end());
        let mut merged = all_cues;
        for existing in &project.captions {
            let e1 = existing.end();
            if e1 <= t0 || existing.at >= t1 {
                merged.push(existing.clone());
            } else {
                if existing.at < t0 {
                    merged.push(Caption {
                        at: existing.at,
                        length: t0 - existing.at,
                        text: existing.text.clone(),
                    });
                }
                if e1 > t1 {
                    merged.push(Caption {
                        at: t1,
                        length: e1 - t1,
                        text: existing.text.clone(),
                    });
                }
            }
        }
        merged
    } else {
        all_cues
    };

    let captions = resolve_overlaps(combined)?;
    if detected_language.is_empty() && normalized_opts.language != "auto" {
        detected_language = normalized_opts.language;
    }

    Ok(TranscribeReport {
        captions,
        detected_language,
        model: normalized_opts.model.label(),
        clips_processed: total_clips,
        cache_hits,
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_clip(path: &Path, at: u32, length: u32, audio_only: bool) -> crate::timeline::Clip {
        crate::timeline::Clip {
            path: path.to_path_buf(),
            at,
            source: 0,
            length,
            gain: 1.0,
            muted: false,
            opacity: if audio_only { 0.0 } else { 1.0 },
            rect: [0.0, 0.0, 1.0, 1.0],
            turn: 0,
            audio_only,
            envelope: Vec::new(),
        }
    }

    #[test]
    fn parse_whisper_json_filters_hallucinations_and_keeps_unicode() -> Result<()> {
        let json = r#"{
            "result": { "language": "vi" },
            "transcription": [
                { "offsets": { "from": 0, "to": 1000 }, "text": " [BLANK_AUDIO] " },
                { "offsets": { "from": 500, "to": 1500 }, "text": "(music)" },
                { "offsets": { "from": 1500, "to": 2000 }, "text": " ♪ ♫ " },
                { "offsets": { "from": 2000, "to": 2000 }, "text": "Zero length" },
                { "offsets": { "from": 2100, "to": 4200 }, "text": " Test glyphs ắ ệ ư a\u0309 🐝 " }
            ]
        }"#;
        let (lang, segs) = parse_whisper_json(json)?;
        assert_eq!(lang, "vi");
        assert_eq!(
            segs,
            vec![RawSegment {
                from_ms: 2100,
                to_ms: 4200,
                text: "Test glyphs ắ ệ ư a\u{0309} 🐝".into(),
            }]
        );
        Ok(())
    }

    #[test]
    fn join_overlapping_chunks_deduplicates_seam_without_drops() {
        let chunks = vec![
            (
                0,
                120_000,
                vec![
                    RawSegment {
                        from_ms: 0,
                        to_ms: 3000,
                        text: "First line".into(),
                    },
                    RawSegment {
                        from_ms: 118_100,
                        to_ms: 119_500,
                        text: "Boundary phrase".into(),
                    },
                    RawSegment {
                        from_ms: 119_200,
                        to_ms: 120_000,
                        text: "Late tail".into(),
                    },
                ],
            ),
            (
                118_000,
                200_000,
                vec![
                    RawSegment {
                        from_ms: 100,
                        to_ms: 1500,
                        text: "Boundary phrase".into(),
                    },
                    RawSegment {
                        from_ms: 1200,
                        to_ms: 3000,
                        text: "Next phrase".into(),
                    },
                ],
            ),
        ];
        let joined = join_overlapping_chunks(&chunks, 2000);
        let texts: Vec<&str> = joined.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(texts, vec!["First line", "Boundary phrase", "Next phrase"]);
        assert_eq!(joined[2].from_ms, 119_200);
        assert_eq!(joined[2].to_ms, 121_000);
    }

    #[test]
    fn select_dialogue_clips_prefers_detached_non_ducked_audio() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let video_path = dir.path().join("video.mp4");
        let dialogue_path = dir.path().join("dialogue.wav");
        let music_path = dir.path().join("music.wav");
        fs::write(&video_path, b"video")?;
        fs::write(&dialogue_path, b"dialogue")?;
        fs::write(&music_path, b"music")?;

        let mut video = dummy_clip(&video_path, 0, 60, false);
        video.gain = 0.0; // silenced after Detach Audio
        let dialogue = dummy_clip(&dialogue_path, 0, 60, true);
        let mut music = dummy_clip(&music_path, 0, 60, true);
        music.envelope.push(crate::timeline::GainPoint {
            source: 0,
            gain: 0.3,
        });

        let p: Project = serde_json::from_value(serde_json::json!({
            "version": 1,
            "size": [640, 360],
            "rate": [30, 1],
            "tracks": [[video], [dialogue], [music]]
        }))?;
        assert_eq!(select_dialogue_clips(&p, &Scope::Auto)?, vec![(1, 0)]);
        assert_eq!(select_dialogue_clips(&p, &Scope::Track(2))?, vec![(2, 0)]);
        assert!(select_dialogue_clips(&p, &Scope::Clip(0, 0)).is_err());
        Ok(())
    }

    #[test]
    fn transcript_cache_key_and_cleanup_respect_unmanaged_files() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let src = dir.path().join("clip.wav");
        fs::write(&src, b"audio-data")?;
        let (canon, len, mtime) = file_fingerprint(&src)?;
        let opts = TranscribeOptions::default();
        let p1 = transcript_cache_path(dir.path(), &canon, len, mtime, 0, 16000, "abc", &opts);
        let p2 = transcript_cache_path(dir.path(), &canon, len, mtime, 0, 16000, "abc", &opts);
        assert_eq!(p1, p2);
        assert!(is_cache_transcript(&p1));

        let mut opts_vi = opts.clone();
        opts_vi.language = "vi".into();
        let p3 = transcript_cache_path(dir.path(), &canon, len, mtime, 0, 16000, "abc", &opts_vi);
        assert_ne!(p1, p3);

        let keep = dir.path().join("notes.json");
        fs::write(&keep, b"keep")?;
        fs::write(&p1, vec![b'a'; 80])?;
        thread::sleep(Duration::from_millis(15));
        fs::write(&p3, vec![b'b'; 80])?;
        let mut protected = HashSet::new();
        protected.insert(p3.clone());
        assert_eq!(prune_cache_in(dir.path(), 80, &protected)?, 1);
        assert!(!p1.exists());
        assert!(p3.exists());
        assert!(keep.exists());

        assert_eq!(clear_cache_in(dir.path())?, 1);
        assert!(!p3.exists());
        assert!(keep.exists());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn mock_whisper_binary_reports_progress_and_supports_cancel() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir()?;
        let mock = dir.path().join("mock-whisper.sh");
        let script = r#"#!/bin/sh
out=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    -of) out="$2"; shift 2 ;;
    *) shift ;;
  esac
done
if [ "${MOCK_SLOW:-0}" = "1" ]; then
  echo "whisper_print_progress_callback: progress =  10%" >&2
  sleep 10
fi
echo "whisper_print_progress_callback: progress =  50%" >&2
echo "whisper_print_progress_callback: progress = 100%" >&2
cat > "${out}.json" <<'EOF'
{"result":{"language":"en"},"transcription":[{"offsets":{"from":0,"to":900},"text":"Hello mock"}]}
EOF
"#;
        fs::write(&mock, script)?;
        let mut perms = fs::metadata(&mock)?.permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&mock, perms)?;

        let model = dir.path().join("dummy.bin");
        let mut model_bytes = b"lmgg".to_vec();
        model_bytes.resize(2048, 0);
        fs::write(&model, model_bytes)?;

        let wav = dir.path().join("in.wav");
        let samples = vec![0.3f32; 16000];
        write_mono_wav_16k(&wav, &samples, 0.3)?;

        let opts = TranscribeOptions {
            language: "auto".into(),
            model: ModelSpec::Custom(model.clone()),
            vad: false,
            ..Default::default()
        };
        let cancel = AtomicBool::new(false);
        let mut seen = Vec::new();
        let (lang, segs) = run_whisper_cli_once(
            &mock,
            &model,
            None,
            &wav,
            &dir.path().join("out"),
            &opts,
            &cancel,
            &mut |p| seen.push(p),
        )?;
        assert_eq!(lang, "en");
        assert_eq!(segs.len(), 1);
        assert_eq!(segs[0].text, "Hello mock");
        assert!(seen.contains(&100));

        // Verify immediate cancellation kills the child cleanly.
        let slow_mock = dir.path().join("slow-mock.sh");
        fs::write(&slow_mock, "#!/bin/sh\nsleep 10\n")?;
        fs::set_permissions(&slow_mock, fs::Permissions::from_mode(0o755))?;
        let cancel2 = std::sync::Arc::new(AtomicBool::new(false));
        let cancel_trigger = cancel2.clone();
        let trigger = thread::spawn(move || {
            thread::sleep(Duration::from_millis(80));
            cancel_trigger.store(true, Ordering::Release);
        });
        let t0 = Instant::now();
        let err = run_whisper_cli_once(
            &slow_mock,
            &model,
            None,
            &wav,
            &dir.path().join("out2"),
            &opts,
            &cancel2,
            &mut |_| {},
        )
        .unwrap_err();
        trigger.join().unwrap();
        assert!(err.to_string().contains("canceled"));
        assert!(t0.elapsed() < Duration::from_secs(2));
        Ok(())
    }

    #[test]
    fn language_validation_and_model_parsing() {
        assert_eq!(validate_language("AUTO").unwrap(), "auto");
        assert_eq!(validate_language("vi").unwrap(), "vi");
        assert_eq!(validate_language("en").unwrap(), "en");
        assert!(validate_language("").is_err());
        assert!(validate_language("--help").is_err());
        assert!(validate_language("klingon").is_err());

        assert_eq!(
            ModelSpec::parse("turbo").unwrap(),
            ModelSpec::Preset(ModelPreset::Turbo)
        );
        assert_eq!(
            ModelSpec::parse("small").unwrap(),
            ModelSpec::Preset(ModelPreset::Small)
        );
        assert_eq!(
            ModelSpec::parse("base").unwrap(),
            ModelSpec::Preset(ModelPreset::Base)
        );
        assert_eq!(
            ModelSpec::parse("/tmp/custom.bin").unwrap(),
            ModelSpec::Custom(PathBuf::from("/tmp/custom.bin"))
        );
        assert!(ModelSpec::parse("invalid").is_err());
    }
}
