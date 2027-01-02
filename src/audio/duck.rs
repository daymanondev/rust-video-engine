//! Automatic speech activity detection and smooth gain envelope generation
//! for background music ducking.
use super::{sample_at, timeline::TimelineMix};
use crate::timeline::{Clip, GainPoint, Project};
use anyhow::{Context, Result, ensure};

pub const DEFAULT_REDUCTION_DB: f32 = 10.0;
pub const MIN_REDUCTION_DB: f32 = 1.0;
pub const MAX_REDUCTION_DB: f32 = 36.0;

const ANALYSIS_RATE: u32 = 16_000;
const ATTACK_MS: f64 = 180.0;
const HOLD_MS: f64 = 120.0;
const RELEASE_MS: f64 = 450.0;
const MIN_SPEECH_MS: f64 = 60.0;
const MICRO_GAP_MS: f64 = 80.0;
const ABS_FLOOR_DB: f32 = -42.0;
const GATE_OPEN_MIN_DB: f32 = -38.0;
const RELATIVE_OPEN_BELOW_P90_DB: f32 = 15.0;
const HYSTERESIS_DB: f32 = 3.5;

fn round4(x: f32) -> f32 {
    (x.clamp(0.0, 1.0) * 10_000.0).round() / 10_000.0
}

fn eval_curve(pts: &[(i64, f64)], t: i64) -> f64 {
    if pts.is_empty() {
        return 1.0;
    }
    if t <= pts[0].0 {
        return pts[0].1;
    }
    let last = *pts.last().unwrap();
    if t >= last.0 {
        return last.1;
    }
    let hi = pts.partition_point(|&(x, _)| x <= t);
    let (t0, g0) = pts[hi - 1];
    let (t1, g1) = pts[hi];
    let frac = (t - t0) as f64 / (t1 - t0) as f64;
    g0 + (g1 - g0) * frac
}

/// Detect active speech intervals `[start, end)` in timeline frames from
/// per-frame stereo RMS values using an explicit open threshold in dBFS.
pub fn detect_speech_with_threshold(frame_rms: &[f32], fps: f64, open_db: f32) -> Vec<(u32, u32)> {
    let close_db = (open_db - HYSTERESIS_DB).max(-80.0);
    detect_speech_hysteresis(frame_rms, fps, open_db, close_db)
}

fn detect_speech_hysteresis(
    frame_rms: &[f32],
    fps: f64,
    open_db: f32,
    close_db: f32,
) -> Vec<(u32, u32)> {
    if frame_rms.is_empty() || !fps.is_finite() || fps <= 0.0 || !open_db.is_finite() {
        return Vec::new();
    }
    let db: Vec<f32> = frame_rms
        .iter()
        .map(|&r| 20.0 * r.max(1e-6).log10())
        .collect();
    let mut raw: Vec<(u32, u32)> = Vec::new();
    let mut in_speech: Option<u32> = None;
    for (i, &level) in db.iter().enumerate() {
        let frame = i as u32;
        match in_speech {
            None if level >= open_db => in_speech = Some(frame),
            Some(start) if level < close_db => {
                raw.push((start, frame));
                in_speech = None;
            }
            _ => {}
        }
    }
    if let Some(start) = in_speech {
        raw.push((start, db.len() as u32));
    }
    if raw.is_empty() {
        return Vec::new();
    }

    let micro_gap = ((MICRO_GAP_MS / 1000.0) * fps).ceil().max(1.0) as u32;
    let mut bridged: Vec<(u32, u32)> = Vec::with_capacity(raw.len());
    for (start, end) in raw {
        if let Some(prev) = bridged.last_mut()
            && start <= prev.1.saturating_add(micro_gap)
        {
            prev.1 = prev.1.max(end);
        } else {
            bridged.push((start, end));
        }
    }

    let min_speech = ((MIN_SPEECH_MS / 1000.0) * fps).round().max(1.0) as u32;
    bridged
        .into_iter()
        .filter(|&(start, end)| end.saturating_sub(start) >= min_speech)
        .collect()
}

