//! Integration tests for local `whisper.cpp` automatic captions across CLI,
//! agent patch batches, MCP stdio server, and real Metal inference.
use anyhow::{Context, Result, ensure};
use rust_video_engine::timeline::{Project, srt};
use serde_json::{Value, json};
use std::{fs, path::PathBuf, process::Command};
mod support;
use support::{McpClient, write_sine_wav};
fn mock_whisper(bin: &std::path::Path, reply: Value) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    fs::write(
        bin,
        format!(
            r#"#!/bin/sh
while [ "$#" -gt 1 ]; do
    if [ "$1" = "-of" ]; then
        cat > "$2.json" <<'JSON'
{reply}
JSON
        exit 0
    fi
    shift
done
exit 1
"#
        ),
    )?;
    fs::set_permissions(bin, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

#[test]
fn p81_mock_whisper_mcp_cli_and_autosave_guard() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let cache_dir = dir.path().join("whisper-cache");
    let mock_bin = dir.path().join("mock-whisper.sh");
    let model_path = dir.path().join("dummy-model.bin");
    let wav_path = dir.path().join("dialogue.wav");
    let rvt_path = dir.path().join("demo.rvt");
    let srt_out = dir.path().join("dryrun.srt");
    let patched_out = dir.path().join("demo-transcribed.rvt");

    let mut model_bytes = b"lmgg".to_vec();
    model_bytes.resize(2048, 0);
    fs::write(&model_path, model_bytes)?;

    mock_whisper(
        &mock_bin,
        json!({
          "result": { "language": "en" },
          "transcription": [
            { "offsets": { "from": 0, "to": 1200 }, "text": " First line " },
            { "offsets": { "from": 1300, "to": 2800 }, "text": " Test glyphs ắ ệ ư 🐝 " }
          ]
        }),
    )?;

    write_sine_wav(&wav_path, 3, 220.0, 0.3)?;
    let p: Project = serde_json::from_str(&format!(
        r#"{{
            "version": 1,
            "size": [640, 360],
            "rate": [30, 1],
            "tracks": [[{{
                "path": "{}",
                "at": 0,
                "source": 0,
                "length": 90,
                "gain": 1.0,
                "opacity": 1.0,
                "rect": [0, 0, 1, 1],
                "audio_only": true
            }}]]
        }}"#,
        wav_path.display()
    ))?;
    p.save(&rvt_path, false)?;
    let p = Project::open(&rvt_path)?;
    let base_rev = p.revision();

    let mut mcp = McpClient::spawn_with_env(&[
        ("RVE_WHISPER_BIN", &mock_bin),
        ("RVE_WHISPER_CACHE_DIR", &cache_dir),
    ])?;

    mcp.notify("notifications/initialized")?;
    let list = mcp.call("tools/list", json!({}))?;
    assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 10);

    // 1. Dry-run transcribe_captions leaves the source project intact and exports SRT.
    let dry = mcp.tool(
        "transcribe_captions",
        json!({
            "projectPath": rvt_path,
            "model": model_path,
            "vad": false,
            "outputSrtPath": srt_out,
        }),
    )?;
    assert_ne!(dry["isError"], true, "MCP error: {dry}");
    let sc = &dry["structuredContent"];
    assert_eq!(sc["appliedToDisk"], false);
    assert_eq!(sc["captionCount"], 2);
    assert_eq!(sc["cacheHits"], 0);
    assert_eq!(Project::open(&rvt_path)?.captions.len(), 0);
    let parsed_srt = srt::read_srt(&srt_out, [30, 1])?;
    assert_eq!(parsed_srt.len(), 2);
    assert_eq!(parsed_srt[1].text, "Test glyphs ắ ệ ư 🐝");

    // 2. Second call hits the transcript cache.
    let warm = mcp.tool(
        "transcribe_captions",
        json!({
            "projectPath": rvt_path,
            "model": model_path,
            "vad": false,
            "outputProjectPath": patched_out,
        }),
    )?;
    assert_ne!(warm["isError"], true, "MCP error: {warm}");
    assert_eq!(warm["structuredContent"]["appliedToDisk"], true);
    assert_eq!(warm["structuredContent"]["cacheHits"], 1);
    assert_eq!(Project::open(&patched_out)?.captions.len(), 2);

    // 3. Stale baseRevision is rejected on inPlace update.
    let stale = mcp.tool(
        "transcribe_captions",
        json!({
            "projectPath": rvt_path,
            "model": model_path,
            "vad": false,
            "inPlace": true,
            "baseRevision": "rev_stale",
        }),
    )?;
    assert_eq!(stale["isError"], true);

    // 4. Patch batch combining transcribeCaptions + setCaptionsVisible.
    let proposed = mcp.tool(
        "propose_edits",
        json!({
            "projectPath": rvt_path,
            "patch": {
                "baseRevision": base_rev,
                "operations": [
                    {
                        "op": "transcribeCaptions",
                        "language": "auto",
                        "model": model_path,
                        "vad": false
                    },
                    { "op": "setCaptionsVisible", "visible": true }
                ]
            }
        }),
    )?;
    assert_ne!(proposed["isError"], true, "MCP error: {proposed}");
    assert_eq!(
        proposed["structuredContent"]["snapshot"]["captions"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    mcp.shutdown()?;

    // 5. CLI whisper-models works cleanly.
    let models_out = Command::new(env!("CARGO_BIN_EXE_rust-video-engine"))
        .args(["timeline", "whisper-models"])
        .output()?;
    assert!(models_out.status.success());
    let models_json: Value = serde_json::from_slice(&models_out.stdout)?;
    assert_eq!(models_json["models"].as_array().unwrap().len(), 3);

    // 6. Pending autosave blocks CLI in-place transcribe AND leaves no orphan SRT on MCP inPlace.
    let mut unsaved = p.clone();
    unsaved.add_caption(0, 30, "Unsaved draft")?;
    let mut file = rust_video_engine::timeline::ProjectFile::new(&rvt_path, &p)?;
    file.autosave(&p, &unsaved, 0, 0)?;
    let orphan_srt = dir.path().join("must-not-exist.srt");
    let mut mcp2 = McpClient::spawn_with_env(&[
        ("RVE_WHISPER_BIN", &mock_bin),
        ("RVE_WHISPER_CACHE_DIR", &cache_dir),
    ])?;
    let blocked_mcp = mcp2.tool(
        "transcribe_captions",
        json!({
            "projectPath": rvt_path,
            "model": model_path,
            "vad": false,
            "inPlace": true,
            "outputSrtPath": orphan_srt,
        }),
    )?;
    assert_eq!(blocked_mcp["isError"], true);
    assert!(
        !orphan_srt.exists(),
        "failed in-place transcribe must not leave an orphan SRT file"
    );
    mcp2.shutdown()?;

    let blocked = Command::new(env!("CARGO_BIN_EXE_rust-video-engine"))
        .args([
            "timeline",
            "transcribe",
            rvt_path.to_str().unwrap(),
            "auto",
            model_path.to_str().unwrap(),
        ])
        .env("RVE_WHISPER_BIN", &mock_bin)
        .env("RVE_WHISPER_CACHE_DIR", &cache_dir)
        .output()?;
    assert!(!blocked.status.success());
    assert!(
        Project::load_autosave(&rvt_path, &p)?.is_some(),
        "autosave sidecar must survive rejected transcribe"
    );
    Ok(())
}

#[test]
#[ignore = "requires VIDEO_SAMPLE, whisper-cli, Metal and network on first model download"]
fn p81_real_whisper_metal_cache_duck_and_mp4_round_trip() -> Result<()> {
    let source = PathBuf::from(std::env::var_os("VIDEO_SAMPLE").context("Set VIDEO_SAMPLE")?);
    let dir = tempfile::tempdir()?;
    let cache_dir = dir.path().join("whisper-cache");
    let music_wav = dir.path().join("music.wav");
    let rvt_path = dir.path().join("real.rvt");
    let srt_path = dir.path().join("real.srt");
    let mp4_path = dir.path().join("real.mp4");

    // Trim a 12-second (360-frame @ 30fps) dialogue segment from VIDEO_SAMPLE.
    let mut project = Project::demo(&source, 1, 360, false)?;
    write_sine_wav(&music_wav, 12, 440.0, 0.15)?;
    project.add(
        1,
        rust_video_engine::timeline::Clip {
            path: music_wav.canonicalize()?,
            at: 0,
            source: 0,
            length: 360,
            gain: 0.2,
            muted: false,
            opacity: 0.0,
            rect: [0.0, 0.0, 1.0, 1.0],
            turn: 0,
            audio_only: true,
            dialogue: false,
            envelope: Vec::new(),
        },
    )?;
    project.save(&rvt_path, false)?;

    // Track 2 music must be ignored automatically during whole-project dialogue selection.
    let selected = rust_video_engine::whisper::select_dialogue_clips(
        &project,
        &rust_video_engine::whisper::Scope::Auto,
    )?;
    assert_eq!(selected, vec![(0, 0)]);

    // First run executes real whisper-cli on Metal.
    let out1 = Command::new(env!("CARGO_BIN_EXE_rust-video-engine"))
        .args([
            "timeline",
            "transcribe",
            rvt_path.to_str().unwrap(),
            "auto",
            "turbo",
        ])
        .env("RVE_WHISPER_CACHE_DIR", &cache_dir)
        .output()?;
    ensure!(
        out1.status.success(),
        "First whisper transcribe failed: {}",
        String::from_utf8_lossy(&out1.stderr)
    );
    let stdout1 = String::from_utf8_lossy(&out1.stdout);
    assert!(stdout1.contains("cached=0/1"), "unexpected: {stdout1}");

    // Second run must hit the local transcript cache immediately.
    let out2 = Command::new(env!("CARGO_BIN_EXE_rust-video-engine"))
        .args([
            "timeline",
            "transcribe",
            rvt_path.to_str().unwrap(),
            "auto",
            "turbo",
        ])
        .env("RVE_WHISPER_CACHE_DIR", &cache_dir)
        .output()?;
    ensure!(
        out2.status.success(),
        "Cached whisper transcribe failed: {}",
        String::from_utf8_lossy(&out2.stderr)
    );
    let stdout2 = String::from_utf8_lossy(&out2.stdout);
    assert!(stdout2.contains("cached=1/1"), "unexpected: {stdout2}");

    let updated = Project::open(&rvt_path)?;
    assert!(
        !updated.captions.is_empty(),
        "Expected at least one speech cue from VIDEO_SAMPLE"
    );
    updated.export_srt(&srt_path, false)?;
    assert!(srt_path.is_file());

    // Burn captions into MP4 export and confirm valid streams.
    let mp4_out = Command::new(env!("CARGO_BIN_EXE_rust-video-engine"))
        .args([
            "timeline",
            "mp4",
            rvt_path.to_str().unwrap(),
            mp4_path.to_str().unwrap(),
        ])
        .output()?;
    ensure!(
        mp4_out.status.success(),
        "MP4 export failed: {}",
        String::from_utf8_lossy(&mp4_out.stderr)
    );
    let exported = Project::from_video(&mp4_path)?;
    assert_eq!(exported.info().frames, 360);
    Ok(())
}

struct Fixture {
    dir: tempfile::TempDir,
    project: PathBuf,
    model: PathBuf,
    bin: PathBuf,
}
impl Fixture {
    fn new(text: &str) -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let project = dir.path().join("source.rvt");
        let bin = dir.path().join("whisper.sh");
        let model = dir.path().join("local.bin");
        let wav = dir.path().join("voice.wav");
        write_sine_wav(&wav, 3, 220., 0.3)?;
        fs::write(&model, [b"lmgg".as_slice(), &[0; 1024]].concat())?;
        let reply = json!({"transcription":[{"offsets":{"from":0,"to":500},"text":text}]});
        mock_whisper(&bin, reply)?;
        let clip = |at| {
            json!({"path":wav,"at":at,"source":0,"length":30,"gain":1.0,
            "opacity":1.0,"rect":[0,0,1,1],"audio_only":true})
        };
        let p: Project =
            serde_json::from_value(json!({"version":1,"size":[640,360],"rate":[30,1],
            "tracks":[[clip(0),clip(60)],[clip(30)]],
            "hide_captions":true,"captions":[{"at":0,"length":90,"text":"Manual"}]}))?;
        p.save(&project, false)?;
        Ok(Self {
            dir,
            project,
            model,
            bin,
        })
    }

    fn transcribe(&self, mut args: Value) -> Result<Value> {
        let mut client = McpClient::spawn_with_env(&[
            ("RVE_WHISPER_BIN", &self.bin),
            ("RVE_WHISPER_CACHE_DIR", self.dir.path()),
        ])?;
        args["projectPath"] = json!(self.project);
        args["model"] = json!(self.model);
        args["vad"] = json!(false);
        let result = client.tool("transcribe_captions", args)?;
        client.shutdown()?;
        Ok(result)
    }
}

