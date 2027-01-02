use super::{RawSegment, TranscribeOptions, normalize_text};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use std::{
    fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, AtomicU32, Ordering},
    thread,
    time::Duration,
};

const DEFAULT_THREADS: &str = "4";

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

#[cfg(unix)]
pub(super) fn configure_process_group(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    cmd.process_group(0);
}

#[cfg(not(unix))]
pub(super) fn configure_process_group(_cmd: &mut Command) {}

#[cfg(unix)]
pub(super) fn kill_process_tree(child: &mut std::process::Child) {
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
pub(super) fn kill_process_tree(child: &mut std::process::Child) {
    let _ = child.kill();
    let _ = child.wait();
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
pub(super) fn run_whisper_cli_once(
    binary: &Path,
    model_path: &Path,
    vad_model_path: Option<&Path>,
    wav_path: &Path,
    out_prefix: &Path,
    opts: &TranscribeOptions,
    cancel: &AtomicBool,
    on_progress: &mut impl FnMut(u32),
) -> Result<(String, Vec<RawSegment>)> {
    super::check_cancel(cancel)?;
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