/// Detect active speech intervals `[start, end)` in timeline frames from
/// per-frame stereo RMS values using adaptive dBFS hysteresis.
pub fn detect_speech_from_rms(frame_rms: &[f32], fps: f64) -> Vec<(u32, u32)> {
    if frame_rms.is_empty() || !fps.is_finite() || fps <= 0.0 {
        return Vec::new();
    }
    let mut active: Vec<f32> = frame_rms
        .iter()
        .map(|&r| 20.0 * r.max(1e-6).log10())
        .filter(|&v| v > ABS_FLOOR_DB)
        .collect();
    if active.is_empty() {
        return Vec::new();
    }
    active.sort_by(f32::total_cmp);
    let p90 = active[((active.len() - 1) * 9) / 10];
    if p90 < GATE_OPEN_MIN_DB {
        return Vec::new();
    }
    let open_db = (p90 - RELATIVE_OPEN_BELOW_P90_DB).max(GATE_OPEN_MIN_DB);
    let close_db = (open_db - HYSTERESIS_DB).max(ABS_FLOOR_DB);
    detect_speech_hysteresis(frame_rms, fps, open_db, close_db)
}

/// Convert speech intervals `[start, end)` in timeline frames into a smooth,
/// strictly monotonic source-anchored gain envelope clipped to `clip`.
pub fn envelope_from_speech(
    speech: &[(u32, u32)],
    clip: &Clip,
    fps: f64,
    reduction_db: f32,
) -> Result<Vec<GainPoint>> {
    ensure!(
        reduction_db.is_finite() && (MIN_REDUCTION_DB..=MAX_REDUCTION_DB).contains(&reduction_db),
        "Ducking reduction must be between {MIN_REDUCTION_DB:.0} and {MAX_REDUCTION_DB:.0} dB"
    );
    ensure!(fps.is_finite() && fps > 0.0, "Invalid frame rate");

    let mut intervals: Vec<(u32, u32)> = speech.iter().copied().filter(|&(a, b)| a < b).collect();
    ensure!(!intervals.is_empty(), "No speech overlaps this clip");
    intervals.sort_unstable();

    let duck_gain = round4(10.0_f32.powf(-reduction_db / 20.0));
    let attack = ((ATTACK_MS / 1000.0) * fps).round().max(1.0) as i64;
    let hold = ((HOLD_MS / 1000.0) * fps).round().max(1.0) as i64;
    let release = ((RELEASE_MS / 1000.0) * fps).round().max(1.0) as i64;

    // Merge close phrases so music does not pump between short breaths, and so
    // consecutive trapezoids always leave strictly increasing timestamps.
    let mut merged: Vec<(i64, i64)> = Vec::with_capacity(intervals.len());
    for (a, b) in intervals {
        let (a, b) = (i64::from(a), i64::from(b));
        if let Some(prev) = merged.last_mut()
            && a - prev.1 <= attack + hold + release
        {
            prev.1 = prev.1.max(b);
        } else {
            merged.push((a, b));
        }
    }

    let clip_at = i64::from(clip.at);
    let clip_end = i64::from(clip.end());
    merged.retain(|&(a, b)| a - attack < clip_end && b + hold + release > clip_at);
    ensure!(!merged.is_empty(), "No speech overlaps this clip");

    let mut pts: Vec<(i64, f64)> = Vec::with_capacity(merged.len() * 4);
    for (a, b) in merged {
        pts.push((a - attack, 1.0));
        pts.push((a, f64::from(duck_gain)));
        pts.push((b + hold, f64::from(duck_gain)));
        pts.push((b + hold + release, 1.0));
    }

    let g_start = eval_curve(&pts, clip_at);
    let g_end = eval_curve(&pts, clip_end);
    let mut clipped: Vec<(i64, f64)> = Vec::with_capacity(pts.len() + 2);
    clipped.push((clip_at, g_start));
    for &(t, g) in &pts {
        if clip_at < t && t < clip_end {
            clipped.push((t, g));
        }
    }
    clipped.push((clip_end, g_end));

    let mut out: Vec<GainPoint> = Vec::with_capacity(clipped.len());
    for (t, g) in clipped {
        let offset = (t - clip_at) as u32;
        let source = clip
            .source
            .checked_add(offset)
            .context("Envelope source frame overflow")?;
        let gain = round4(g as f32);
        if out.len() >= 2 {
            let n = out.len();
            if out[n - 2].gain == out[n - 1].gain && out[n - 1].gain == gain {
                out[n - 1] = GainPoint { source, gain };
                continue;
            }
        }
        out.push(GainPoint { source, gain });
    }
    while out.len() >= 2 && out[0].gain == 1.0 && out[1].gain == 1.0 {
        out.remove(0);
    }
    while out.len() >= 2 && out[out.len() - 1].gain == 1.0 && out[out.len() - 2].gain == 1.0 {
        out.pop();
    }
    Ok(out)
}

