use super::{audio::write_mono_wav_16k, process::run_whisper_cli_once, *};
use std::{fs, thread};

fn dummy_clip(path: &Path, at: u32, length: u32, audio_only: bool) -> crate::timeline::Clip {
    crate::timeline::Clip {
        path: path.to_path_buf(),
        at,
        source: 0,
        length,
        gain: 1.0,
        muted: false,
        opacity: if audio_only { 0.0 } else { 1.0 },
        rect: [0.0, 0.0, 1.0, 1.0],
        turn: 0,
        audio_only,
        dialogue: false,
        envelope: Vec::new(),
    }
}

#[test]
fn parse_whisper_json_filters_hallucinations_and_keeps_unicode() -> Result<()> {
    let json = r#"{
            "result": { "language": "vi" },
            "transcription": [
                { "offsets": { "from": 0, "to": 1000 }, "text": " [BLANK_AUDIO] " },
                { "offsets": { "from": 500, "to": 1500 }, "text": "(music)" },
                { "offsets": { "from": 1500, "to": 2000 }, "text": " ♪ ♫ " },
                { "offsets": { "from": 2000, "to": 2000 }, "text": "Zero length" },
                { "offsets": { "from": 2100, "to": 4200 }, "text": " Test glyphs ắ ệ ư a\u0309 🐝 " }
            ]
        }"#;
    let (lang, segs) = parse_whisper_json(json)?;
    assert_eq!(lang, "vi");
    assert_eq!(
        segs,
        vec![RawSegment {
            from_ms: 2100,
            to_ms: 4200,
            text: "Test glyphs ắ ệ ư a\u{0309} 🐝".into(),
        }]
    );
    Ok(())
}

#[test]
fn join_overlapping_chunks_deduplicates_seam_without_drops() {
    let chunks = vec![
        (
            0,
            120_000,
            vec![
                RawSegment {
                    from_ms: 0,
                    to_ms: 3000,
                    text: "First line".into(),
                },
                RawSegment {
                    from_ms: 118_100,
                    to_ms: 119_500,
                    text: "Boundary phrase".into(),
                },
                RawSegment {
                    from_ms: 119_200,
                    to_ms: 120_000,
                    text: "Late tail".into(),
                },
            ],
        ),
        (
            118_000,
            200_000,
            vec![
                RawSegment {
                    from_ms: 100,
                    to_ms: 1500,
                    text: "Boundary phrase".into(),
                },
                RawSegment {
                    from_ms: 1200,
                    to_ms: 3000,
                    text: "Next phrase".into(),
                },
            ],
        ),
    ];
    let joined = join_overlapping_chunks(&chunks, 2000);
    let texts: Vec<&str> = joined.iter().map(|s| s.text.as_str()).collect();
    assert_eq!(texts, vec!["First line", "Boundary phrase", "Next phrase"]);
    assert_eq!(joined[2].from_ms, 119_200);
    assert_eq!(joined[2].to_ms, 121_000);
}

#[test]
fn select_dialogue_clips_prefers_detached_non_ducked_audio() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let video_path = dir.path().join("video.mp4");
    let dialogue_path = dir.path().join("dialogue.wav");
    let music_path = dir.path().join("music.wav");
    fs::write(&video_path, b"video")?;
    fs::write(&dialogue_path, b"dialogue")?;
    fs::write(&music_path, b"music")?;

    let mut video = dummy_clip(&video_path, 0, 60, false);
    video.gain = 0.0; // silenced after Detach Audio
    let dialogue = dummy_clip(&dialogue_path, 0, 60, true);
    let mut music = dummy_clip(&music_path, 0, 60, true);
    music.envelope.push(crate::timeline::GainPoint {
        source: 0,
        gain: 0.3,
    });

    let p: Project = serde_json::from_value(serde_json::json!({
        "version": 1,
        "size": [640, 360],
        "rate": [30, 1],
        "tracks": [[video], [dialogue], [music]]
    }))?;
    assert_eq!(select_dialogue_clips(&p, &Scope::Auto)?, vec![(1, 0)]);
    assert_eq!(select_dialogue_clips(&p, &Scope::Track(2))?, vec![(2, 0)]);
    assert!(select_dialogue_clips(&p, &Scope::Clip(0, 0)).is_err());
    Ok(())
}