#[test]
fn no_speech_preserves_manual_captions_and_visibility() -> Result<()> {
    let f = Fixture::new("[BLANK_AUDIO]")?;
    let original = fs::read(&f.project)?;
    let result = f.transcribe(json!({"inPlace":true}))?;
    assert!(
        fs::read(&f.project)? == original,
        "project changed without any speech"
    );
    assert_eq!(result["structuredContent"]["appliedToDisk"], false);
    Ok(())
}

#[test]
fn track_generation_preserves_cues_in_gaps() -> Result<()> {
    for args in [
        json!({"track":1,"inPlace":true}),
        json!({"track":1,"replace":false,"inPlace":true}),
    ] {
        let f = Fixture::new("Voice")?;
        let result = f.transcribe(args)?;
        ensure!(result["isError"] != true, "{result}");
        let project = Project::open(&f.project)?;
        let cues: Vec<_> = project
            .captions
            .iter()
            .map(|c| (c.at, c.length, c.text.as_str()))
            .collect();
        assert_eq!(
            cues,
            [(0, 15, "Voice"), (30, 30, "Manual"), (60, 15, "Voice")]
        );
    }
    Ok(())
}

#[test]
fn failed_srt_keeps_project_unchanged() -> Result<()> {
    let f = Fixture::new("Voice")?;
    let original = fs::read(&f.project)?;
    let result =
        f.transcribe(json!({"inPlace":true,"outputSrtPath":f.dir.path().join("missing/out.srt")}))?;
    assert_eq!(result["isError"], true);
    assert!(
        fs::read(&f.project)? == original,
        "project changed despite failed SRT"
    );
    Ok(())
}

