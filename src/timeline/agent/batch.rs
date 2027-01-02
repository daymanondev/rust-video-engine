//! A failed operation drops the draft and its temporary ID assignments together.
use super::*;

struct Batch {
    draft: Project,
    clip_ids: Vec<Vec<String>>,
    caption_ids: Vec<String>,
    assets: HashMap<String, PathBuf>,
    used_clip_ids: HashSet<String>,
    used_caption_ids: HashSet<String>,
    clip_counter: usize,
    caption_counter: usize,
    focus: Option<(usize, u32)>,
    touched_audio: bool,
    pending_dialogue_wavs: Vec<PendingDialogueWav>,
}

struct Media<'a> {
    id: Option<&'a str>,
    asset_id: Option<&'a str>,
    path: Option<&'a Path>,
    track: Option<usize>,
    source: u32,
    length: Option<u32>,
    gain: Option<f32>,
}

pub(super) fn apply(base: &Project, patch: &Patch, base_revision: String) -> Result<PatchOutcome> {
    let mut batch = Batch::new(base, patch)?;
    for (step, op) in patch.operations.iter().enumerate() {
        batch
            .apply(op)
            .with_context(|| format!("Operation {} ({}) failed", step + 1, operation_label(op)))?;
    }
    batch.finish(base_revision, patch.operations.len())
}

impl Batch {
    fn new(base: &Project, patch: &Patch) -> Result<Self> {
        let initial_snap = base.inspect();
        let draft = base.clone();
        let clip_ids: Vec<Vec<String>> = initial_snap
            .tracks
            .iter()
            .map(|t| t.clips.iter().map(|c| c.id.clone()).collect())
            .collect();
        let caption_ids: Vec<String> = initial_snap.captions.iter().map(|c| c.id.clone()).collect();
        let mut assets: HashMap<String, PathBuf> = initial_snap
            .assets
            .iter()
            .map(|a| (a.id.clone(), a.path.clone()))
            .collect();

        let used_clip_ids: HashSet<String> = clip_ids.iter().flatten().cloned().collect();
        let used_caption_ids: HashSet<String> = caption_ids.iter().cloned().collect();
        let clip_counter = used_clip_ids.len();
        let caption_counter = used_caption_ids.len();

        for (id, raw_path) in &patch.assets {
            validate_custom_id(id)?;
            ensure!(
                !assets.contains_key(id),
                "Duplicate asset ID in patch: {id}"
            );
            assets.insert(id.clone(), raw_path.clone());
        }

        Ok(Self {
            draft,
            clip_ids,
            caption_ids,
            assets,
            used_clip_ids,
            used_caption_ids,
            clip_counter,
            caption_counter,
            focus: None,
            touched_audio: false,
            pending_dialogue_wavs: Vec::new(),
        })
    }

