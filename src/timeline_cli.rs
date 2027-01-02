use crate::gpu;
use anyhow::{Context, Result, bail, ensure};
use rust_video_engine::{
    audio::{EXPORT_RATE, sample_at, timeline::TimelineMix},
    timeline::{Clip, Edit, Project, ProjectFile, video::Compositor},
};
use std::{path::Path, time::Instant};

fn lane(text: &str) -> Result<usize> {
    text.parse::<usize>()?
        .checked_sub(1)
        .context("Lanes start at 1")
}

pub fn run(args: &[String]) -> Result<()> {
    if let [cmd] = args {
        if cmd == "clear-proxies" {
            let removed = rust_video_engine::proxy::clear_cache()?;
            println!("Removed {removed} cached proxy file(s)");
            return Ok(());
        }
        if cmd == "clear-whisper-cache" {
            let removed = rust_video_engine::whisper::clear_cache()?;
            println!("Removed {removed} cached transcript file(s)");
            return Ok(());
        }
        if cmd == "clear-dialogue-cache" {
            let removed = rust_video_engine::dialogue::clear_cache()?;
            println!("Removed {removed} cached dialogue file(s)");
            return Ok(());
        }
        if cmd == "dialogue-models" {
            let payload = serde_json::json!({
                "ortLibrary": rust_video_engine::dialogue::ort_library_path().ok(),
                "modelDir": rust_video_engine::dialogue::model_dir(),
                "cacheDir": rust_video_engine::dialogue::cache_dir(),
                "models": rust_video_engine::dialogue::model_statuses(),
            });
            println!("{}", serde_json::to_string_pretty(&payload)?);
            return Ok(());
        }
        if cmd == "whisper-models" {
            let payload = serde_json::json!({
                "whisperCli": rust_video_engine::whisper::find_binary().ok(),
                "modelDir": rust_video_engine::whisper::model_dir(),
                "cacheDir": rust_video_engine::whisper::cache_dir(),
                "models": rust_video_engine::whisper::model_statuses(),
            });
            println!("{}", serde_json::to_string_pretty(&payload)?);
            return Ok(());
        }
        if cmd == "mcp" {
            return rust_video_engine::mcp::serve_stdio();
        }
    }
    let [cmd, file, rest @ ..] = args else {
        bail!("Expected timeline COMMAND PROJECT.rvt [arguments]")
    };
    let path = Path::new(file);
    match (cmd.as_str(), rest) {
        ("inspect", []) => {
            let p = Project::open_allowing_missing(path)?;
            println!("{}", serde_json::to_string_pretty(&p.inspect())?);
            return Ok(());
        }
        ("propose", [patch_file]) => {
            let patch =
                rust_video_engine::timeline::agent::Patch::load_file(Path::new(patch_file))?;
            let summary = rust_video_engine::timeline::agent::propose_edits(
                path,
                &patch,
                None,
                None,
                &[],
                None,
            )?;
            println!("{}", serde_json::to_string_pretty(&summary)?);
            return Ok(());
        }
        ("propose", [patch_file, preview_rvt]) => {
            let patch =
                rust_video_engine::timeline::agent::Patch::load_file(Path::new(patch_file))?;
            let summary = rust_video_engine::timeline::agent::propose_edits(
                path,
                &patch,
                Some(Path::new(preview_rvt)),
                None,
                &[],
                None,
            )?;
            println!("{}", serde_json::to_string_pretty(&summary)?);
            return Ok(());
        }
        ("patch", [patch_file]) => {
            let patch =
                rust_video_engine::timeline::agent::Patch::load_file(Path::new(patch_file))?;
            let summary =
                rust_video_engine::timeline::agent::apply_edits_to_disk(path, &patch, None, false)?;
            println!("{}", serde_json::to_string_pretty(&summary)?);
            return Ok(());
        }
        ("patch", [patch_file, out]) => {
            let patch =
                rust_video_engine::timeline::agent::Patch::load_file(Path::new(patch_file))?;
            let (output_path, in_place) = if out == "--in-place" {
                (None, true)
            } else {
                (Some(Path::new(out)), false)
            };
            let summary = rust_video_engine::timeline::agent::apply_edits_to_disk(
                path,
                &patch,
                output_path,
                in_place,
            )?;
            println!("{}", serde_json::to_string_pretty(&summary)?);
            return Ok(());
        }
        ("recover", []) => return Project::recover(path),
        ("relink", [target, replacement]) => {
            let mut p = Project::open_allowing_missing(path)?;
            let mut file = ProjectFile::new(path, &p)?;
            let count = p.relink(target, Path::new(replacement))?;
            file.save(&p)?;
            println!("Relinked {count} clip(s)");
            return Ok(());
        }
        ("new", [input]) => return Project::from_video(Path::new(input))?.save(path, false),
        ("demo", [input, count, layout]) => {
            ensure!(
                layout == "grid" || layout == "stack",
                "Choose grid or stack"
            );
            return Project::demo(Path::new(input), count.parse()?, 300, layout == "grid")?
                .save(path, false);
        }
        ("preview" | "smoke", []) => return crate::editor::run(path, cmd == "smoke"),
        ("trace", [panel, end]) => {
            ensure!(
                matches!(panel.as_str(), "ui" | "video"),
                "Expected ui or video"
            );
            return crate::editor::trace(path, panel == "ui", end.parse()?);
        }
        ("stages", []) => return crate::editor::stages(path),
        ("resume", [delay, trials]) => {
            return crate::editor::resume(path, delay.parse()?, trials.parse()?);
        }
        ("soak", [cycles]) => return crate::editor::soak(path, cycles.parse()?),
        ("bench", []) => return benchmark(path),
        _ => {}
    }
    let mut p = Project::open(path)?;
    let mut file = ProjectFile::new(path, &p)?;
    match (cmd.as_str(), rest) {
        ("proxy", []) => {
            let cache_dir = rust_video_engine::proxy::cache_dir();
            let cancel = std::sync::atomic::AtomicBool::new(false);
            let mut seen = std::collections::HashSet::new();
            let mut protected = std::collections::HashSet::new();
            let mut ready = 0usize;
            for clip in p.tracks.iter().flatten().filter(|c| !c.audio_only) {
                if !seen.insert(clip.path.clone()) {
                    continue;
                }
                let info = rust_video_engine::decode::Decoder::open(&clip.path)?.info();
                if let Some(proxy_path) =
                    rust_video_engine::proxy::ensure_cached(&clip.path, info, &cache_dir, &cancel)?
                {
                    println!("Proxy ready: {}", proxy_path.display());
                    protected.insert(proxy_path);
                    ready += 1;
                }
            }
            let _ = rust_video_engine::proxy::prune_cache_in(
                &cache_dir,
                rust_video_engine::proxy::MAX_CACHE_BYTES,
                &protected,
            );
            println!("Prepared {ready} proxy file(s)");
            return Ok(());
        }
        ("scrub", []) => return crate::editor::scrub::measure(&p),
        ("show", []) => {
            println!("{}", std::fs::read_to_string(path)?);
            return Ok(());
        }
        ("mp4", [out]) => {
            let report =
                rust_video_engine::timeline::mp4::export_with_report(&p, Path::new(out), |_| {
                    Ok(())
                })?;
            println!(
                "Exported {} frames ({})",
                report.frames,
                report.mode.as_str()
            );
            return Ok(());
        }
        ("srt-export", [out]) => {
            let count = p.export_srt(Path::new(out), false)?;
            println!("Exported {count} caption(s) to {out}");
            return Ok(());
        }
        ("srt-import", [input]) => {
            let count = p.import_srt(Path::new(input))?;
            println!("Imported {count} caption(s) from {input}");
        }
        ("caption-add", [at, length, text]) => {
            p.add_caption(at.parse()?, length.parse()?, text)?;
        }
        ("caption-edit", [frame, text]) => {
            p.edit_caption_at(frame.parse()?, text)?;
        }
        ("caption-retime", [frame, new_at, new_length]) => {
            p.retime_caption_at(frame.parse()?, new_at.parse()?, new_length.parse()?)?;
        }
        ("caption-remove", [target]) => {
            if target == "--all" {
                p.clear_captions();
            } else {
                p.remove_caption_at(target.parse()?)?;
            }
        }
        ("caption-cut", rest_args) => {
            let (dry_run, args) = match rest_args {
                [head @ .., flag] if flag == "--dry-run" => (true, head),
                _ => (false, rest_args),
            };
            let mut draft = p.clone();
            let report = match args {
                [flag, idx_str] if flag == "--index" => {
                    let idx = idx_str
                        .parse::<usize>()?
                        .checked_sub(1)
                        .context("Caption indices start at 1")?;
                    draft.cut_caption_index(idx, false)?
                }
                [frame_str] => draft.cut_caption_at(frame_str.parse()?, false)?,
                _ => {
                    bail!("Usage: timeline caption-cut PROJECT.rvt (FRAME | --index N) [--dry-run]")
                }
            };
            if dry_run {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "ranges": report.ranges,
                        "framesBefore": report.frames_before,
                        "framesAfter": report.frames_after,
                        "framesRemoved": report.frames_removed,
                        "durationRemovedSec": report.duration_removed_sec,
                        "captionsRemoved": report.captions_removed,
                    }))?
                );
                return Ok(());
            }
            p = draft;
            println!(
                "Cut {} frame(s) ({:.3}s), removed {} caption(s): {} -> {} frames",
                report.frames_removed,
                report.duration_removed_sec,
                report.captions_removed,
                report.frames_before,
                report.frames_after
            );
        }
        ("cut-range", rest_args) => {
            let (dry_run, args) = match rest_args {
                [head @ .., flag] if flag == "--dry-run" => (true, head),
                _ => (false, rest_args),
            };
            let [start_s, end_s] = args else {
                bail!("Usage: timeline cut-range PROJECT.rvt START_FRAME END_FRAME [--dry-run]")
            };
            let mut draft = p.clone();
            let report = draft.cut_ranges(&[(start_s.parse()?, end_s.parse()?)], false)?;
            if dry_run {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "ranges": report.ranges,
                        "framesBefore": report.frames_before,
                        "framesAfter": report.frames_after,
                        "framesRemoved": report.frames_removed,
                        "durationRemovedSec": report.duration_removed_sec,
                        "captionsRemoved": report.captions_removed,
                    }))?
                );
                return Ok(());
            }
            p = draft;
            println!(
                "Cut {} frame(s) ({:.3}s), removed {} caption(s): {} -> {} frames",
                report.frames_removed,
                report.duration_removed_sec,
                report.captions_removed,
                report.frames_before,
                report.frames_after
            );
        }
        ("strip-silence", rest_args) => {
            let (dry_run, args) = match rest_args {
                [head @ .., flag] if flag == "--dry-run" => (true, head),
                _ => (false, rest_args),
            };
            ensure!(
                args.len() <= 3,
                "Usage: timeline strip-silence PROJECT.rvt [MIN_SILENCE_SEC] [PADDING_SEC] [THRESHOLD_DB|auto] [--dry-run]"
            );
            let mut opts = rust_video_engine::timeline::cuts::SilenceOptions::default();
            if let Some(min_s) = args.first() {
                opts.min_silence_sec = min_s.parse()?;
            }
            if let Some(pad_s) = args.get(1) {
                opts.padding_sec = pad_s.parse()?;
            }
            if let Some(thresh_s) = args.get(2)
                && !thresh_s.eq_ignore_ascii_case("auto")
            {
                opts.threshold_db = Some(thresh_s.parse()?);
            }
            let mut draft = p.clone();
            let report = draft.strip_silence(&opts)?;
            if dry_run {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "ranges": report.ranges,
                        "framesBefore": report.frames_before,
                        "framesAfter": report.frames_after,
                        "framesRemoved": report.frames_removed,
                        "durationRemovedSec": report.duration_removed_sec,
                        "captionsRemoved": report.captions_removed,
                    }))?
                );
                return Ok(());
            }
            if report.ranges.is_empty() {
                println!("No silent pauses detected. Project unchanged.");
                return Ok(());
            }
            p = draft;
            println!(
                "Stripped {} silent pause(s), {} frame(s) ({:.3}s): {} -> {} frames",
                report.ranges.len(),
                report.frames_removed,
                report.duration_removed_sec,
                report.frames_before,
                report.frames_after
            );
        }
        ("captions", [state]) => match state.as_str() {
            "on" => p.hide_captions = false,
            "off" => p.hide_captions = true,
            _ => bail!("Expected on or off"),
        },
        ("transcribe", params @ ([] | [_] | [_, _] | [_, _, _])) => {
            let language = match params.first() {
                Some(l) => l.as_str(),
                None => "auto",
            };
            let model = match params.get(1) {
                Some(m) => rust_video_engine::whisper::ModelSpec::parse(m)?,
                None => rust_video_engine::whisper::ModelSpec::from_env_or_default()?,
            };
            let scope = match params.get(2) {
                Some(t) => rust_video_engine::whisper::Scope::Track(lane(t)?),
                None => rust_video_engine::whisper::Scope::Auto,
            };
            let opts = rust_video_engine::whisper::TranscribeOptions {
                language: language.into(),
                model,
                scope,
                ..Default::default()
            };
            let cancel = std::sync::atomic::AtomicBool::new(false);
            let mut last = (255u8, u32::MAX);
            let report = rust_video_engine::whisper::transcribe_project(
                &p,
                &opts,
                &cancel,
                |stage, pct| {
                    let key = (stage as u8, pct / 5);
                    if key != last {
                        last = key;
                        let label = match stage {
                            rust_video_engine::whisper::ProgressStage::PreparingAudio => {
                                "Preparing audio"
                            }
                            rust_video_engine::whisper::ProgressStage::DownloadingModel => {
                                "Downloading model"
                            }
                            rust_video_engine::whisper::ProgressStage::Transcribing => {
                                "Transcribing"
                            }
                        };
                        eprintln!("{label}: {pct}%");
                    }
                },
            )?;
            let count = p.apply_transcribed_captions(report.captions)?;
            if count == 0 {
                println!("No speech detected. Project unchanged.");
                return Ok(());
            }
            println!(
                "Transcribed {count} caption(s) (language={}, model={}, cached={}/{}, elapsed={}ms)",
                if report.detected_language.is_empty() {
                    "none"
                } else {
                    report.detected_language.as_str()
                },
                report.model,
                report.cache_hits,
                report.clips_processed,
                report.elapsed_ms
            );
        }
        ("wav", [out]) => return TimelineMix::open(&p, EXPORT_RATE)?.export(Path::new(out)),
        ("sample-wav", [start, end, out]) => {
            let artifact = rust_video_engine::timeline::agent::render_audio_sample_wav(
                &p,
                start.parse()?,
                end.parse()?,
                Path::new(out),
            )?;
            println!("{}", serde_json::to_string_pretty(&artifact)?);
            return Ok(());
        }
        ("frame" | "poster", [frame, out]) => {
            return snapshot(&p, frame.parse()?, Path::new(out), cmd == "poster");
        }
        ("add" | "audio", [input, dest, at, source, length]) => {
            let audio_only = cmd == "audio";
            let lane = lane(dest)?;
            let at = if at == "end" {
                p.tracks
                    .get(lane)
                    .and_then(|t| t.last())
                    .map_or(0, Clip::end)
            } else {
                at.parse()?
            };
            p.add(
                lane,
                Clip {
                    path: Path::new(input).canonicalize()?,
                    at,
                    source: source.parse()?,
                    length: length.parse()?,
                    rect: [0., 0., 1., 1.],
                    turn: 0,
                    opacity: if audio_only { 0. } else { 1. },
                    gain: 1.,
                    muted: false,
                    audio_only,
                    dialogue: false,
                    envelope: Vec::new(),
                },
            )?;
            if audio_only {
                TimelineMix::open(&p, EXPORT_RATE)?;
            }
        }
        ("isolate-preview", [track, frame, out, rest_opts @ ..]) if rest_opts.len() <= 2 => {
            let l = lane(track)?;
            let f: u32 = frame.parse()?;
            let seconds: f64 = match rest_opts.first() {
                Some(s) => s.parse()?,
                None => rust_video_engine::dialogue::DEFAULT_PREVIEW_SECONDS,
            };
            let model = match rest_opts.get(1) {
                Some(m) => rust_video_engine::dialogue::ModelSpec::parse(m)?,
                None => rust_video_engine::dialogue::ModelSpec::from_env_or_default()?,
            };
            let clip_index = p.validate_isolate_target(l, f, false)?;
            rust_video_engine::dialogue::PublishedWavs::validate_new_wav_target(Path::new(out))?;
            let (start, end) = rust_video_engine::dialogue::preview_window(
                &p.tracks[l][clip_index],
                f,
                seconds,
                p.info().fps(),
            );
            let cancel = std::sync::atomic::AtomicBool::new(false);
            let report = rust_video_engine::dialogue::isolate_clip_range(
                &p,
                l,
                clip_index,
                Some((start, end)),
                &model,
                &cancel,
                |stage, pct| {
                    if pct == 0 || pct == 100 || pct % 25 == 0 {
                        let label = match stage {
                            rust_video_engine::dialogue::ProgressStage::PreparingAudio => {
                                "Preparing audio"
                            }
                            rust_video_engine::dialogue::ProgressStage::DownloadingModel => {
                                "Downloading model"
                            }
                            rust_video_engine::dialogue::ProgressStage::Isolating => {
                                "Isolating dialogue"
                            }
                        };
                        eprintln!("{label}: {pct}%");
                    }
                },
            )?;
            let published = rust_video_engine::dialogue::publish_wav_noclobber(
                &report.wav_path,
                Path::new(out),
            )?;
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "wavPath": published,
                    "model": report.model,
                    "license": report.license,
                    "startFrame": report.start_frame,
                    "endFrame": report.end_frame,
                    "durationSec": report.duration_sec,
                    "stereoFrames": report.stereo_frames,
                    "cacheHit": report.cache_hit,
                    "inputRmsDbfs": report.input_rms_dbfs,
                    "outputRmsDbfs": report.output_rms_dbfs,
                    "elapsedMs": report.elapsed_ms,
                }))?
            );
            return Ok(());
        }
        ("isolate", params) if params.len() <= 4 => {
            let is_wav = |s: &str| {
                Path::new(s)
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("wav"))
            };
            let auto_clip = || -> Result<(usize, u32)> {
                p.first_isolatable_clip()
                    .map(|(l, idx)| (l, p.tracks[l][idx].at))
                    .context("No eligible clip with audio to isolate")
            };
            let ((l, f), model_arg, wav_out) = match params {
                [] => (auto_clip()?, None, None),
                [a] if is_wav(a) => (auto_clip()?, None, Some(Path::new(a.as_str()))),
                [m] => (auto_clip()?, Some(m.as_str()), None),
                [a, b] if !is_wav(a) && is_wav(b) && a.parse::<usize>().is_err() => {
                    (auto_clip()?, Some(a.as_str()), Some(Path::new(b.as_str())))
                }
                [tr, fr] => ((lane(tr)?, fr.parse()?), None, None),
                [tr, fr, c] if is_wav(c) => {
                    ((lane(tr)?, fr.parse()?), None, Some(Path::new(c.as_str())))
                }
                [tr, fr, m] => ((lane(tr)?, fr.parse()?), Some(m.as_str()), None),
                [tr, fr, m, out] => (
                    (lane(tr)?, fr.parse()?),
                    Some(m.as_str()),
                    Some(Path::new(out.as_str())),
                ),
                _ => bail!("Usage: timeline isolate PROJECT.rvt [TRACK FRAME] [MODEL] [OUT.wav]"),
            };
            let model = match model_arg {
                Some(m) => rust_video_engine::dialogue::ModelSpec::parse(m)?,
                None => rust_video_engine::dialogue::ModelSpec::from_env_or_default()?,
            };
            let clip_index = p.validate_isolate_target(l, f, true)?;
            if let Some(out) = wav_out {
                rust_video_engine::dialogue::PublishedWavs::validate_new_wav_target(out)?;
            }
            let cancel = std::sync::atomic::AtomicBool::new(false);
            let mut last = (255u8, u32::MAX);
            let report = rust_video_engine::dialogue::isolate_clip_range(
                &p,
                l,
                clip_index,
                None,
                &model,
                &cancel,
                |stage, pct| {
                    let key = (stage as u8, pct / 20);
                    if key != last {
                        last = key;
                        let label = match stage {
                            rust_video_engine::dialogue::ProgressStage::PreparingAudio => {
                                "Preparing audio"
                            }
                            rust_video_engine::dialogue::ProgressStage::DownloadingModel => {
                                "Downloading model"
                            }
                            rust_video_engine::dialogue::ProgressStage::Isolating => {
                                "Isolating dialogue"
                            }
                        };
                        eprintln!("{label}: {pct}%");
                    }
                },
            )?;
            let mut wavs = rust_video_engine::dialogue::PublishedWavs::default();
            let chosen_wav = match wav_out {
                Some(out) => wavs.publish_noclobber(&report.wav_path, out)?,
                None => report.wav_path.clone(),
            };
            let dest_lane = p.apply_isolated_dialogue(l, f, chosen_wav, None)?;
            wavs.materialize_project_dialogue(&mut p, path)?;
            let final_wav = p
                .active(dest_lane, f)
                .map(|c| c.path.clone())
                .unwrap_or_else(|| report.wav_path.clone());
            file.save(&p)?;
            wavs.commit();
            println!(
                "Isolated dialogue onto track {} (model={}, cached={}, elapsed={}ms, wav={})",
                dest_lane + 1,
                report.model,
                report.cache_hit,
                report.elapsed_ms,
                final_wav.display()
            );
            return Ok(());
        }
        ("detach", [track, frame]) => {
            p.detach_audio_checked(lane(track)?, frame.parse()?)?;
        }
        ("duck", [track, frame]) => {
            let count = p.duck_clip(
                lane(track)?,
                frame.parse()?,
                rust_video_engine::audio::duck::DEFAULT_REDUCTION_DB,
            )?;
            println!("Ducked clip with {count} envelope point(s)");
        }
        ("duck", [track, frame, db]) => {
            let count = p.duck_clip(lane(track)?, frame.parse()?, db.parse()?)?;
            println!("Ducked clip with {count} envelope point(s)");
        }
        ("unduck", [track, frame]) => {
            p.edit(lane(track)?, frame.parse()?, Edit::ClearEnvelope)?;
        }
        ("envelope", [track, frame, at, gain]) => {
            p.edit(
                lane(track)?,
                frame.parse()?,
                Edit::SetEnvelopePoint {
                    at: at.parse()?,
                    gain: gain.parse()?,
                },
            )?;
        }
        (action, [track, frame, params @ ..]) => {
            let edit = match (action, params) {
                ("mute", []) => Edit::ToggleMute,
                ("rotate", []) => Edit::Rotate,
                ("split", []) => Edit::Split,
                ("join", []) => Edit::Join,
                ("remove", []) => Edit::Remove,
                ("ripple-delete", []) => Edit::RippleDelete,
                ("move", [dest, at]) => Edit::Move {
                    lane: lane(dest)?,
                    at: at.parse()?,
                },
                ("trim", [skip, len]) => Edit::Trim {
                    skip: skip.parse()?,
                    length: len.parse()?,
                },
                ("levels", [opacity, gain]) => Edit::Levels {
                    opacity: opacity.parse()?,
                    gain: gain.parse()?,
                },
                _ => bail!("Invalid timeline edit or arguments"),
            };
            p.edit(lane(track)?, frame.parse()?, edit)?;
        }
        _ => bail!(
            "Expected new, demo, inspect, propose, patch, mcp, add, audio, split, join, remove, ripple-delete, trim, move, rotate, detach, isolate, isolate-preview, dialogue-models, clear-dialogue-cache, duck, unduck, envelope, srt-import, srt-export, transcribe, whisper-models, clear-whisper-cache, caption-add, caption-edit, caption-retime, caption-remove, caption-cut, cut-range, strip-silence, captions, recover, relink, proxy, clear-proxies, levels, frame, poster, wav, sample-wav, mp4, show, scrub or bench"
        ),
    }
    file.save(&p)
}