#[test]
#[ignore = "requires VIDEO_SAMPLE with dialogue in both halves, Metal and Whisper Turbo"]
fn partial_detach_keeps_both_halves_of_dialogue() -> Result<()> {
    use rust_video_engine::timeline::Edit;
    let dir = tempfile::tempdir()?;
    let source = PathBuf::from(std::env::var_os("VIDEO_SAMPLE").context("Set VIDEO_SAMPLE")?);
    let mut project = Project::demo(&source, 1, 360, false)?;
    project.edit(0, 180, Edit::Split)?;
    let transcribe = |name: &str, p: &Project| -> Result<Project> {
        let path = dir.path().join(name);
        p.save(&path, false)?;
        let out = Command::new(env!("CARGO_BIN_EXE_rust-video-engine"))
            .args(["timeline", "transcribe"])
            .arg(&path)
            .args(["auto", "turbo"])
            .env("RVE_WHISPER_CACHE_DIR", dir.path())
            .output()?;
        ensure!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        Project::open(&path)
    };
    let before = transcribe("before.rvt", &project)?;
    assert!(
        before.captions.iter().any(|c| c.at < 180) && before.captions.iter().any(|c| c.at >= 180)
    );
    project.detach_audio_checked(0, 0)?;
    let after = transcribe("after.rvt", &project)?;
    assert_eq!(after.captions.len(), before.captions.len());
    assert!(after.captions == before.captions);
    Ok(())
}