#[test]
fn transcript_cache_key_and_cleanup_respect_unmanaged_files() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let src = dir.path().join("clip.wav");
    fs::write(&src, b"audio-data")?;
    let (canon, len, mtime) = file_fingerprint(&src)?;
    let opts = TranscribeOptions::default();
    let p1 = transcript_cache_path(dir.path(), &canon, len, mtime, 0, 16000, "abc", &opts);
    let p2 = transcript_cache_path(dir.path(), &canon, len, mtime, 0, 16000, "abc", &opts);
    assert_eq!(p1, p2);
    assert!(cache::is_cache_transcript(&p1));

    let mut opts_vi = opts.clone();
    opts_vi.language = "vi".into();
    let p3 = transcript_cache_path(dir.path(), &canon, len, mtime, 0, 16000, "abc", &opts_vi);
    assert_ne!(p1, p3);

    let keep = dir.path().join("notes.json");
    fs::write(&keep, b"keep")?;
    fs::write(&p1, vec![b'a'; 80])?;
    thread::sleep(Duration::from_millis(15));
    fs::write(&p3, vec![b'b'; 80])?;
    let mut protected = HashSet::new();
    protected.insert(p3.clone());
    assert_eq!(prune_cache_in(dir.path(), 80, &protected)?, 1);
    assert!(!p1.exists());
    assert!(p3.exists());
    assert!(keep.exists());

    assert_eq!(clear_cache_in(dir.path())?, 1);
    assert!(!p3.exists());
    assert!(keep.exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn mock_whisper_binary_reports_progress_and_supports_cancel() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir()?;
    let mock = dir.path().join("mock-whisper.sh");
    let script = r#"#!/bin/sh
out=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    -of) out="$2"; shift 2 ;;
    *) shift ;;
  esac
done
if [ "${MOCK_SLOW:-0}" = "1" ]; then
  echo "whisper_print_progress_callback: progress =  10%" >&2
  sleep 10
fi
echo "whisper_print_progress_callback: progress =  50%" >&2
echo "whisper_print_progress_callback: progress = 100%" >&2
cat > "${out}.json" <<'EOF'
{"result":{"language":"en"},"transcription":[{"offsets":{"from":0,"to":900},"text":"Hello mock"}]}
EOF
"#;
    fs::write(&mock, script)?;
    let mut perms = fs::metadata(&mock)?.permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&mock, perms)?;

    let model = dir.path().join("dummy.bin");
    let mut model_bytes = b"lmgg".to_vec();
    model_bytes.resize(2048, 0);
    fs::write(&model, model_bytes)?;

    let wav = dir.path().join("in.wav");
    let samples = vec![0.3f32; 16000];
    write_mono_wav_16k(&wav, &samples, 0.3)?;

    let opts = TranscribeOptions {
        language: "auto".into(),
        model: ModelSpec::Custom(model.clone()),
        vad: false,
        ..Default::default()
    };
    let cancel = AtomicBool::new(false);
    let mut seen = Vec::new();
    let (lang, segs) = run_whisper_cli_once(
        &mock,
        &model,
        None,
        &wav,
        &dir.path().join("out"),
        &opts,
        &cancel,
        &mut |p| seen.push(p),
    )?;
    assert_eq!(lang, "en");
    assert_eq!(segs.len(), 1);
    assert_eq!(segs[0].text, "Hello mock");
    assert!(seen.contains(&100));

    // Verify immediate cancellation kills the child cleanly.
    let slow_mock = dir.path().join("slow-mock.sh");
    fs::write(&slow_mock, "#!/bin/sh\nsleep 10\n")?;
    fs::set_permissions(&slow_mock, fs::Permissions::from_mode(0o755))?;
    let cancel2 = std::sync::Arc::new(AtomicBool::new(false));
    let cancel_trigger = cancel2.clone();
    let trigger = thread::spawn(move || {
        thread::sleep(Duration::from_millis(80));
        cancel_trigger.store(true, Ordering::Release);
    });
    let t0 = Instant::now();
    let err = run_whisper_cli_once(
        &slow_mock,
        &model,
        None,
        &wav,
        &dir.path().join("out2"),
        &opts,
        &cancel2,
        &mut |_| {},
    )
    .unwrap_err();
    trigger.join().unwrap();
    assert!(err.to_string().contains("canceled"));
    assert!(t0.elapsed() < Duration::from_secs(2));
    Ok(())
}

