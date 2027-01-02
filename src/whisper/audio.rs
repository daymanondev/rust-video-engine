use super::check_cancel;
use super::{Project, SILENCE_PEAK_THRESHOLD, Scope, WHISPER_RATE, sample_at};
use crate::audio::input;
use anyhow::{Context, Result, bail, ensure};
use std::sync::atomic::AtomicBool;
use std::{fs::File, io::Write, path::Path};

/// Extract `[start_sample, end_sample)` at 16 kHz mono f32 and compute peak amplitude.
pub(super) fn extract_mono_16k(
    path: &Path,
    start_sample: usize,
    end_sample: usize,
    cancel: &AtomicBool,
) -> Result<(Vec<f32>, f32)> {
    if end_sample <= start_sample {
        return Ok((Vec::new(), 0.0));
    }
    let cap = end_sample - start_sample;
    let mut mono = Vec::with_capacity(cap.min(WHISPER_RATE as usize * 300));
    let mut peak = 0.0_f32;
    let mut cursor = 0usize;
    input::decode(path, WHISPER_RATE, end_sample, |chunk| {
        check_cancel(cancel)?;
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

pub(super) fn write_mono_wav_16k(path: &Path, samples: &[f32], peak: f32) -> Result<()> {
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

/// Identify which `(lane, clip_index)` entries should supply dialogue audio.
pub fn select_dialogue_clips(project: &Project, scope: &Scope) -> Result<Vec<(usize, usize)>> {
    select_sources(project, scope, &AtomicBool::new(false))
}

fn has_signal(path: &Path, start: usize, end: usize, cancel: &AtomicBool) -> Result<bool> {
    // Stop the FFmpeg sink at the first audible chunk without allocating a second full slice.
    let mut cursor = 0;
    let mut found = false;
    let decoded = input::decode(path, WHISPER_RATE, end, |chunk| {
        check_cancel(cancel)?;
        let from = start.saturating_sub(cursor).min(chunk.len());
        cursor += chunk.len();
        found = chunk[from..]
            .iter()
            .any(|[l, r]| ((l + r) * 0.5).abs() >= SILENCE_PEAK_THRESHOLD);
        ensure!(!found, "Signal detected");
        Ok(())
    });
    check_cancel(cancel)?;
    if !found {
        decoded?;
    }
    Ok(found)
}

pub(super) fn select_sources(
    project: &Project,
    scope: &Scope,
    cancel: &AtomicBool,
) -> Result<Vec<(usize, usize)>> {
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
            // Detach Audio shares a source interval with the silenced video.
            // Compare source frames so moving either clip retains the association.
            let mut detached_sources = std::collections::HashMap::<_, Vec<_>>::new();
            for video in project
                .tracks
                .iter()
                .flatten()
                .filter(|c| !c.audio_only && c.gain == 0.0)
            {
                detached_sources
                    .entry(&video.path)
                    .or_default()
                    .push(video.source..video.source.saturating_add(video.length));
            }
            let mut dialogue_candidates = Vec::new();
            let mut has_explicit_dialogue = false;
            let mut non_ducked_audio = Vec::new();
            let mut all_audio = Vec::new();
            for (lane, track) in project.tracks.iter().enumerate() {
                for (idx, c) in track.iter().enumerate() {
                    if c.muted || c.gain <= 0.0 || !c.path.is_file() {
                        continue;
                    }
                    if c.dialogue {
                        has_explicit_dialogue = true;
                    }
                    let detached = c.audio_only
                        && (c.dialogue
                            || detached_sources.get(&c.path).is_some_and(|ranges| {
                                ranges.iter().any(|r| {
                                    c.source < r.end && r.start < c.source.saturating_add(c.length)
                                })
                            }));
                    if c.audio_only && !detached {
                        if !c.is_ducked() {
                            non_ducked_audio.push((lane, idx));
                        }
                        all_audio.push((lane, idx));
                    } else {
                        dialogue_candidates.push((lane, idx));
                    }
                }
            }
            let mut silent = false;
            let mut decode_error = None;
            if !dialogue_candidates.is_empty() {
                let mut audible_dialogue = Vec::new();
                let info = project.info();
                for (lane, idx) in dialogue_candidates {
                    let c = &project.tracks[lane][idx];
                    let s0 = sample_at(c.source, info, WHISPER_RATE);
                    let s1 = sample_at(c.source.saturating_add(c.length), info, WHISPER_RATE);
                    check_cancel(cancel)?;
                    let signal = has_signal(&c.path, s0, s1, cancel);
                    check_cancel(cancel)?;
                    match signal {
                        Ok(true) => audible_dialogue.push((lane, idx)),
                        Ok(false) => silent = true,
                        Err(error) => decode_error = Some(error),
                    }
                }
                if !audible_dialogue.is_empty() {
                    return Ok(audible_dialogue);
                }
                if has_explicit_dialogue && silent && decode_error.is_none() {
                    return Ok(Vec::new());
                }
            }
            if !non_ducked_audio.is_empty() {
                return Ok(non_ducked_audio);
            }
            if !all_audio.is_empty() {
                return Ok(all_audio);
            }
            if let Some(error) = decode_error {
                return Err(error);
            }
            if silent {
                return Ok(Vec::new());
            }
            bail!("No active audio clips to transcribe (unmute dialogue or add audio)")
        }
    }
}