#[test]
fn custom_model_works_offline_without_silero() -> Result<()> {
    let f = Fixture::new("Voice")?;
    let out = Command::new(env!("CARGO_BIN_EXE_rust-video-engine"))
        .args(["timeline", "transcribe"])
        .arg(&f.project)
        .arg("en")
        .arg(&f.model)
        .env("RVE_WHISPER_BIN", &f.bin)
        .env("RVE_WHISPER_CACHE_DIR", f.dir.path())
        // A regular file cannot serve as a download directory.
        .env("RVE_WHISPER_MODEL_DIR", &f.model)
        .output()?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(Project::open(&f.project)?.captions[0].text, "Voice");
    Ok(())
}

#[test]
#[ignore = "requires FFmpeg for a silent video fixture"]
fn silent_video_reports_no_speech_without_writing() -> Result<()> {
    let f = Fixture::new("Unexpected")?;
    let path = f.dir.path().join("silent.mov");
    let output = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=size=64x64:rate=30",
            "-f",
            "lavfi",
            "-i",
            "anullsrc=r=48000:cl=stereo",
            "-t",
            "1",
            "-c:v",
            "mpeg4",
            "-c:a",
            "pcm_s16le",
        ])
        .arg(&path)
        .output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut p = Project::from_video(&path)?;
    p.add_caption(0, 30, "Manual")?;
    p.save(&f.project, true)?;
    let original = fs::read(&f.project)?;
    let result = f.transcribe(json!({"inPlace":true}))?;
    ensure!(result["isError"] != true, "{result}");
    assert_eq!(result["structuredContent"]["noSpeech"], true);
    assert_eq!(original, fs::read(&f.project)?);
    Ok(())
}