#[test]
fn language_validation_and_model_parsing() {
    assert_eq!(validate_language("AUTO").unwrap(), "auto");
    assert_eq!(validate_language("vi").unwrap(), "vi");
    assert_eq!(validate_language("en").unwrap(), "en");
    assert!(validate_language("").is_err());
    assert!(validate_language("--help").is_err());
    assert!(validate_language("klingon").is_err());

    assert_eq!(
        ModelSpec::parse("turbo").unwrap(),
        ModelSpec::Preset(ModelPreset::Turbo)
    );
    assert_eq!(
        ModelSpec::parse("small").unwrap(),
        ModelSpec::Preset(ModelPreset::Small)
    );
    assert_eq!(
        ModelSpec::parse("base").unwrap(),
        ModelSpec::Preset(ModelPreset::Base)
    );
    assert_eq!(
        ModelSpec::parse("/tmp/custom.bin").unwrap(),
        ModelSpec::Custom(PathBuf::from("/tmp/custom.bin"))
    );
    assert!(ModelSpec::parse("invalid").is_err());
}
#[test]
fn repeated_speech_is_only_deduplicated_across_overlapping_windows() {
    let phrase = |from_ms, to_ms| RawSegment {
        from_ms,
        to_ms,
        text: "Hello".into(),
    };
    let windows = [
        (
            0,
            120_000,
            vec![phrase(0, 400), phrase(700, 1100), phrase(118_400, 119_300)],
        ),
        (
            118_000,
            200_000,
            vec![phrase(600, 1600), phrase(1700, 2100)],
        ),
    ];
    assert_eq!(
        join_overlapping_chunks(&windows, 2000),
        [
            phrase(0, 400),
            phrase(700, 1100),
            phrase(118_400, 119_300),
            phrase(119_700, 120_100)
        ]
    );
}
#[test]
fn canceled_analysis_does_not_prepare_media_or_models() -> Result<()> {
    let p: Project = serde_json::from_value(serde_json::json!({
        "version":1,"size":[640,360],"rate":[30,1],
        "tracks":[[dummy_clip(Path::new("offline.mp4"),0,30,false)]]
    }))?;
    let error = transcribe_project(
        &p,
        &TranscribeOptions::default(),
        &AtomicBool::new(true),
        |_, _| {},
    )
    .unwrap_err();
    assert_eq!(error.to_string(), "Transcription canceled");
    Ok(())
}
#[test]
fn a_seam_duplicate_can_only_match_one_phrase() {
    let yes = |from_ms, to_ms| RawSegment {
        from_ms,
        to_ms,
        text: "Yes".into(),
    };
    let windows = [
        (0, 120_000, vec![yes(118_200, 119_700)]),
        (118_000, 200_000, vec![yes(400, 1600), yes(1600, 1900)]),
    ];
    assert_eq!(join_overlapping_chunks(&windows, 2000).len(), 2);
}
#[test]
fn auto_selection_prefers_isolated_dialogue_over_music_bed() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let video = dir.path().join("talk.mp4");
    let voice = dir.path().join("voice.wav");
    let music = dir.path().join("music.wav");
    fs::write(&video, b"v")?;
    write_mono_wav_16k(&voice, &vec![0.35; 16_000], 0.35)?;
    write_mono_wav_16k(&music, &vec![0.25; 16_000], 0.25)?;
    let mut v_clip = dummy_clip(&video, 0, 30, false);
    v_clip.gain = 0.0;
    let mut d_clip = dummy_clip(&voice, 0, 30, true);
    d_clip.dialogue = true;
    let mut m_clip = dummy_clip(&music, 0, 30, true);
    m_clip.gain = 0.2;
    let p: Project = serde_json::from_value(serde_json::json!({
        "version": 1,
        "size": [640, 360],
        "rate": [30, 1],
        "tracks": [[v_clip], [d_clip], [m_clip]],
    }))?;
    let selected = select_dialogue_clips(&p, &Scope::Auto)?;
    assert_eq!(selected, vec![(1, 0)]);
    Ok(())
}

#[test]
fn silent_explicit_dialogue_does_not_fall_back_to_music_bed() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let video = dir.path().join("talk.mp4");
    let voice = dir.path().join("silent-voice.wav");
    let music = dir.path().join("music.wav");
    fs::write(&video, b"v")?;
    write_mono_wav_16k(&voice, &vec![0.0; 16_000], 0.0)?;
    write_mono_wav_16k(&music, &vec![0.25; 16_000], 0.25)?;
    let mut v_clip = dummy_clip(&video, 0, 30, false);
    v_clip.gain = 0.0;
    let mut d_clip = dummy_clip(&voice, 0, 30, true);
    d_clip.dialogue = true;
    let mut m_clip = dummy_clip(&music, 0, 30, true);
    m_clip.gain = 0.2;
    let p: Project = serde_json::from_value(serde_json::json!({
        "version": 1,
        "size": [640, 360],
        "rate": [30, 1],
        "tracks": [[v_clip], [d_clip], [m_clip]],
    }))?;
    let selected = select_dialogue_clips(&p, &Scope::Auto)?;
    assert!(
        selected.is_empty(),
        "expected no fallback to music bed, got {selected:?}"
    );
    Ok(())
}