    fn apply(&mut self, op: &Operation) -> Result<()> {
        match op {
            Operation::Split {
                clip_id,
                at,
                right_id,
            } => self.split(clip_id, *at, right_id.as_deref()),
            Operation::Join { clip_id } => self.join(clip_id),
            Operation::Trim {
                clip_id,
                skip,
                length,
            } => self.trim(clip_id, *skip, *length),
            Operation::SetClipRange {
                clip_id,
                at,
                source,
                length,
            } => self.set_clip_range(clip_id, *at, *source, *length),
            Operation::Remove { clip_id } => self.remove(clip_id, Edit::Remove),
            Operation::RippleDelete { clip_id } => self.remove(clip_id, Edit::RippleDelete),
            Operation::MoveClip { clip_id, track, at } => self.move_clip(clip_id, *track, *at),
            Operation::Rotate {
                clip_id,
                quarter_turns,
            } => self.rotate(clip_id, *quarter_turns),
            Operation::SetLevels {
                clip_id,
                gain,
                opacity,
            } => self.set_levels(clip_id, *gain, *opacity),
            Operation::SetMute { clip_id, muted } => self.set_mute(clip_id, *muted),
            Operation::SetRect { clip_id, rect } => self.set_rect(clip_id, *rect),
            Operation::ArrangeGrid => self.arrange_grid(),
            Operation::AddClip {
                id,
                asset_id,
                path,
                track,
                at,
                source,
                length,
                audio_only,
                gain,
                opacity,
                rect,
                turn,
            } => self.add_clip(
                Media {
                    id: id.as_deref(),
                    asset_id: asset_id.as_deref(),
                    path: path.as_deref(),
                    track: *track,
                    source: source.unwrap_or(0),
                    length: *length,
                    gain: *gain,
                },
                at.as_ref(),
                *audio_only,
                *opacity,
                *rect,
                *turn,
            ),
            Operation::AddMusic {
                id,
                asset_id,
                path,
                track,
                at,
                source,
                length,
                fit,
                gain,
            } => self.add_music(
                Media {
                    id: id.as_deref(),
                    asset_id: asset_id.as_deref(),
                    path: path.as_deref(),
                    track: *track,
                    source: source.unwrap_or(0),
                    length: *length,
                    gain: *gain,
                },
                *at,
                *fit,
            ),
            Operation::ReplaceAudio {
                clip_id,
                id,
                asset_id,
                path,
                source,
                gain,
            } => self.replace_audio(
                clip_id,
                id.as_deref(),
                asset_id.as_deref(),
                path.as_deref(),
                *source,
                *gain,
            ),
            Operation::DetachAudio { clip_id, audio_id } => {
                self.detach_audio(clip_id, audio_id.as_deref())
            }
            Operation::IsolateDialogue {
                clip_id,
                audio_id,
                model,
                output_path,
                gain,
            } => self.isolate_dialogue(
                clip_id,
                audio_id.as_deref(),
                model.as_deref(),
                output_path.as_deref(),
                *gain,
            ),
            Operation::DuckMusic {
                clip_id,
                reduction_db,
            } => self.duck_music(clip_id, *reduction_db),
            Operation::UnduckMusic { clip_id } => self.unduck_music(clip_id),
            Operation::SetEnvelopePoint { clip_id, at, gain } => {
                self.set_envelope_point(clip_id, *at, *gain)
            }
            Operation::AddCaption {
                id,
                at,
                length,
                text,
            } => self.add_caption(id.as_deref(), *at, *length, text),
            Operation::EditCaption { caption_id, text } => self.edit_caption(caption_id, text),
            Operation::RetimeCaption {
                caption_id,
                at,
                length,
            } => self.retime_caption(caption_id, *at, *length),
            Operation::RemoveCaption { caption_id } => self.remove_caption(caption_id),
            Operation::CutCaption {
                caption_id,
                caption_ids,
                ripple_music,
            } => self.cut_caption(caption_id.as_deref(), caption_ids, *ripple_music),
            Operation::CutRanges {
                ranges,
                ripple_music,
            } => self.cut_ranges(ranges, *ripple_music),
            Operation::StripSilence {
                min_silence_sec,
                padding_sec,
                threshold_db,
                track,
                ripple_music,
            } => self.strip_silence(
                *min_silence_sec,
                *padding_sec,
                *threshold_db,
                *track,
                *ripple_music,
            ),
            Operation::ClearCaptions => self.clear_captions(),
            Operation::ImportSrt { asset_id, path } => {
                self.import_srt(asset_id.as_deref(), path.as_deref())
            }
            Operation::TranscribeCaptions {
                clip_id,
                track,
                language,
                model,
                translate,
                max_chars,
                vad,
                replace,
            } => self.transcribe_captions(crate::whisper::Request {
                clip_id: clip_id.as_deref(),
                track: *track,
                language: language.as_deref(),
                model: model.as_deref(),
                translate: *translate,
                max_chars: *max_chars,
                vad: *vad,
                replace: *replace,
            }),
            Operation::SetCaptionsVisible { visible } => self.set_captions_visible(*visible),
            Operation::RelinkMedia {
                target,
                replacement_path,
            } => self.relink_media(target, replacement_path),
        }
    }

    fn insert(&mut self, lane: usize, clip: Clip, id: String) -> Result<usize> {
        let at = clip.at;
        self.draft.insert(lane, clip)?;
        let index = self.draft.tracks[lane].partition_point(|other| other.at < at);
        sync_id_insert(&mut self.clip_ids, lane, index, id);
        Ok(index)
    }

    fn split(&mut self, clip_id: &str, at: u32, right_id: Option<&str>) -> Result<()> {
        let (lane, index) = find_clip_by_id(&self.clip_ids, clip_id)?;
        let clip = &self.draft.tracks[lane][index];
        ensure!(
            at > clip.at && at < clip.end(),
            "Split frame {at} must lie strictly inside clip {clip_id} ({}..{})",
            clip.at,
            clip.end()
        );
        let new_right_id = register_custom_or_auto_id(
            right_id,
            "c",
            &mut self.clip_counter,
            &mut self.used_clip_ids,
        )?;
        self.draft.edit(lane, at, Edit::Split)?;
        self.clip_ids[lane].insert(index + 1, new_right_id);
        self.focus = Some((lane, at));
        Ok(())
    }

    fn join(&mut self, clip_id: &str) -> Result<()> {
        let (lane, index) = find_clip_by_id(&self.clip_ids, clip_id)?;
        let at = self.draft.tracks[lane][index].at;
        ensure!(
            index + 1 < self.draft.tracks[lane].len(),
            "Clip {clip_id} has no following clip to join"
        );
        self.draft.edit(lane, at, Edit::Join)?;
        let removed_id = self.clip_ids[lane].remove(index + 1);
        self.used_clip_ids.remove(&removed_id);
        self.focus = Some((lane, at));
        Ok(())
    }

