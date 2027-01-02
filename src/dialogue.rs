//! Local AI dialogue isolation ("Keep Dialogue") powered by ONNX Runtime in an
//! isolated subprocess (`dialogue-worker`). Supports Bandit v2 (48 kHz speech head)
//! and UVR-MDX-NET-Voc_FT (44.1 -> 48 kHz vocal head) with SHA-256 verified model
//! downloads, LRU WAV caching, and exact 48 kHz stereo timeline frame alignment.
mod cache;
mod models;
mod ort;
mod process;
pub mod stft;
#[cfg(test)]
mod tests;

pub use cache::{MAX_DIALOGUE_CACHE_BYTES, cache_dir, clear_cache, clear_cache_in, prune_cache_in};
pub use models::{
    DialoguePreset, ModelSpec, ModelStatus, ensure_model, model_dir, model_statuses,
    ort_library_path,
};
pub use ort::run_worker;
pub use process::find_worker_binary;

use crate::{
    audio::{EXPORT_RATE, input, sample_at},
    timeline::{Clip, Project},
};
type Stereo = [f32; 2];
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fmt::Write as _,
    fs::{self, File},
    io::{BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant, UNIX_EPOCH},
};

pub const DEFAULT_PREVIEW_SECONDS: f64 = 10.0;
pub const MAX_PREVIEW_SECONDS: f64 = 60.0;
const SILENCE_PEAK_THRESHOLD: f32 = 1e-4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ProgressStage {
    PreparingAudio = 0,
    DownloadingModel = 1,
    Isolating = 2,
}

impl ProgressStage {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::DownloadingModel,
            2 => Self::Isolating,
            _ => Self::PreparingAudio,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IsolateReport {
    pub wav_path: PathBuf,
    pub model: String,
    pub license: String,
    pub start_frame: u32,
    pub end_frame: u32,
    pub stereo_frames: usize,
    pub duration_sec: f64,
    pub cache_hit: bool,
    pub input_rms_dbfs: f32,
    pub output_rms_dbfs: f32,
    pub elapsed_ms: u64,
}

fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    ensure!(
        !cancel.load(Ordering::Acquire),
        "Dialogue isolation canceled"
    );
    Ok(())
}