/// Analyze overlapping audio on other tracks (falling back to captions when no
/// other audio tracks overlap) and store a smooth ducking envelope on the
/// selected clip.
pub fn duck_project_clip(
    project: &mut Project,
    lane: usize,
    frame: u32,
    reduction_db: f32,
) -> Result<usize> {
    let mut draft = project.clone();
    let info = draft.info();
    ensure!(
        info.rate.iter().all(|&r| r > 0) && info.frames > 0,
        "Invalid project timeline"
    );
    let clip_idx = draft
        .tracks
        .get(lane)
        .context("Missing lane")?
        .iter()
        .position(|c| c.contains(frame))
        .context("No clip at playhead")?;
    let target = draft.tracks[lane][clip_idx].clone();
    ensure!(
        target.gain > 0.0,
        "Increase clip volume above 0% before ducking"
    );

    let fps = info.fps();
    let margin = (((ATTACK_MS.max(HOLD_MS + RELEASE_MS)) / 1000.0) * fps).ceil() as u32 + 2;
    let win_start = target.at.saturating_sub(margin);
    let win_end = target.end().saturating_add(margin).min(info.frames);
    ensure!(win_end > win_start, "Invalid ducking window");

    let mut trigger_tracks: Vec<Vec<Clip>> = Vec::new();
    for (l, track) in draft.tracks.iter().enumerate() {
        if l == lane {
            continue;
        }
        let mut trimmed = Vec::new();
        for c in track {
            if c.muted || c.gain <= 0.0 || c.end() <= win_start || c.at >= win_end {
                continue;
            }
            if !c.path.is_file() {
                continue;
            }
            let start = c.at.max(win_start);
            let end = c.end().min(win_end);
            let skip = start - c.at;
            let mut copy = c.clone();
            copy.at = start - win_start;
            copy.source = c.source.saturating_add(skip);
            copy.length = end - start;
            copy.envelope.clear();
            trimmed.push(copy);
        }
        if !trimmed.is_empty() {
            trigger_tracks.push(trimmed);
        }
    }

    let mut has_trigger_audio = false;
    let mut speech: Vec<(u32, u32)> = Vec::new();
    if !trigger_tracks.is_empty() {
        let mut trigger_project = draft.clone();
        trigger_project.tracks = trigger_tracks;
        trigger_project.captions.clear();
        let mix = TimelineMix::open(&trigger_project, ANALYSIS_RATE)?;
        // A video with no audio stream contributes no voice. A recorded
        // silent stream does, and should not trigger the caption fallback.
        has_trigger_audio = !mix.is_silent();
        if has_trigger_audio {
            let win_len = win_end - win_start;
            let mut frame_rms = Vec::with_capacity(win_len as usize);
            let mut block = Vec::new();
            for rel in 0..win_len {
                let s0 = sample_at(rel, info, ANALYSIS_RATE);
                let s1 = sample_at(rel + 1, info, ANALYSIS_RATE).max(s0.saturating_add(1));
                let frames = s1 - s0;
                block.resize(frames * 2, 0.0);
                mix.render(s0, &mut block);
                let mut sum_sq = 0.0f64;
                for pair in block.chunks_exact(2) {
                    let l = f64::from(pair[0]);
                    let r = f64::from(pair[1]);
                    sum_sq += 0.5 * (l * l + r * r);
                }
                frame_rms.push((sum_sq / frames as f64).sqrt() as f32);
            }
            speech = detect_speech_from_rms(&frame_rms, fps)
                .into_iter()
                .map(|(a, b)| (a.saturating_add(win_start), b.saturating_add(win_start)))
                .collect();
        }
    }

    if speech.is_empty() && !has_trigger_audio && !draft.captions.is_empty() {
        speech = draft.captions.iter().map(|c| (c.at, c.end())).collect();
    }

    if speech.is_empty() {
        if has_trigger_audio {
            anyhow::bail!("No speech detected on other tracks during this clip");
        }
        anyhow::bail!("Add dialogue audio or captions on another track before ducking");
    }

    let points = envelope_from_speech(&speech, &target, fps, reduction_db)?;
    let count = points.len();
    draft.tracks[lane][clip_idx].envelope = points;
    *project = draft;
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn music_clip(at: u32, source: u32, length: u32) -> Clip {
        Clip {
            path: "music.wav".into(),
            at,
            source,
            length,
            gain: 0.5,
            muted: false,
            opacity: 0.0,
            rect: [0.0, 0.0, 1.0, 1.0],
            turn: 0,
            audio_only: true,
            dialogue: false,
            envelope: Vec::new(),
        }
    }

    #[test]
    fn detect_speech_bridges_short_pauses_and_ignores_clicks_and_noise_floor() {
        let fps = 30.0;
        // Ambient floor below -42 dBFS (~0.002).
        let mut rms = vec![0.002f32; 180];
        // One-frame click (33 ms < 60 ms) should be ignored.
        rms[10] = 0.5;
        // Two speech bursts separated by a 2-frame (~66 ms <= 80 ms) micro-gap -> bridged.
        rms[30..45].fill(0.35);
        rms[47..65].fill(0.32);
        // Quiet noise well below open threshold.
        rms[90..110].fill(0.015);
        // Second distinct phrase.
        rms[120..150].fill(0.4);

        let regions = detect_speech_from_rms(&rms, fps);
        assert_eq!(regions, vec![(30, 65), (120, 150)]);

        // Pure noise floor returns empty.
        assert!(detect_speech_from_rms(&[0.001; 90], fps).is_empty());
    }

    #[test]
    fn envelope_from_speech_builds_smooth_attack_hold_release_and_clips_to_bounds() -> Result<()> {
        let clip = music_clip(0, 10, 180);
        let env = envelope_from_speech(&[(30, 60)], &clip, 30.0, 10.0)?;
        // attack=5 (180ms), hold=4 (120ms), release=14 (450ms) at 30fps.
        // Expected source anchors (clip.source = 10):
        //   25 -> 35 (1.0), 30 -> 40 (0.3162), 64 -> 74 (0.3162), 78 -> 88 (1.0)
        assert_eq!(
            env,
            vec![
                GainPoint {
                    source: 35,
                    gain: 1.0
                },
                GainPoint {
                    source: 40,
                    gain: 0.3162
                },
                GainPoint {
                    source: 74,
                    gain: 0.3162
                },
                GainPoint {
                    source: 88,
                    gain: 1.0
                },
            ]
        );
        // Verify smooth ramp clipping when speech starts before clip.at.
        let late = music_clip(28, 0, 60);
        let clipped = envelope_from_speech(&[(30, 60)], &late, 30.0, 10.0)?;
        assert_eq!(clipped[0].source, 0);
        assert!(
            clipped[0].gain < 1.0 && clipped[0].gain > 0.3162,
            "expected mid-attack start gain, got {:?}",
            clipped[0]
        );
        assert_eq!(clipped.last().unwrap().source, 50);
        assert_eq!(clipped.last().unwrap().gain, 1.0);
        Ok(())
    }

    #[test]
    fn envelope_merges_close_phrases_to_prevent_pumping_and_recovers_in_long_gaps() -> Result<()> {
        let clip = music_clip(0, 0, 240);
        // Gap of 15 frames (500 ms <= 750 ms) between (30, 50) and (65, 85) merges.
        // Gap of 60 frames (2000 ms > 750 ms) before (145, 175) recovers to 1.0.
        let env = envelope_from_speech(&[(30, 50), (65, 85), (145, 175)], &clip, 30.0, 12.0)?;
        let mut c = clip;
        c.envelope = env;
        let expected_duck = round4(10.0_f32.powf(-12.0 / 20.0));
        assert!((c.envelope_at_frame(40) - expected_duck).abs() < 1e-4);
        assert!((c.envelope_at_frame(58) - expected_duck).abs() < 1e-4);
        assert!((c.envelope_at_frame(75) - expected_duck).abs() < 1e-4);
        assert!((c.envelope_at_frame(115) - 1.0).abs() < 1e-4);
        assert!((c.envelope_at_frame(160) - expected_duck).abs() < 1e-4);
        assert!((c.envelope_at_frame(210) - 1.0).abs() < 1e-4);
        // Strict monotonicity.
        assert!(c.envelope.windows(2).all(|w| w[0].source < w[1].source));
        Ok(())
    }
}