    fn trim(&mut self, clip_id: &str, skip: u32, length: u32) -> Result<()> {
        let (lane, index) = find_clip_by_id(&self.clip_ids, clip_id)?;
        let at = self.draft.tracks[lane][index].at;
        self.draft.edit(lane, at, Edit::Trim { skip, length })?;
        let new_at = self.draft.tracks[lane][index].at;
        self.focus = Some((lane, new_at));
        Ok(())
    }

    fn set_clip_range(&mut self, clip_id: &str, at: u32, source: u32, length: u32) -> Result<()> {
        let (lane, index) = find_clip_by_id(&self.clip_ids, clip_id)?;
        ensure!(
            length > 0 && at.checked_add(length).is_some() && source.checked_add(length).is_some(),
            "Invalid frame range"
        );
        let mut clip = self.draft.tracks[lane].remove(index);
        let id = self.clip_ids[lane].remove(index);
        clip.at = at;
        clip.source = source;
        clip.length = length;
        let dest_idx = self.insert(lane, clip, id)?;
        self.draft
            .verify_clip_media(&self.draft.tracks[lane][dest_idx])?;
        self.draft.validate()?;
        self.focus = Some((lane, at));
        Ok(())
    }

    fn remove(&mut self, clip_id: &str, edit: Edit) -> Result<()> {
        let (lane, index) = find_clip_by_id(&self.clip_ids, clip_id)?;
        let at = self.draft.tracks[lane][index].at;
        self.draft.edit(lane, at, edit)?;
        let removed_id = self.clip_ids[lane].remove(index);
        self.used_clip_ids.remove(&removed_id);
        self.focus = Some((lane, at));
        Ok(())
    }

    fn move_clip(&mut self, clip_id: &str, track: usize, at: u32) -> Result<()> {
        let dest_lane = track.checked_sub(1).context("Tracks start at 1")?;
        ensure!(dest_lane < MAX_TRACKS, "Track outside project limit");
        let (lane, index) = find_clip_by_id(&self.clip_ids, clip_id)?;
        let orig_at = self.draft.tracks[lane][index].at;
        let id = self.clip_ids[lane].remove(index);
        self.draft.edit(
            lane,
            orig_at,
            Edit::Move {
                lane: dest_lane,
                at,
            },
        )?;
        let dest_idx = self.draft.tracks[dest_lane]
            .iter()
            .position(|c| c.at == at)
            .context("Moved clip missing")?;
        sync_id_insert(&mut self.clip_ids, dest_lane, dest_idx, id);
        self.focus = Some((dest_lane, at));
        Ok(())
    }

    fn rotate(&mut self, clip_id: &str, quarter_turns: Option<u8>) -> Result<()> {
        let (lane, index) = find_clip_by_id(&self.clip_ids, clip_id)?;
        let clip = &mut self.draft.tracks[lane][index];
        ensure!(!clip.audio_only, "Cannot rotate an audio-only clip");
        let at = clip.at;
        if let Some(turns) = quarter_turns {
            ensure!(turns < 4, "quarterTurns must be 0..=3");
            clip.turn = turns;
            self.draft.validate()?;
        } else {
            self.draft.edit(lane, at, Edit::Rotate)?;
        }
        self.focus = Some((lane, at));
        Ok(())
    }

    fn set_levels(&mut self, clip_id: &str, gain: Option<f32>, opacity: Option<f32>) -> Result<()> {
        let (lane, index) = find_clip_by_id(&self.clip_ids, clip_id)?;
        let clip = &self.draft.tracks[lane][index];
        let at = clip.at;
        let next_gain = gain.unwrap_or(clip.gain);
        let next_opacity = opacity.unwrap_or(clip.opacity);
        self.draft.edit(
            lane,
            at,
            Edit::Levels {
                gain: next_gain,
                opacity: next_opacity,
            },
        )?;
        self.focus = Some((lane, at));
        Ok(())
    }

    fn set_mute(&mut self, clip_id: &str, muted: Option<bool>) -> Result<()> {
        let (lane, index) = find_clip_by_id(&self.clip_ids, clip_id)?;
        let clip = &mut self.draft.tracks[lane][index];
        let at = clip.at;
        match muted {
            Some(m) => clip.muted = m,
            None => self.draft.edit(lane, at, Edit::ToggleMute)?,
        }
        self.focus = Some((lane, at));
        Ok(())
    }

    fn set_rect(&mut self, clip_id: &str, rect: [f32; 4]) -> Result<()> {
        let (lane, index) = find_clip_by_id(&self.clip_ids, clip_id)?;
        let at = self.draft.tracks[lane][index].at;
        self.draft.tracks[lane][index].rect = rect;
        self.draft.validate()?;
        self.focus = Some((lane, at));
        Ok(())
    }

    fn arrange_grid(&mut self) -> Result<()> {
        let n = self.draft.tracks.len();
        for (i, track) in self.draft.tracks.iter_mut().enumerate() {
            for c in track.iter_mut().filter(|c| !c.audio_only) {
                c.rect = Project::grid_rect(n, i);
                c.opacity = 1.0;
            }
        }
        self.draft.validate()?;
        Ok(())
    }

