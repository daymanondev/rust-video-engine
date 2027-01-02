//! Optional sibling proxies and managed cache proxies for zero-based CFR
//! sources. Playback, final positioning and MP4 export always use the original.
use crate::decode::{Backend, Decoder, Info};
use anyhow::{Result, bail, ensure};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub const MAX_CACHE_BYTES: u64 = 256 << 20;

/// Managed cache directory for automatic timeline proxies. Override with
/// `RVE_PROXY_DIR` to isolate runs or redirect storage.
pub fn cache_dir() -> PathBuf {
    std::env::var_os("RVE_PROXY_DIR")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("rust-video-engine-proxies"))
}

fn compatible(source: Info, proxy: Info) -> bool {
    source.frames == proxy.frames
        && source.rate == proxy.rate
        && proxy.width < source.width
        && proxy.height < source.height
        && (source.width as i64 * proxy.height as i64 - source.height as i64 * proxy.width as i64)
            .abs()
            <= 2 * i64::from(source.width.max(source.height))
}

pub fn eligible_for_auto_proxy(source: Info) -> bool {
    let pw = (source.width / 4) * 2;
    let ph = (source.height / 4) * 2;
    pw >= 2
        && ph >= 2
        && (source.width >= 320 || source.height >= 320)
        && compatible(
            source,
            Info {
                width: pw,
                height: ph,
                ..source
            },
        )
}

/// Probe a specific candidate proxy file without trusting its name or loading
/// it into the GPU.
pub fn probe_candidate(
    source_path: &Path,
    source: Info,
    candidate: &Path,
) -> Result<Option<(PathBuf, Info)>> {
    if !candidate.is_file() {
        return Ok(None);
    }
    ensure!(
        candidate.metadata()?.modified()? >= source_path.metadata()?.modified()?,
        "stale proxy"
    );
    let mut decoder = Decoder::open_with(candidate, Backend::Software)?;
    let info = decoder.info();
    ensure!(
        compatible(source, info),
        "proxy dimensions, frame count or rate mismatch"
    );
    decoder.read(0)?;
    Ok(Some((candidate.to_path_buf(), info)))
}

/// Probe the sibling `<source>.proxy.mp4` sidecar without trusting its filename
/// or loading it into the GPU.
pub fn probe(path: &Path, source: Info) -> Result<Option<(PathBuf, Info)>> {
    let mut name = path.as_os_str().to_owned();
    name.push(".proxy.mp4");
    let proxy = PathBuf::from(name);
    probe_candidate(path, source, &proxy)
}