fn snapshot(p: &Project, frame: u32, path: &Path, poster: bool) -> Result<()> {
    ensure!(
        path.extension().is_some_and(|s| s == "png"),
        "Expected a .png file"
    );
    let gpu = gpu::Gpu::new(&gpu::instance(), p.info(), None)?;
    let size = if poster { [1000, 820] } else { p.size };
    let target = gpu.target_size(size);
    let mut renderer = Compositor::new(gpu);
    renderer.prepare(p, frame)?;
    let view = target.create_view(&Default::default());
    if poster {
        crate::editor::poster(&renderer, &view, size, p, frame)?;
    } else {
        renderer.draw(&view, p.size, true)?;
    }
    let bytes = renderer.gpu.readback(&target)?;
    let mut encoder = png::Encoder::new(std::fs::File::create_new(path)?, size[0], size[1]);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&bytes)?;
    writer.finish()?;
    Ok(())
}

fn benchmark(path: &Path) -> Result<()> {
    let launch = Instant::now();
    let p = Project::open(path)?;
    let info = p.info();
    ensure!(info.frames >= 300, "Benchmark needs 300 frames");
    let (mix, (mut renderer, target, first_layers, first_start, first_ready)) =
        TimelineMix::alongside(&p, EXPORT_RATE, || {
            let gpu = gpu::Gpu::new(&gpu::instance(), info, None)?;
            let target = gpu.target(0);
            let mut renderer = Compositor::new(gpu);
            let start = Instant::now();
            let layers = renderer.prepare(&p, 0)?;
            Ok((renderer, target, layers, start, Instant::now()))
        })?;
    let view = target.create_view(&Default::default());
    let mut pcm = vec![0.; 2 * (sample_at(1, info, EXPORT_RATE) + 1)];
    let mut rows = Vec::with_capacity(210);
    let targets = [233, 41, 260, 10, 183, 63];
    let ms = |a: Instant, b: Instant| b.duration_since(a).as_secs_f64() * 1000.;
    for (step, frame) in (0..195).chain(targets).chain(targets).enumerate() {
        let phase = match step {
            0 => "first",
            1..=14 => "warmup",
            15..=194 => "play",
            195..=200 => "seek",
            _ => "repeat",
        };
        let (start, layers, ready) = if step == 0 {
            (first_start, first_layers, first_ready)
        } else {
            (Instant::now(), renderer.prepare(&p, frame)?, Instant::now())
        };
        let from = sample_at(frame, info, EXPORT_RATE);
        let n = sample_at(frame + 1, info, EXPORT_RATE) - from;
        let voices = mix.render(from, &mut pcm[..n * 2]);
        std::hint::black_box(&pcm[..n * 2]);
        let mixed = Instant::now();
        renderer.draw(&view, p.size, true)?;
        let done = Instant::now();
        ensure!(
            layers == p.tracks.len() && voices == layers,
            "Benchmark requires active video and audio on every lane"
        );
        rows.push((
            phase,
            frame,
            layers,
            voices,
            ms(start, ready),
            ms(ready, mixed),
            ms(mixed, done),
            ms(start, done),
        ));
        if step == 0 {
            eprintln!("First composite ms={:.6}", ms(launch, done));
        }
    }
    let stats = renderer.stats;
    eprintln!(
        "Seek cache hits={} resident_bytes={} scratch_bytes={}",
        stats.hits, stats.resident, stats.scratch
    );
    println!("phase,frame,layers,voices,decode_upload_ms,mix_ms,submit_wait_ms,total_ms");
    for (phase, frame, layers, voices, decode, mix, draw, total) in rows {
        println!("{phase},{frame},{layers},{voices},{decode:.6},{mix:.6},{draw:.6},{total:.6}");
    }
    Ok(())
}