    fn add_clip(
        &mut self,
        media: Media<'_>,
        at: Option<&ClipPlacement>,
        audio_only: Option<bool>,
        opacity: Option<f32>,
        rect: Option<[f32; 4]>,
        turn: Option<u8>,
    ) -> Result<()> {
        let Media {
            id,
            asset_id,
            path,
            track,
            source: source_frame,
            length,
            gain,
        } = media;

        let resolved = resolve_asset_path(&self.assets, asset_id, path)?;
        ensure!(resolved.is_file(), "Missing media: {}", resolved.display());
        let is_audio = audio_only.unwrap_or(false);
        let lane = match track {
            Some(t) => t.checked_sub(1).context("Tracks start at 1")?,
            None => self.draft.tracks.len(),
        };
        ensure!(lane < MAX_TRACKS, "Track outside project limit");
        let at_frame = match at {
            None => 0,
            Some(ClipPlacement::Frame(f)) => *f,
            Some(ClipPlacement::Keyword(kw)) if kw == "end" => self
                .draft
                .tracks
                .get(lane)
                .and_then(|t| t.last())
                .map_or(0, Clip::end),
            Some(ClipPlacement::Keyword(other)) => {
                bail!("Invalid clip placement '{other}', expected frame or 'end'")
            }
        };

        let clip_length = match length {
            Some(l) => l,
            None if !is_audio => {
                let info = Decoder::open(&resolved)?.info();
                crate::timeline::media_frames_at_rate(info, self.draft.rate)
                    .checked_sub(source_frame)
                    .filter(|&l| l > 0)
                    .context("Source offset exceeds video length")?
            }
            None => self
                .draft
                .info()
                .frames
                .checked_sub(at_frame)
                .filter(|&l| l > 0)
                .context("Audio clip starts past end of project")?,
        };
        let new_id =
            register_custom_or_auto_id(id, "c", &mut self.clip_counter, &mut self.used_clip_ids)?;
        let clip = Clip {
            path: resolved,
            at: at_frame,
            source: source_frame,
            length: clip_length,
            gain: gain.unwrap_or(1.0),
            muted: false,
            opacity: opacity.unwrap_or(if is_audio { 0.0 } else { 1.0 }),
            rect: rect.unwrap_or([0.0, 0.0, 1.0, 1.0]),
            turn: turn.unwrap_or(0),
            audio_only: is_audio,
            dialogue: false,
            envelope: Vec::new(),
        };
        let idx = self.insert(lane, clip, new_id)?;
        self.draft.validate()?;
        self.draft
            .verify_clip_media(&self.draft.tracks[lane][idx])?;
        if is_audio {
            self.touched_audio = true;
        }
        self.focus = Some((lane, at_frame));
        Ok(())
    }

    fn add_music(
        &mut self,
        media: Media<'_>,
        at: Option<u32>,
        fit: Option<MusicFit>,
    ) -> Result<()> {
        let Media {
            id,
            asset_id,
            path,
            track,
            source: source_frame,
            length,
            gain,
        } = media;

        let resolved = resolve_asset_path(&self.assets, asset_id, path)?;
        ensure!(resolved.is_file(), "Missing media: {}", resolved.display());
        let at_frame = at.unwrap_or(0);

        let clip_length = match (fit.unwrap_or_default(), length) {
            (MusicFit::TrimToProject, limit) => {
                let remaining = self
                    .draft
                    .info()
                    .frames
                    .checked_sub(at_frame)
                    .filter(|&frames| frames > 0)
                    .context("Music starts past end of project")?;
                remaining.min(limit.unwrap_or(remaining))
            }
            (_, Some(len)) => len,
            (MusicFit::Explicit, None) => bail!("fit='explicit' requires length"),
            (MusicFit::Source, None) => source_length(&resolved, self.draft.rate, source_frame)?,
        };
        let lane = match track {
            Some(t) => t.checked_sub(1).context("Tracks start at 1")?,
            None => {
                find_empty_audio_lane(&self.draft, at_frame, at_frame.saturating_add(clip_length))
                    .context("Maximum of 16 tracks reached")?
            }
        };
        let new_id =
            register_custom_or_auto_id(id, "c", &mut self.clip_counter, &mut self.used_clip_ids)?;
        let clip = Clip {
            path: resolved,
            at: at_frame,
            source: source_frame,
            length: clip_length,
            gain: gain.unwrap_or(0.2),
            muted: false,
            opacity: 0.0,
            rect: [0.0, 0.0, 1.0, 1.0],
            turn: 0,
            audio_only: true,
            dialogue: false,
            envelope: Vec::new(),
        };
        let idx = self.insert(lane, clip, new_id)?;
        self.draft.validate()?;
        self.draft
            .verify_clip_media(&self.draft.tracks[lane][idx])?;
        self.touched_audio = true;
        self.focus = Some((lane, at_frame));
        Ok(())
    }