pub fn cache_path(cache_dir: &Path, canonical_source: &Path) -> Result<PathBuf> {
    let meta = canonical_source.metadata()?;
    let modified_ns = meta
        .modified()?
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_nanos();
    let mut hasher = Sha256::new();
    hasher.update(canonical_source.as_os_str().as_encoded_bytes());
    hasher.update(meta.len().to_le_bytes());
    hasher.update(modified_ns.to_le_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(32);
    for b in &digest[..16] {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok(cache_dir.join(format!("rve-{hex}.proxy.mp4")))
}

fn ffmpeg_command() -> Command {
    // Finder launches apps without the Homebrew directories on PATH.
    let mut command = Command::new("ffmpeg");
    if let Some(path) = std::env::var_os("PATH") {
        let mut paths = std::env::split_paths(&path).collect::<Vec<_>>();
        paths.extend(["/opt/homebrew/bin".into(), "/usr/local/bin".into()]);
        if let Ok(search) = std::env::join_paths(paths) {
            command.env("PATH", search);
        }
    }
    command
}

/// Return a compatible manual sibling proxy if present, otherwise generate and
/// validate a half-size cached proxy inside `cache_dir`.
pub fn ensure_cached(
    source_path: &Path,
    source: Info,
    cache_dir: &Path,
    cancel: &AtomicBool,
) -> Result<Option<PathBuf>> {
    let canonical = source_path.canonicalize()?;
    if let Ok(Some((sibling, _))) = probe(&canonical, source) {
        return Ok(Some(sibling));
    }
    if !eligible_for_auto_proxy(source) {
        return Ok(None);
    }
    fs::create_dir_all(cache_dir)?;
    let target = cache_path(cache_dir, &canonical)?;
    if let Ok(Some((existing, _))) = probe_candidate(&canonical, source, &target) {
        return Ok(Some(existing));
    }
    ensure!(!cancel.load(Ordering::Acquire), "Proxy generation canceled");
    let tmp = tempfile::Builder::new()
        .prefix(".tmp-proxy-")
        .suffix(".mp4")
        .tempfile_in(cache_dir)?;
    let log = tempfile::Builder::new()
        .prefix(".tmp-proxy-")
        .suffix(".log")
        .tempfile_in(cache_dir)?;
    let mut cmd = ffmpeg_command();
    cmd.args(["-nostdin", "-v", "error", "-y", "-i"])
        .arg(&canonical)
        .args(["-map", "0:v:0", "-an"]);
    if Decoder::is_zero_based_cfr(&canonical) {
        cmd.args([
            "-vf",
            "scale=trunc(iw/4)*2:trunc(ih/4)*2:out_color_matrix=bt709:out_range=tv,format=yuv420p",
            "-fps_mode",
            "passthrough",
        ]);
    } else {
        cmd.args([
            "-vf",
            &format!(
                "fps={}/{},scale=trunc(iw/4)*2:trunc(ih/4)*2:out_color_matrix=bt709:out_range=tv,format=yuv420p",
                source.rate[0], source.rate[1]
            ),
            "-frames:v",
            &source.frames.to_string(),
        ]);
    }
    let mut child = cmd
        .args([
            "-c:v",
            "h264_videotoolbox",
            "-b:v",
            "1600k",
            "-g",
            "15",
            "-bf",
            "0",
            "-colorspace",
            "bt709",
            "-color_range",
            "tv",
            "-f",
            "mp4",
        ])
        .arg(tmp.path())
        .stdin(Stdio::null())
        .stderr(log.reopen()?)
        .spawn()?;
    let status = loop {
        if cancel.load(Ordering::Acquire) {
            let _ = child.kill();
            let _ = child.wait();
            bail!("Proxy generation canceled");
        }
        if let Some(status) = child.try_wait()? {
            break status;
        }
        thread::sleep(Duration::from_millis(25));
    };
    if !status.success() {
        let mut msg = String::new();
        let _ = fs::File::open(log.path())?
            .take(1024)
            .read_to_string(&mut msg);
        if !msg.trim().is_empty() {
            bail!("Proxy FFmpeg failed: {}", msg.trim());
        }
        bail!("Proxy FFmpeg exited with {status}");
    }
    ensure!(
        probe_candidate(&canonical, source, tmp.path())?.is_some(),
        "Generated proxy failed validation"
    );
    tmp.persist(&target)?;
    Ok(Some(target))
}

fn is_cache_proxy(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.strip_prefix("rve-")?.strip_suffix(".proxy.mp4"))
        .is_some_and(|hash| {
            hash.len() == 32
                && hash
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
}

pub fn prune_cache_in(
    cache_dir: &Path,
    max_bytes: u64,
    protected: &HashSet<PathBuf>,
) -> Result<usize> {
    if !cache_dir.is_dir() {
        return Ok(0);
    }
    let mut entries: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    let mut total = 0u64;
    for entry in fs::read_dir(cache_dir)? {
        let entry = entry?;
        let path = entry.path();
        if !is_cache_proxy(&path) {
            continue;
        }
        let meta = match entry.metadata() {
            Ok(m) if m.is_file() => m,
            _ => continue,
        };
        let len = meta.len();
        total = total.saturating_add(len);
        if !protected.contains(&path) {
            let modified = meta.modified().unwrap_or(UNIX_EPOCH);
            entries.push((path, len, modified));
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

pub fn clear_cache_in(cache_dir: &Path) -> Result<usize> {
    if !cache_dir.is_dir() {
        return Ok(0);
    }
    let mut removed = 0usize;
    for entry in fs::read_dir(cache_dir)? {
        let entry = entry?;
        let path = entry.path();
        if !is_cache_proxy(&path) {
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validate_sidecar() {
        let original = Info {
            width: 1080,
            height: 1920,
            frames: 3305,
            rate: [30, 1],
            rotation: 0,
            full_range: false,
            matrix: crate::decode::ColorMatrix::Bt709,
        };
        let proxy = Info {
            width: 540,
            height: 960,
            ..original
        };
        assert!(compatible(original, proxy));
        assert!(eligible_for_auto_proxy(original));
        assert!(!eligible_for_auto_proxy(Info {
            width: 160,
            height: 120,
            ..original
        }));
        for bad in [
            Info {
                frames: 3304,
                ..proxy
            },
            Info {
                rate: [24, 1],
                ..proxy
            },
            Info {
                height: 500,
                ..proxy
            },
            original,
        ] {
            assert!(!compatible(original, bad));
        }
    }

    #[test]
    fn prune_and_clear_respect_protected_entries() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let a = dir
            .path()
            .join("rve-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.proxy.mp4");
        let b = dir
            .path()
            .join("rve-bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb.proxy.mp4");
        let c = dir
            .path()
            .join("rve-cccccccccccccccccccccccccccccccc.proxy.mp4");
        let other = dir.path().join("keep.txt");
        let manual = dir.path().join("original.mp4.proxy.mp4");
        let unknown = dir
            .path()
            .join("0123456789abcdef0123456789abcdef.proxy.mp4");
        fs::write(&manual, b"manual")?;
        fs::write(&unknown, b"unknown")?;
        fs::write(&a, vec![0u8; 60])?;
        thread::sleep(Duration::from_millis(15));
        fs::write(&b, vec![0u8; 60])?;
        thread::sleep(Duration::from_millis(15));
        fs::write(&c, vec![0u8; 60])?;
        fs::write(&other, b"unrelated")?;

        let mut protected = HashSet::new();
        protected.insert(a.clone());
        let evicted = prune_cache_in(dir.path(), 120, &protected)?;
        assert_eq!(evicted, 1);
        assert!(a.exists());
        assert!(!b.exists());
        assert!(c.exists());
        assert!(other.exists());

        assert_eq!(clear_cache_in(dir.path())?, 2);
        assert!(!a.exists());
        assert!(!c.exists());
        assert!(other.exists());
        assert_eq!(fs::read(manual)?, b"manual");
        assert_eq!(fs::read(unknown)?, b"unknown");
        Ok(())
    }

    #[test]
    fn cache_path_is_stable_and_changes_with_source() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let src = dir.path().join("video 🐝.mp4");
        fs::write(&src, b"abc")?;
        let canonical = src.canonicalize()?;
        let first = cache_path(dir.path(), &canonical)?;
        let second = cache_path(dir.path(), &canonical)?;
        assert_eq!(first, second);
        assert!(is_cache_proxy(&first));

        fs::write(&src, b"abcdef")?;
        let third = cache_path(dir.path(), &canonical)?;
        assert_ne!(first, third);
        Ok(())
    }
}