fn hex_digest(digest: impl AsRef<[u8]>) -> String {
    let mut out = String::with_capacity(digest.as_ref().len() * 2);
    for b in digest.as_ref() {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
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

pub fn rms_dbfs(stereo: &[Stereo]) -> f32 {
    if stereo.is_empty() {
        return -120.0;
    }
    let sum_sq: f64 = stereo
        .iter()
        .map(|&[l, r]| 0.5 * (f64::from(l) * f64::from(l) + f64::from(r) * f64::from(r)))
        .sum();
    let rms = (sum_sq / stereo.len() as f64).sqrt();
    if rms <= 1e-6 {
        -120.0
    } else {
        (20.0 * rms.log10()) as f32
    }
}

/// Compute a `[start, end)` preview window of up to `max_seconds` inside `clip`,
/// anchored at `playhead` and shifting earlier if the playhead is near the clip end.
pub fn preview_window(clip: &Clip, playhead: u32, max_seconds: f64, fps: f64) -> (u32, u32) {
    let clamped_sec = max_seconds.clamp(0.1, MAX_PREVIEW_SECONDS);
    let safe_fps = if fps.is_finite() && fps > 0.0 {
        fps
    } else {
        30.0
    };
    let window_len = (clamped_sec * safe_fps).round().max(1.0) as u32;
    let clip_end = clip.end();
    if clip.length <= window_len {
        return (clip.at, clip_end);
    }
    let min_tail = (3.0 * safe_fps).round().max(1.0) as u32;
    let mut start = playhead.clamp(clip.at, clip_end - 1);
    if clip_end - start < clip.length.min(min_tail) {
        start = clip_end.saturating_sub(window_len).max(clip.at);
    }
    let end = start.saturating_add(window_len).min(clip_end);
    (start, end)
}

/// Compute source sample range `[s0, s1)` at `EXPORT_RATE` (48 kHz) matching
/// `TimelineMix` rounding so separated stems align sample-accurately.
pub fn clip_sample_range_48k(
    project: &Project,
    clip: &Clip,
    start_frame: u32,
    end_frame: u32,
) -> (usize, usize) {
    let info = project.info();
    let sample = |index| sample_at(index, info, EXPORT_RATE);
    let clip_at = sample(clip.at);
    let delta = sample(clip.at.abs_diff(clip.source));
    let clip_first = if clip.source >= clip.at {
        clip_at + delta
    } else {
        clip_at - delta
    };
    let s0 = clip_first + sample(start_frame) - clip_at;
    let s1 = clip_first + sample(end_frame) - clip_at;
    (s0, s1)
}

/// Read a stereo 48 kHz PCM16 RIFF WAV file into `[f32; 2]` samples.
pub fn read_stereo_wav_48k(path: &Path) -> Result<Vec<Stereo>> {
    let mut r = BufReader::new(File::open(path)?);
    let mut riff = [0u8; 12];
    r.read_exact(&mut riff).context("Invalid WAV header")?;
    ensure!(
        &riff[0..4] == b"RIFF" && &riff[8..12] == b"WAVE",
        "Expected RIFF WAVE file: {}",
        path.display()
    );
    let mut fmt_ok = false;
    let mut out = Vec::new();
    let mut got_data = false;
    loop {
        let mut hdr = [0u8; 8];
        if r.read_exact(&mut hdr).is_err() {
            break;
        }
        let id = &hdr[0..4];
        let size = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as usize;
        if id == b"fmt " {
            ensure!(size >= 16, "Truncated WAV fmt chunk");
            let mut fmt = vec![0u8; size];
            r.read_exact(&mut fmt)?;
            let format = u16::from_le_bytes([fmt[0], fmt[1]]);
            let channels = u16::from_le_bytes([fmt[2], fmt[3]]);
            let rate = u32::from_le_bytes([fmt[4], fmt[5], fmt[6], fmt[7]]);
            let bits = u16::from_le_bytes([fmt[14], fmt[15]]);
            ensure!(
                format == 1 && channels == 2 && rate == EXPORT_RATE && bits == 16,
                "Expected stereo 48 kHz PCM16 WAV (got format={format} ch={channels} rate={rate} bits={bits})"
            );
            fmt_ok = true;
        } else if id == b"data" {
            ensure!(fmt_ok, "WAV data chunk before fmt chunk");
            ensure!(
                size.is_multiple_of(4),
                "Misaligned stereo PCM16 WAV data chunk"
            );
            let mut raw = vec![0u8; size];
            r.read_exact(&mut raw)?;
            out.reserve(size / 4);
            for frame in raw.chunks_exact(4) {
                let l = i16::from_le_bytes([frame[0], frame[1]]) as f32 / 32768.0;
                let rr = i16::from_le_bytes([frame[2], frame[3]]) as f32 / 32768.0;
                out.push([l, rr]);
            }
            got_data = true;
            break;
        } else {
            let skip = size + (size & 1);
            std::io::copy(&mut r.by_ref().take(skip as u64), &mut std::io::sink())?;
        }
        if id == b"fmt " && (size & 1) == 1 {
            let mut pad = [0u8; 1];
            let _ = r.read_exact(&mut pad);
        }
    }
    ensure!(
        fmt_ok && got_data,
        "Incomplete WAV file: {}",
        path.display()
    );
    Ok(out)
}

/// Atomically write stereo 48 kHz PCM16 RIFF WAV to `path` (replacing `path` if it exists).
pub fn write_stereo_wav_48k(path: &Path, stereo: &[Stereo]) -> Result<()> {
    let data_bytes = u32::try_from(stereo.len().checked_mul(4).context("WAV size overflow")?)
        .context("Audio slice exceeds RIFF WAV limit")?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let mut tmp = tempfile::Builder::new()
        .prefix(".tmp-dialogue-wav-")
        .suffix(".wav")
        .tempfile_in(parent)?;
    {
        let mut w = BufWriter::with_capacity(64 * 1024, &mut tmp);
        w.write_all(b"RIFF")?;
        w.write_all(&(36 + data_bytes).to_le_bytes())?;
        w.write_all(b"WAVEfmt ")?;
        w.write_all(&16u32.to_le_bytes())?;
        w.write_all(&1u16.to_le_bytes())?;
        w.write_all(&2u16.to_le_bytes())?;
        w.write_all(&EXPORT_RATE.to_le_bytes())?;
        w.write_all(&(EXPORT_RATE * 4).to_le_bytes())?;
        w.write_all(&4u16.to_le_bytes())?;
        w.write_all(&16u16.to_le_bytes())?;
        w.write_all(b"data")?;
        w.write_all(&data_bytes.to_le_bytes())?;
        for &[l, r] in stereo {
            let ql = (l.clamp(-1.0, 1.0) * 32767.0).round() as i16;
            let qr = (r.clamp(-1.0, 1.0) * 32767.0).round() as i16;
            w.write_all(&ql.to_le_bytes())?;
            w.write_all(&qr.to_le_bytes())?;
        }
        w.flush()?;
    }
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    Ok(())
}

/// Extract `[start_sample, end_sample)` at 48 kHz stereo f32 and compute peak amplitude.
pub fn extract_stereo_48k(
    path: &Path,
    start_sample: usize,
    end_sample: usize,
    cancel: &AtomicBool,
) -> Result<(Vec<Stereo>, f32)> {
    if end_sample <= start_sample {
        return Ok((Vec::new(), 0.0));
    }
    let expected = end_sample - start_sample;
    let mut pcm = Vec::with_capacity(expected.min(EXPORT_RATE as usize * 120));
    let mut peak = 0.0_f32;
    let mut cursor = 0usize;
    input::decode(path, EXPORT_RATE, end_sample, |chunk| {
        check_cancel(cancel)?;
        let limit = cursor + chunk.len();
        if limit > start_sample && cursor < end_sample {
            let lo = start_sample.saturating_sub(cursor);
            let hi = end_sample.min(limit) - cursor;
            for &[l, r] in &chunk[lo..hi] {
                peak = peak.max(l.abs()).max(r.abs());
                pcm.push([l, r]);
            }
        }
        cursor = limit;
        Ok(())
    })?;
    Ok((pcm, peak))
}

/// Isolate dialogue from a clip (or frame sub-range `[start, end)` within that clip),
/// storing the exact-length stereo 48 kHz PCM16 result in the managed dialogue cache.
pub fn isolate_clip_range(
    project: &Project,
    lane: usize,
    clip_index: usize,
    frame_range: Option<(u32, u32)>,
    model: &ModelSpec,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(ProgressStage, u32),
) -> Result<IsolateReport> {
    check_cancel(cancel)?;
    let started = Instant::now();
    let clip = project
        .tracks
        .get(lane)
        .and_then(|t| t.get(clip_index))
        .context("Selected clip does not exist")?;
    ensure!(
        clip.path.is_file(),
        "Missing media: {}",
        clip.path.display()
    );

    let (start_frame, end_frame) = match frame_range {
        Some((s, e)) => {
            ensure!(
                s >= clip.at && s < e && e <= clip.end(),
                "Isolation frame range {s}..{e} outside clip ({}..{})",
                clip.at,
                clip.end()
            );
            (s, e)
        }
        None => (clip.at, clip.end()),
    };
    let (s0, s1) = clip_sample_range_48k(project, clip, start_frame, end_frame);
    ensure!(s1 > s0, "Selected range contains zero audio frames");
    let expected_frames = s1 - s0;
    let duration_sec = (expected_frames as f64 / f64::from(EXPORT_RATE) * 1000.0).round() / 1000.0;

    let (canon_src, src_len, src_mtime) = file_fingerprint(&clip.path)?;
    let (model_path, model_fp) = models::ensure_model(model, cancel, &mut on_progress)?;
    let cdir = cache_dir();
    let cache_file =
        cache::dialogue_cache_path(&cdir, &canon_src, src_len, src_mtime, s0, s1, &model_fp);

    let (cache_hit, in_db, out_db) = if let Ok(cached_pcm) = read_stereo_wav_48k(&cache_file)
        && cached_pcm.len() == expected_frames
    {
        on_progress(ProgressStage::Isolating, 100);
        let out_db = rms_dbfs(&cached_pcm);
        // Report input RMS without forcing a full decode when cache hits? Quick decode is cheap for short clips.
        (true, f32::NAN, out_db)
    } else {
        on_progress(ProgressStage::PreparingAudio, 0);
        let (mut pcm, peak) = extract_stereo_48k(&canon_src, s0, s1, cancel)?;
        ensure!(
            !pcm.is_empty(),
            "Clip has no audio samples in the selected range"
        );
        if pcm.len() < expected_frames {
            pcm.resize(expected_frames, [0.0, 0.0]);
        } else if pcm.len() > expected_frames {
            pcm.truncate(expected_frames);
        }
        let in_db = rms_dbfs(&pcm);
        let scratch = tempfile::tempdir()?;
        let out_tmp = scratch.path().join("isolated.wav");
        if peak < SILENCE_PEAK_THRESHOLD {
            let silent = vec![[0.0_f32, 0.0_f32]; expected_frames];
            write_stereo_wav_48k(&out_tmp, &silent)?;
            on_progress(ProgressStage::Isolating, 100);
        } else {
            let in_tmp = scratch.path().join("input.wav");
            write_stereo_wav_48k(&in_tmp, &pcm)?;
            on_progress(ProgressStage::Isolating, 0);
            process::run_worker_subprocess(
                model.worker_kind(),
                &model_path,
                &in_tmp,
                &out_tmp,
                cancel,
                &mut |pct| on_progress(ProgressStage::Isolating, pct),
            )?;
            check_cancel(cancel)?;
            let mut out_pcm = read_stereo_wav_48k(&out_tmp)?;
            if out_pcm.len() != expected_frames {
                out_pcm.resize(expected_frames, [0.0, 0.0]);
                write_stereo_wav_48k(&out_tmp, &out_pcm)?;
            }
        }
        let out_pcm = read_stereo_wav_48k(&out_tmp)?;
        let out_db = rms_dbfs(&out_pcm);
        check_cancel(cancel)?;
        cache::publish_cached_wav(&out_tmp, &cache_file)?;
        (false, in_db, out_db)
    };

    let mut protected = HashSet::new();
    protected.insert(cache_file.clone());
    let _ = prune_cache_in(&cdir, MAX_DIALOGUE_CACHE_BYTES, &protected);

    check_cancel(cancel)?;
    Ok(IsolateReport {
        wav_path: cache_file,
        model: model.label(),
        license: model.license().to_owned(),
        start_frame,
        end_frame,
        stereo_frames: expected_frames,
        duration_sec,
        cache_hit,
        input_rms_dbfs: if in_db.is_nan() { out_db } else { in_db },
        output_rms_dbfs: out_db,
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

/// Stage and publish a new `.wav` file without clobbering existing files.
pub fn publish_wav_noclobber(src_wav: &Path, dest: &Path) -> Result<PathBuf> {
    ensure!(
        dest.extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("wav")),
        "Expected a .wav output file: {}",
        dest.display()
    );
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let dir = parent.canonicalize()?;
    let target = dir.join(dest.file_name().context("Missing WAV filename")?);
    let mut tmp = tempfile::NamedTempFile::new_in(&dir)?;
    let mut src = File::open(src_wav)?;
    std::io::copy(&mut src, &mut tmp)?;
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(&target)
        .with_context(|| format!("Cannot write WAV to an existing file: {}", target.display()))?;
    Ok(target)
}

/// Publish a new `.wav` file before committing a project write; roll back the
/// newly created file (verified by device/inode) if `commit` fails.
pub fn with_new_wav<T>(
    src_wav: &Path,
    dest: &Path,
    commit: impl FnOnce(&Path) -> Result<T>,
) -> Result<(T, PathBuf)> {
    use std::os::unix::fs::MetadataExt;
    ensure!(
        dest.extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("wav")),
        "Expected a .wav output file: {}",
        dest.display()
    );
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let dir = parent.canonicalize()?;
    let target = dir.join(dest.file_name().context("Missing WAV filename")?);
    let mut tmp = tempfile::NamedTempFile::new_in(&dir)?;
    let mut src = File::open(src_wav)?;
    std::io::copy(&mut src, &mut tmp)?;
    tmp.as_file().sync_all()?;
    let ours = tmp.as_file().metadata()?;
    let _open = tmp
        .persist_noclobber(&target)
        .with_context(|| format!("Cannot write WAV to an existing file: {}", target.display()))?;
    match commit(&target) {
        Ok(value) => Ok((value, target)),
        Err(err) => {
            if let Ok(current) = target.symlink_metadata()
                && (ours.dev(), ours.ino()) == (current.dev(), current.ino())
            {
                fs::remove_file(&target).context("Project write failed and WAV cleanup failed")?;
            }
            Err(err)
        }
    }
}
