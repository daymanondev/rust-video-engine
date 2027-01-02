//! Local speech-to-text transcription powered by `whisper.cpp` (`whisper-cli`).
//!
//! Extracts 16 kHz mono PCM through FFmpeg `swresample`, downloads official
//! GGML models on demand with SHA-256 verification into a user cache outside
//! the repository, caches per-slice results atomically, and projects detected
//! speech cues back onto timeline frames using rational frame rounding.
mod audio;
mod cache;
mod inference;
mod models;
mod process;
#[cfg(test)]
mod tests;

use audio::extract_mono_16k;
pub use audio::select_dialogue_clips;
pub use cache::{
    MAX_TRANSCRIPT_CACHE_BYTES, cache_dir, clear_cache, clear_cache_in, prune_cache_in,
};
use cache::{read_cached_transcript, transcript_cache_path, write_cached_transcript};
pub use models::*;

pub use process::{find_binary, is_non_speech_hallucination, parse_whisper_json};

use crate::{
    audio::sample_at,
    timeline::{
        Caption, Project,
        srt::{self, normalize_text, resolve_overlaps, validate_text},
    },
};
use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fmt::Write as _,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant, UNIX_EPOCH},
};

pub const WHISPER_RATE: u32 = 16_000;
const SILENCE_PEAK_THRESHOLD: f32 = 1e-4;
const DEFAULT_MAX_CHARS: usize = 42;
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

/// Common JSON options for agent operations and direct MCP requests.
pub(crate) struct Request<'a> {
    pub clip_id: Option<&'a str>,
    pub track: Option<usize>,
    pub language: Option<&'a str>,
    pub model: Option<&'a str>,
    pub translate: Option<bool>,
    pub max_chars: Option<usize>,
    pub vad: Option<bool>,
    pub replace: Option<bool>,
}

impl Request<'_> {
    pub fn resolve(
        self,
        base: Option<&Path>,
        lookup: impl FnOnce(&str) -> Result<(usize, usize)>,
    ) -> Result<TranscribeOptions> {
        let scope = match (self.clip_id, self.track) {
            (Some(_), Some(_)) => bail!("Provide either clipId or track, not both"),
            (Some(id), None) => {
                let (lane, idx) = lookup(id)?;
                Scope::Clip(lane, idx)
            }
            (_, Some(0)) => bail!("Tracks start at 1"),
            (_, Some(track)) => Scope::Track(track - 1),
            _ => Scope::Auto,
        };
        let model = match self.model {
            Some(raw) => match (base, ModelSpec::parse(raw)?) {
                (Some(dir), ModelSpec::Custom(path)) => ModelSpec::Custom(dir.join(path)),
                (_, spec) => spec,
            },
            None => ModelSpec::from_env_or_default()?,
        };
        Ok(TranscribeOptions {
            language: self.language.unwrap_or("auto").to_owned(),
            model,
            scope,
            translate: self.translate.unwrap_or(false),
            max_chars: self.max_chars.unwrap_or(DEFAULT_MAX_CHARS),
            vad: self.vad.unwrap_or(true),
            replace: self.replace,
        })
    }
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

