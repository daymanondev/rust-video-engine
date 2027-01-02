//! Integration tests for local `whisper.cpp` automatic captions across CLI,
//! agent patch batches, MCP stdio server, and real Metal inference.
use anyhow::{Context, Result, ensure};
use rust_video_engine::{
    audio::EXPORT_RATE,
    timeline::{Project, srt},
};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
};

struct McpClient {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl McpClient {
    fn spawn_with_env(envs: &[(&str, &Path)]) -> Result<Self> {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_rust-video-engine"));
        cmd.arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        for (k, v) in envs {
            cmd.env(k, v);
        }
        let mut child = cmd
            .spawn()
            .context("failed to spawn rust-video-engine mcp")?;
        let stdin = child.stdin.take().context("missing child stdin")?;
        let stdout = BufReader::new(child.stdout.take().context("missing child stdout")?);
        Ok(Self {
            child,
            stdin,
            stdout,
            next_id: 1,
        })
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let msg = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        writeln!(self.stdin, "{}", serde_json::to_string(&msg)?)?;
        self.stdin.flush()?;
        let mut line = String::new();
        let n = self.stdout.read_line(&mut line)?;
        ensure!(n > 0, "MCP server closed stdout unexpectedly");
        let reply: Value = serde_json::from_str(line.trim())?;
        ensure!(reply["id"] == json!(id), "MCP reply id mismatch: {reply}");
        Ok(reply)
    }

    fn tool(&mut self, name: &str, arguments: Value) -> Result<Value> {
        let reply = self.call(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        )?;
        ensure!(reply.get("error").is_none(), "JSON-RPC error: {reply}");
        Ok(reply["result"].clone())
    }

    fn shutdown(mut self) -> Result<()> {
        drop(self.stdin);
        let status = self.child.wait()?;
        ensure!(status.success(), "MCP server exited with {status}");
        Ok(())
    }
}

fn write_sine_wav(path: &Path, seconds: usize, freq_hz: f32, amplitude: f32) -> Result<()> {
    let rate = EXPORT_RATE;
    let samples = seconds * rate as usize;
    let data_bytes = (samples * 4) as u32;
    let mut data = Vec::with_capacity(44 + data_bytes as usize);
    data.extend_from_slice(b"RIFF");
    data.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    data.extend_from_slice(b"WAVEfmt ");
    data.extend_from_slice(&16u32.to_le_bytes());
    data.extend_from_slice(&1u16.to_le_bytes());
    data.extend_from_slice(&2u16.to_le_bytes());
    data.extend_from_slice(&rate.to_le_bytes());
    data.extend_from_slice(&(rate * 4).to_le_bytes());
    data.extend_from_slice(&4u16.to_le_bytes());
    data.extend_from_slice(&16u16.to_le_bytes());
    data.extend_from_slice(b"data");
    data.extend_from_slice(&data_bytes.to_le_bytes());
    for i in 0..samples {
        let t = i as f32 / rate as f32;
        let s = (t * freq_hz * std::f32::consts::TAU).sin() * amplitude;
        let q = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        data.extend_from_slice(&q.to_le_bytes());
        data.extend_from_slice(&q.to_le_bytes());
    }
    fs::write(path, data)?;
    Ok(())
}

#[cfg(unix)]
#[test]
fn p81_mock_whisper_mcp_cli_and_autosave_guard() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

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

    let script = r#"#!/bin/sh
out=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    -of) out="$2"; shift 2 ;;
    *) shift ;;
  esac
done
echo "whisper_print_progress_callback: progress = 100%" >&2
cat > "${out}.json" <<'EOF'
{
  "result": { "language": "en" },
  "transcription": [
    { "offsets": { "from": 0, "to": 1200 }, "text": " First line " },
    { "offsets": { "from": 1300, "to": 2800 }, "text": " Test glyphs ắ ệ ư 🐝 " }
  ]
}
EOF
"#;
    fs::write(&mock_bin, script)?;
    fs::set_permissions(&mock_bin, fs::Permissions::from_mode(0o755))?;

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

    let list = mcp.call("tools/list", json!({}))?;
    assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 8);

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
