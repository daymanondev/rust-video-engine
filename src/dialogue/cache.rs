use super::hex_digest;
use anyhow::{Context, Result};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub const MAX_DIALOGUE_CACHE_BYTES: u64 = 512 << 20;

pub fn cache_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("RVE_DIALOGUE_CACHE_DIR").filter(|s| !s.is_empty()) {
        return PathBuf::from(dir);
    }
    if let Some(home) = std::env::var_os("HOME").filter(|s| !s.is_empty()) {
        return PathBuf::from(home).join("Library/Caches/bee-editor/dialogue");
    }
    std::env::temp_dir().join("rust-video-engine-dialogue-cache")
}

pub fn cache_hash_prefix(path: &Path) -> Option<&str> {
    path.file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.strip_prefix("rve-dialogue-")?.strip_suffix(".wav"))
        .filter(|hash| {
            hash.len() == 32
                && hash
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
}

pub fn is_cache_wav(path: &Path) -> bool {
    cache_hash_prefix(path).is_some()
}

pub(super) fn dialogue_cache_path(
    cache_dir: &Path,
    canonical_source: &Path,
    source_len: u64,
    source_mtime_ns: u128,
    start_sample: usize,
    end_sample: usize,
    model_fp: &str,
) -> PathBuf {
    let mut hasher = Sha256::new();
    hasher.update(b"bee-editor-dialogue-cache-v1\0");
    hasher.update(canonical_source.as_os_str().as_encoded_bytes());
    hasher.update(b"\0");
    hasher.update(source_len.to_le_bytes());
    hasher.update(source_mtime_ns.to_le_bytes());
    hasher.update((start_sample as u64).to_le_bytes());
    hasher.update((end_sample as u64).to_le_bytes());
    hasher.update(model_fp.as_bytes());
    let hex = hex_digest(hasher.finalize());
    cache_dir.join(format!("rve-dialogue-{}.wav", &hex[..32]))
}

pub fn prune_cache_in(dir: &Path, max_bytes: u64, protected: &HashSet<PathBuf>) -> Result<usize> {
    if !dir.is_dir() {
        return Ok(0);
    }
    let protected_names: HashSet<_> = protected
        .iter()
        .filter(|p| is_cache_wav(p))
        .filter_map(|p| p.file_name().map(|n| n.to_os_string()))
        .collect();
    let mut entries: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    let mut total = 0u64;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if !is_cache_wav(&path) {
            continue;
        }
        let meta = match entry.metadata() {
            Ok(m) if m.is_file() => m,
            _ => continue,
        };
        let len = meta.len();
        total = total.saturating_add(len);
        let is_protected = protected.contains(&path)
            || path
                .file_name()
                .is_some_and(|n| protected_names.contains(n));
        if !is_protected {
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
        if !is_cache_wav(&path) {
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

pub(super) fn publish_cached_wav(tmp_src: &Path, cache_path: &Path) -> Result<()> {
    let dir = cache_path.parent().context("Missing dialogue cache dir")?;
    fs::create_dir_all(dir)?;
    let mut tmp = tempfile::Builder::new()
        .prefix(".tmp-dialogue-cache-")
        .suffix(".wav")
        .tempfile_in(dir)?;
    let mut src = fs::File::open(tmp_src)?;
    std::io::copy(&mut src, &mut tmp)?;
    tmp.as_file().sync_all()?;
    tmp.persist(cache_path)?;
    Ok(())
}