    fn replace_audio(
        &mut self,
        clip_id: &str,
        id: Option<&str>,
        asset_id: Option<&str>,
        path: Option<&Path>,
        source: Option<u32>,
        gain: Option<f32>,
    ) -> Result<()> {
        let (lane, index) = find_clip_by_id(&self.clip_ids, clip_id)?;
        let resolved = resolve_asset_path(&self.assets, asset_id, path)?;
        ensure!(resolved.is_file(), "Missing media: {}", resolved.display());
        let is_audio_only = self.draft.tracks[lane][index].audio_only;
        if is_audio_only {
            let clip = &mut self.draft.tracks[lane][index];
            let at = clip.at;
            clip.path = resolved;
            if let Some(s) = source {
                clip.source = s;
            }
            if let Some(g) = gain {
                clip.gain = g;
            }
            clip.envelope.clear();
            clip.dialogue = false;
            self.draft.validate()?;
            self.draft
                .verify_clip_media(&self.draft.tracks[lane][index])?;
            self.touched_audio = true;
            self.focus = Some((lane, at));
        } else {
            let target_at = self.draft.tracks[lane][index].at;
            let target_len = self.draft.tracks[lane][index].length;
            let target_end = self.draft.tracks[lane][index].end();
            let prev_gain = self.draft.tracks[lane][index].gain;
            let dest_lane = self
                .draft
                .find_detach_lane(lane, target_at, target_end)
                .context("Maximum of 16 tracks reached")?;
            let new_id = register_custom_or_auto_id(
                id,
                "c",
                &mut self.clip_counter,
                &mut self.used_clip_ids,
            )?;
            // Silence source mix by default to prevent audio doubling.
            let video = &mut self.draft.tracks[lane][index];
            video.gain = 0.0;
            video.muted = false;
            video.envelope.clear();
            let audio_clip = Clip {
                path: resolved,
                at: target_at,
                source: source.unwrap_or(0),
                length: target_len,
                gain: gain.unwrap_or(if prev_gain > 0.0 { prev_gain } else { 1.0 }),
                muted: false,
                opacity: 0.0,
                rect: [0.0, 0.0, 1.0, 1.0],
                turn: 0,
                audio_only: true,
                dialogue: false,
                envelope: Vec::new(),
            };
            let idx = self.insert(dest_lane, audio_clip, new_id)?;
            self.draft.validate()?;
            self.draft
                .verify_clip_media(&self.draft.tracks[dest_lane][idx])?;
            self.touched_audio = true;
            self.focus = Some((dest_lane, target_at));
        }
        Ok(())
    }

    fn detach_audio(&mut self, clip_id: &str, audio_id: Option<&str>) -> Result<()> {
        let (lane, index) = find_clip_by_id(&self.clip_ids, clip_id)?;
        let at = self.draft.tracks[lane][index].at;
        let new_id = register_custom_or_auto_id(
            audio_id,
            "c",
            &mut self.clip_counter,
            &mut self.used_clip_ids,
        )?;
        let dest_lane = self.draft.detach_audio_checked(lane, at)?;
        let dest_idx = self.draft.tracks[dest_lane]
            .iter()
            .position(|c| c.at == at)
            .context("Detached audio clip missing")?;
        sync_id_insert(&mut self.clip_ids, dest_lane, dest_idx, new_id);
        self.touched_audio = true;
        self.focus = Some((dest_lane, at));
        Ok(())
    }