fn hex_digest(digest: impl AsRef<[u8]>) -> String {
    let mut out = String::with_capacity(digest.as_ref().len() * 2);
    for b in digest.as_ref() {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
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
        let mut at_seam = idx > 0;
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
            // Match at most one detection from each side of this seam.
            if std::mem::take(&mut at_seam)
                && let Some(prev) = out.last()
            {
                let same_text = prev.text.eq_ignore_ascii_case(&seg.text);
                let overlaps = abs_from < prev.to_ms && prev.from_ms < abs_to;
                if same_text && overlaps {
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

fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    ensure!(!cancel.load(Ordering::Acquire), "Transcription canceled");
    Ok(())
}

pub fn transcribe_project(
    project: &Project,
    opts: &TranscribeOptions,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(ProgressStage, u32),
) -> Result<TranscribeReport> {
    check_cancel(cancel)?;
    let started = Instant::now();
    let language = validate_language(&opts.language)?;
    let mut normalized_opts = opts.clone();
    normalized_opts.language = language;

    let selected = audio::select_sources(project, &normalized_opts.scope, cancel)?;
    check_cancel(cancel)?;
    if selected.is_empty() {
        return Ok(TranscribeReport {
            captions: Vec::new(),
            detected_language: String::new(),
            model: opts.model.label(),
            clips_processed: 0,
            cache_hits: 0,
            elapsed_ms: started.elapsed().as_millis() as u64,
        });
    }
    let binary = find_binary()?;
    let (model_path, model_fp) = ensure_model(&normalized_opts.model, cancel, &mut on_progress)?;
    let vad_path = match (&normalized_opts.model, normalized_opts.vad) {
        (_, false) => None,
        (ModelSpec::Custom(_), true) => {
            // Never request a download for an explicitly local model.
            let path = model_dir().join(SILERO_VAD_FILENAME);
            has_valid_model_file(&path, Some(SILERO_VAD_SIZE_BYTES)).then_some(path)
        }
        (_, true) => Some(ensure_vad_model(cancel, &mut on_progress)?),
    };
    normalized_opts.vad = vad_path.is_some();

    let info = project.info();
    let cdir = cache_dir();
    let scratch = tempfile::tempdir()?;
    let inference = inference::Inference {
        binary: &binary,
        model: &model_path,
        vad: vad_path.as_deref(),
        options: &normalized_opts,
        scratch: scratch.path(),
        cancel,
    };
    let mut all_cues: Vec<Caption> = Vec::new();
    let mut replacement_ranges = Vec::new();
    let mut detected_language = String::new();
    let mut cache_hits = 0usize;
    let mut protected_cache = HashSet::new();
    let total_clips = selected.len();

    for (pos, &(lane, idx)) in selected.iter().enumerate() {
        check_cancel(cancel)?;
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
            let (mono, peak) = extract_mono_16k(&canon_src, s0, s1, cancel)?;
            let cached = if mono.is_empty() || peak < SILENCE_PEAK_THRESHOLD {
                CachedTranscript {
                    detected_language: String::new(),
                    segments: Vec::new(),
                }
            } else {
                inference.transcribe(&mono, pos, total_clips, &mut on_progress)?
            };
            check_cancel(cancel)?;
            let _ = write_cached_transcript(&cache_file, &cached);
            protected_cache.insert(cache_file);
            cached
        };

        if detected_language.is_empty() && !result.detected_language.is_empty() {
            detected_language = result.detected_language;
        }
        append_segments(
            &mut all_cues,
            &mut replacement_ranges,
            clip,
            project.rate,
            result.segments,
        );
    }

    let _ = prune_cache_in(&cdir, MAX_TRANSCRIPT_CACHE_BYTES, &protected_cache);
    let replace = opts.replace.unwrap_or(matches!(opts.scope, Scope::Auto));
    if !replace && !replacement_ranges.is_empty() {
        keep_unselected_cues(&mut all_cues, &mut replacement_ranges, &project.captions);
    }
    let captions = resolve_overlaps(all_cues)?;
    if detected_language.is_empty() && normalized_opts.language != "auto" {
        detected_language = normalized_opts.language;
    }

    check_cancel(cancel)?;
    Ok(TranscribeReport {
        captions,
        detected_language,
        model: normalized_opts.model.label(),
        clips_processed: total_clips,
        cache_hits,
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

fn append_segments(
    all_cues: &mut Vec<Caption>,
    replacement_ranges: &mut Vec<(u32, u32)>,
    clip: &crate::timeline::Clip,
    rate: [i32; 2],
    segments: Vec<RawSegment>,
) {
    let clip_end = clip.end();
    let before = all_cues.len();
    for seg in segments {
        let text = normalize_text(&seg.text);
        if text.is_empty() || validate_text(&text).is_err() {
            continue;
        }
        let start = clip.at.saturating_add(srt::ms_to_frame(seg.from_ms, rate));
        if start >= clip_end {
            continue;
        }
        let raw_end = clip
            .at
            .saturating_add(srt::ms_to_frame(seg.to_ms.max(seg.from_ms + 1), rate));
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
    if before < all_cues.len() {
        replacement_ranges.push((clip.at, clip_end));
    }
}

fn keep_unselected_cues(
    all_cues: &mut Vec<Caption>,
    replacement_ranges: &mut [(u32, u32)],
    existing: &[Caption],
) {
    replacement_ranges.sort_unstable();
    for cue in existing {
        let mut start = cue.at;
        let end = cue.end();
        for &(left, right) in replacement_ranges.iter() {
            if left >= end || start >= end {
                break;
            }
            if start < left {
                all_cues.push(Caption {
                    at: start,
                    length: left - start,
                    text: cue.text.clone(),
                });
            }
            start = start.max(right);
        }
        if start < end {
            all_cues.push(Caption {
                at: start,
                length: end - start,
                text: cue.text.clone(),
            });
        }
    }
}