#[test]
fn detached_dialogue_does_not_select_unrelated_ranges_from_the_same_file() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("source.wav");
    write_sine_wav(&path, 3, 220., 0.25)?;
    let mut p: Project = serde_json::from_value(json!({
      "version":1,"size":[640,360],"rate":[30,1],
      "tracks":[[{"path":path,"audio_only":false,"at":0,"source":0,"length":30,"gain":1.0,"opacity":1.0,"rect":[0,0,1,1]}]]
    }))?;
    let lane = p.detach_audio(0, 0)?;
    let mut other = p.tracks[lane][0].clone();
    other.source = 60;
    p.tracks.push(vec![other]);
    use rust_video_engine::whisper::{Scope, select_dialogue_clips};
    assert_eq!(select_dialogue_clips(&p, &Scope::Auto)?, vec![(lane, 0)]);
    Ok(())
}

#[test]
fn empty_cli_and_batch_results_preserve_existing_subtitles() -> Result<()> {
    let f = Fixture::new("[MUSIC]")?;
    let before = fs::read(&f.project)?;
    let original = Project::open(&f.project)?;
    let patch = f.dir.path().join("patch.json");
    fs::write(
        &patch,
        serde_json::to_vec(&json!({
            "baseRevision":original.revision(),
            "operations":[{"op":"transcribeCaptions","model":"local.bin","clipId":"c1","vad":false}]
        }))?,
    )?;
    let out = f.dir.path().join("out.rvt");
    for action in ["transcribe", "patch"] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_rust-video-engine"));
        command.args(["timeline", action]).arg(&f.project);
        match action {
            "patch" => command.arg(&patch).arg(&out),
            _ => command.arg("auto").arg(&f.model),
        };
        let result = command
            .env("RVE_WHISPER_BIN", &f.bin)
            .env("RVE_WHISPER_CACHE_DIR", f.dir.path())
            .output()?;
        ensure!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(fs::read(&f.project)? == before);
    }
    assert_eq!(Project::open(&out)?.revision(), original.revision());
    Ok(())
}

#[test]
fn caption_and_srt_outputs_match_and_refuse_overwrite() -> Result<()> {
    let f = Fixture::new("Voice")?;
    let project = f.dir.path().join("out.rvt");
    let srt_path = f.dir.path().join("out.srt");
    let result =
        f.transcribe(json!({"outputProjectPath":project,"outputSrtPath":srt_path,"clipId":"c1"}))?;
    ensure!(result["isError"] != true, "{result}");
    let updated = Project::open(&project)?;
    assert_eq!(updated.captions, srt::read_srt(&srt_path, updated.rate)?);
    assert_eq!(updated.captions[1].text, "Manual");
    let before = fs::read(&f.project)?;
    let subtitles = fs::read(&srt_path)?;
    let result = f.transcribe(json!({"outputSrtPath":srt_path,"inPlace":true}))?;
    assert_eq!(result["isError"], true);
    assert!(fs::read(&f.project)? == before && fs::read(&srt_path)? == subtitles);
    Ok(())
}