    fn isolate_dialogue(
        &mut self,
        clip_id: &str,
        audio_id: Option<&str>,
        model_arg: Option<&str>,
        output_path: Option<&Path>,
        gain: Option<f32>,
    ) -> Result<()> {
        let (lane, index) = find_clip_by_id(&self.clip_ids, clip_id)?;
        let clip_at = self.draft.tracks[lane][index].at;
        let is_audio_only = self.draft.tracks[lane][index].audio_only;
        self.draft.validate_isolate_target(lane, clip_at, true)?;
        if let Some(g) = gain {
            ensure!(
                g.is_finite() && (0.0..=1.0).contains(&g),
                "Invalid clip gain"
            );
        }
        if let Some(custom) = audio_id {
            validate_custom_id(custom)?;
            ensure!(
                !self.used_clip_ids.contains(custom)
                    || (is_audio_only && self.clip_ids[lane][index] == custom),
                "Duplicate clip ID in patch: {custom}"
            );
        }
        let validated_target = match output_path {
            Some(dest) => {
                let target = crate::dialogue::PublishedWavs::validate_new_wav_target(dest)?;
                ensure!(
                    !self
                        .pending_dialogue_wavs
                        .iter()
                        .any(|p| p.output_path == target),
                    "Duplicate dialogue outputPath in patch: {}",
                    target.display()
                );
                Some(target)
            }
            None => None,
        };
        let model = match model_arg {
            Some(raw) => crate::dialogue::ModelSpec::parse(raw)?,
            None => crate::dialogue::ModelSpec::from_env_or_default()?,
        };
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let report = crate::dialogue::isolate_clip_range(
            &self.draft,
            lane,
            index,
            None,
            &model,
            &cancel,
            |_, _| {},
        )?;
        let cache_wav = report.wav_path.canonicalize().unwrap_or(report.wav_path);
        let new_id = if !is_audio_only {
            Some(register_custom_or_auto_id(
                audio_id,
                "c",
                &mut self.clip_counter,
                &mut self.used_clip_ids,
            )?)
        } else {
            None
        };
        let dest_lane =
            self.draft
                .apply_isolated_dialogue(lane, clip_at, cache_wav.clone(), gain)?;
        if let Some(id) = new_id {
            let dest_idx = self.draft.tracks[dest_lane]
                .iter()
                .position(|c| c.at == clip_at)
                .context("Isolated dialogue clip missing")?;
            sync_id_insert(&mut self.clip_ids, dest_lane, dest_idx, id);
        } else if let Some(custom) = audio_id
            && self.clip_ids[lane][index] != custom
        {
            let assigned = register_custom_or_auto_id(
                Some(custom),
                "c",
                &mut self.clip_counter,
                &mut self.used_clip_ids,
            )?;
            let old = std::mem::replace(&mut self.clip_ids[lane][index], assigned);
            self.used_clip_ids.remove(&old);
        }
        if let Some(target) = validated_target {
            self.pending_dialogue_wavs.push(PendingDialogueWav {
                cache_wav,
                output_path: target,
            });
        }
        self.touched_audio = true;
        self.focus = Some((dest_lane, clip_at));
        Ok(())
    }

    fn duck_music(&mut self, clip_id: &str, reduction_db: Option<f32>) -> Result<()> {
        let (lane, index) = find_clip_by_id(&self.clip_ids, clip_id)?;
        let at = self.draft.tracks[lane][index].at;
        let db = reduction_db.unwrap_or(DEFAULT_REDUCTION_DB);
        self.draft.duck_clip(lane, at, db)?;
        self.focus = Some((lane, at));
        Ok(())
    }

    fn unduck_music(&mut self, clip_id: &str) -> Result<()> {
        let (lane, index) = find_clip_by_id(&self.clip_ids, clip_id)?;
        let at = self.draft.tracks[lane][index].at;
        self.draft.edit(lane, at, Edit::ClearEnvelope)?;
        self.focus = Some((lane, at));
        Ok(())
    }

    fn set_envelope_point(&mut self, clip_id: &str, at: u32, gain: f32) -> Result<()> {
        let (lane, index) = find_clip_by_id(&self.clip_ids, clip_id)?;
        let clip_at = self.draft.tracks[lane][index].at;
        self.draft
            .edit(lane, clip_at, Edit::SetEnvelopePoint { at, gain })?;
        self.focus = Some((lane, at.min(self.draft.tracks[lane][index].end() - 1)));
        Ok(())
    }

    fn add_caption(&mut self, id: Option<&str>, at: u32, length: u32, text: &str) -> Result<()> {
        let new_id = register_custom_or_auto_id(
            id,
            "cap",
            &mut self.caption_counter,
            &mut self.used_caption_ids,
        )?;
        let idx = self.draft.add_caption(at, length, text)?;
        self.caption_ids.insert(idx, new_id);
        self.focus = self.focus.or(Some((0, at)));
        Ok(())
    }

    fn edit_caption(&mut self, caption_id: &str, text: &str) -> Result<()> {
        let idx = find_caption_by_id(&self.caption_ids, caption_id)?;
        self.draft.set_caption_text(idx, text)?;
        Ok(())
    }

    fn retime_caption(&mut self, caption_id: &str, at: u32, length: u32) -> Result<()> {
        let idx = find_caption_by_id(&self.caption_ids, caption_id)?;
        let frame = self.draft.captions[idx].at;
        let dest = self.draft.retime_caption_at(frame, at, length)?;
        let id = self.caption_ids.remove(idx);
        self.caption_ids.insert(dest, id);
        Ok(())
    }

    fn remove_caption(&mut self, caption_id: &str) -> Result<()> {
        let idx = find_caption_by_id(&self.caption_ids, caption_id)?;
        self.draft.remove_caption_index(idx)?;
        let removed_id = self.caption_ids.remove(idx);
        self.used_caption_ids.remove(&removed_id);
        Ok(())
    }

