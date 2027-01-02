use super::{
    CachedTranscript, ProgressStage, RawSegment, TranscribeOptions, WHISPER_RATE,
    audio::write_mono_wav_16k, check_cancel, join_overlapping_chunks,
    process::run_whisper_cli_once,
};
use anyhow::Result;
use std::{path::Path, sync::atomic::AtomicBool};

const SINGLE_PASS_MAX_SECS: usize = 180;
const CHUNK_SECS: usize = 120;
const CHUNK_OVERLAP_SECS: usize = 2;
const LOW_SIGNAL_VAD_FALLBACK_PEAK: f32 = 1e-3;

pub(super) struct Inference<'a> {
    pub binary: &'a Path,
    pub model: &'a Path,
    pub vad: Option<&'a Path>,
    pub options: &'a TranscribeOptions,
    pub scratch: &'a Path,
    pub cancel: &'a AtomicBool,
}
impl Inference<'_> {
    pub fn transcribe(
        &self,
        mono: &[f32],
        pos: usize,
        total_clips: usize,
        on_progress: &mut impl FnMut(ProgressStage, u32),
    ) -> Result<CachedTranscript> {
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
            check_cancel(self.cancel)?;
            let slice = &mono[r0..r1];
            let slice_peak = slice.iter().fold(0.0_f32, |acc, &v| acc.max(v.abs()));
            let wav_path = self.scratch.join(format!("clip-{pos}-{ci}.wav"));
            let out_prefix = self.scratch.join(format!("clip-{pos}-{ci}-out"));
            write_mono_wav_16k(&wav_path, slice, slice_peak)?;

            let map_pct = |inner: u32| -> u32 {
                let base = pos as f64 / total_clips as f64;
                let part =
                    ((ci as f64 + f64::from(inner) / 100.0) / n_ranges as f64) / total_clips as f64;
                ((base + part) * 100.0).round().clamp(0.0, 100.0) as u32
            };

            let mut run = |vad, prefix: &Path| {
                run_whisper_cli_once(
                    self.binary,
                    self.model,
                    vad,
                    &wav_path,
                    prefix,
                    self.options,
                    self.cancel,
                    &mut |p| on_progress(ProgressStage::Transcribing, map_pct(p)),
                )
            };
            let (mut lang, mut segs) = run(self.vad, &out_prefix)?;

            // If VAD stripped all speech on a music-heavy mix, retry once without VAD.
            if segs.is_empty() && self.vad.is_some() && slice_peak >= LOW_SIGNAL_VAD_FALLBACK_PEAK {
                let retry_prefix = self.scratch.join(format!("clip-{pos}-{ci}-novad"));
                let (lang2, segs2) = run(None, &retry_prefix)?;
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
        Ok(CachedTranscript {
            detected_language: clip_lang,
            segments: merged,
        })
    }
}
