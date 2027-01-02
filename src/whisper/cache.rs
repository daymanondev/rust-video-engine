use super::{CachedTranscript, TranscribeOptions, hex_digest};
use anyhow::{Context, Result};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub const MAX_TRANSCRIPT_CACHE_BYTES: u64 = 64 << 20;
pub fn cache_dir() -> PathBuf {
    std::env::var_os("RVE_WHISPER_CACHE_DIR")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("rust-video-engine-whisper-cache"))
}

pub(super) fn is_cache_transcript(path: &Path) -> bool {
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
pub(super) fn transcript_cache_path(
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
    hasher.update(b"bee-editor-whisper-cache-v2\0");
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

pub(super) fn read_cached_transcript(path: &Path) -> Option<CachedTranscript> {
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

pub(super) fn write_cached_transcript(path: &Path, payload: &CachedTranscript) -> Result<()> {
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