    fn sync_after_cut(&mut self, report: &super::super::cuts::CutReport) {
        let mut next_clip_ids = Vec::with_capacity(report.surviving_clip_origins.len());
        let mut next_used_clips = HashSet::new();
        for (lane, origins) in report.surviving_clip_origins.iter().enumerate() {
            let old_ids = self.clip_ids.get(lane).map(Vec::as_slice).unwrap_or(&[]);
            let mut claimed = HashSet::new();
            let mut lane_ids = Vec::with_capacity(origins.len());
            for &orig_idx in origins {
                if claimed.insert(orig_idx)
                    && let Some(orig_id) = old_ids.get(orig_idx)
                {
                    lane_ids.push(orig_id.clone());
                    next_used_clips.insert(orig_id.clone());
                } else {
                    lane_ids.push(next_free_id(
                        "c",
                        &mut self.clip_counter,
                        &mut next_used_clips,
                    ));
                }
            }
            next_clip_ids.push(lane_ids);
        }
        self.clip_ids = next_clip_ids;
        self.used_clip_ids = next_used_clips;

        let mut next_cap_ids = Vec::with_capacity(report.surviving_caption_origins.len());
        let mut next_used_caps = HashSet::new();
        for &orig_idx in &report.surviving_caption_origins {
            if let Some(orig_id) = self.caption_ids.get(orig_idx) {
                next_cap_ids.push(orig_id.clone());
                next_used_caps.insert(orig_id.clone());
            } else {
                next_cap_ids.push(next_free_id(
                    "cap",
                    &mut self.caption_counter,
                    &mut next_used_caps,
                ));
            }
        }
        self.caption_ids = next_cap_ids;
        self.used_caption_ids = next_used_caps;

        if !report.ranges.is_empty() {
            self.touched_audio = true;
            if let Some(first) = report.ranges.first() {
                self.focus = Some((
                    0,
                    first
                        .mapped_frame
                        .min(report.frames_after.saturating_sub(1)),
                ));
            }
        }
    }

    fn cut_caption(
        &mut self,
        caption_id: Option<&str>,
        caption_ids: &[String],
        ripple_music: Option<bool>,
    ) -> Result<()> {
        let mut indices = Vec::with_capacity(caption_ids.len() + usize::from(caption_id.is_some()));
        if let Some(id) = caption_id {
            indices.push(find_caption_by_id(&self.caption_ids, id)?);
        }
        for id in caption_ids {
            indices.push(find_caption_by_id(&self.caption_ids, id)?);
        }
        ensure!(!indices.is_empty(), "Provide captionId or captionIds");
        let report = self
            .draft
            .cut_caption_indices(&indices, ripple_music.unwrap_or(false))?;
        self.sync_after_cut(&report);
        Ok(())
    }

    fn cut_ranges(&mut self, ranges: &[[u32; 2]], ripple_music: Option<bool>) -> Result<()> {
        let pairs: Vec<(u32, u32)> = ranges.iter().map(|&[s, e]| (s, e)).collect();
        let report = self
            .draft
            .cut_ranges(&pairs, ripple_music.unwrap_or(false))?;
        self.sync_after_cut(&report);
        Ok(())
    }

    fn strip_silence(
        &mut self,
        min_silence_sec: Option<f64>,
        padding_sec: Option<f64>,
        threshold_db: Option<f32>,
        track: Option<usize>,
        ripple_music: Option<bool>,
    ) -> Result<()> {
        let defaults = super::super::cuts::SilenceOptions::default();
        let lane = match track {
            Some(t) => Some(t.checked_sub(1).context("Tracks start at 1")?),
            None => None,
        };
        let opts = super::super::cuts::SilenceOptions {
            min_silence_sec: min_silence_sec.unwrap_or(defaults.min_silence_sec),
            padding_sec: padding_sec.unwrap_or(defaults.padding_sec),
            threshold_db,
            lane,
            ripple_music: ripple_music.unwrap_or(defaults.ripple_music),
        };
        let report = self.draft.strip_silence(&opts)?;
        self.sync_after_cut(&report);
        Ok(())
    }

    fn clear_captions(&mut self) -> Result<()> {
        self.draft.clear_captions();
        self.caption_ids.clear();
        self.used_caption_ids.clear();
        Ok(())
    }

    fn import_srt(&mut self, asset_id: Option<&str>, path: Option<&Path>) -> Result<()> {
        let resolved = resolve_asset_path(&self.assets, asset_id, path)?;
        self.draft.import_srt(&resolved)?;
        self.rebuild_caption_ids();
        Ok(())
    }

    fn transcribe_captions(&mut self, request: crate::whisper::Request<'_>) -> Result<()> {
        let opts = request.resolve(None, |id| find_clip_by_id(&self.clip_ids, id))?;
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let report = crate::whisper::transcribe_project(&self.draft, &opts, &cancel, |_, _| {})?;
        if self.draft.apply_transcribed_captions(report.captions)? > 0 {
            self.rebuild_caption_ids();
        }
        Ok(())
    }

    fn rebuild_caption_ids(&mut self) {
        self.caption_ids.clear();
        self.used_caption_ids.clear();
        self.caption_counter = 0;
        for _ in 0..self.draft.captions.len() {
            self.caption_ids.push(next_free_id(
                "cap",
                &mut self.caption_counter,
                &mut self.used_caption_ids,
            ));
        }
    }

    fn set_captions_visible(&mut self, visible: bool) -> Result<()> {
        self.draft.hide_captions = !visible;
        Ok(())
    }

    fn relink_media(&mut self, target: &str, replacement_path: &Path) -> Result<()> {
        self.draft.relink(target, replacement_path)?;
        Ok(())
    }

    fn finish(self, base_revision: String, applied: usize) -> Result<PatchOutcome> {
        let Self {
            draft,
            touched_audio,
            clip_ids,
            focus,
            pending_dialogue_wavs,
            ..
        } = self;
        draft.check_present_media()?;
        if touched_audio && !draft.has_missing_media() {
            TimelineMix::open(&draft, EXPORT_RATE)?;
        }
        let new_revision = draft.revision();
        let final_snap = draft.inspect();
        let mut clip_aliases = HashMap::new();
        for (lane, track) in final_snap.tracks.iter().enumerate() {
            for (index, clip_snap) in track.clips.iter().enumerate() {
                if let Some(batch_id) = clip_ids.get(lane).and_then(|ids| ids.get(index)) {
                    clip_aliases.insert(batch_id.clone(), clip_snap.id.clone());
                }
            }
        }
        Ok(PatchOutcome {
            project: draft,
            base_revision,
            new_revision,
            applied,
            focus,
            clip_aliases,
            pending_dialogue_wavs,
        })
    }
}

/// Count stereo samples through EOF without keeping the decoded track in memory.
fn source_length(path: &Path, [num, den]: [i32; 2], offset: u32) -> Result<u32> {
    let mut samples = 0usize;
    crate::audio::input::decode(path, EXPORT_RATE, crate::audio::MAX_FRAMES + 1, |chunk| {
        samples += chunk.len();
        Ok(())
    })?;
    ensure!(
        samples <= crate::audio::MAX_FRAMES,
        "Music exceeds the 256 MiB audio limit. Specify an explicit length"
    );
    let frames = u32::try_from(
        (samples as u128 * num as u128).div_ceil(u128::from(EXPORT_RATE) * den as u128),
    )?;
    frames
        .checked_sub(offset)
        .filter(|&len| len > 0)
        .context("Music source has no samples at offset")
}

fn validate_custom_id(id: &str) -> Result<()> {
    ensure!(
        !id.is_empty() && id.len() <= 64,
        "ID must be 1 to 64 characters long"
    );
    ensure!(
        id.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
        "ID '{id}' must contain only ASCII letters, digits, '-' or '_'"
    );
    Ok(())
}

fn next_free_id(prefix: &str, counter: &mut usize, used: &mut HashSet<String>) -> String {
    loop {
        *counter += 1;
        let candidate = format!("{prefix}{counter}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
    }
}

fn find_clip_by_id(clip_ids: &[Vec<String>], target: &str) -> Result<(usize, usize)> {
    for (lane, ids) in clip_ids.iter().enumerate() {
        if let Some(index) = ids.iter().position(|id| id == target) {
            return Ok((lane, index));
        }
    }
    bail!("Unknown clip ID: {target}")
}

fn find_caption_by_id(caption_ids: &[String], target: &str) -> Result<usize> {
    caption_ids
        .iter()
        .position(|id| id == target)
        .with_context(|| format!("Unknown caption ID: {target}"))
}

fn register_custom_or_auto_id(
    custom: Option<&str>,
    prefix: &str,
    counter: &mut usize,
    used: &mut HashSet<String>,
) -> Result<String> {
    if let Some(id) = custom {
        validate_custom_id(id)?;
        ensure!(used.insert(id.to_string()), "Duplicate ID: {id}");
        Ok(id.to_string())
    } else {
        Ok(next_free_id(prefix, counter, used))
    }
}

fn resolve_asset_path(
    assets: &HashMap<String, PathBuf>,
    asset_id: Option<&str>,
    path: Option<&Path>,
) -> Result<PathBuf> {
    match (asset_id, path) {
        (Some(id), None) => assets
            .get(id)
            .cloned()
            .with_context(|| format!("Unknown asset ID: {id}")),
        (None, Some(p)) => {
            ensure!(p.is_file(), "Missing media: {}", p.display());
            Ok(p.canonicalize()?)
        }
        (Some(_), Some(_)) => bail!("Provide either assetId or path, not both"),
        (None, None) => bail!("Provide either assetId or path"),
    }
}

fn find_empty_audio_lane(project: &Project, at: u32, end: u32) -> Option<usize> {
    (0..project.tracks.len())
        .find(|&lane| {
            let track = &project.tracks[lane];
            !track.is_empty()
                && track.iter().all(|c| c.audio_only)
                && track.iter().all(|c| c.end() <= at || end <= c.at)
        })
        .or_else(|| (project.tracks.len() < MAX_TRACKS).then_some(project.tracks.len()))
}

fn sync_id_insert(ids: &mut Vec<Vec<String>>, lane: usize, index: usize, id: String) {
    if ids.len() <= lane {
        ids.resize_with(lane + 1, Vec::new);
    }
    ids[lane].insert(index, id);
}
