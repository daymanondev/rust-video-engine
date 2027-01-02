//! End-to-end integration test driving the real `rust-video-engine mcp` stdio
//! server over pipes with `VIDEO_SAMPLE`.
use anyhow::{Context, Result, ensure};
use rust_video_engine::{
    audio::EXPORT_RATE,
    decode::Decoder,
    timeline::{Project, agent::Patch},
};
use serde_json::{Value, json};
use std::{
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
    fn spawn() -> Result<Self> {
        let mut child = Command::new(env!("CARGO_BIN_EXE_rust-video-engine"))
            .arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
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

    fn notify(&mut self, method: &str) -> Result<()> {
        let msg = json!({ "jsonrpc": "2.0", "method": method });
        writeln!(self.stdin, "{}", serde_json::to_string(&msg)?)?;
        self.stdin.flush()?;
        Ok(())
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
        let reply: Value = serde_json::from_str(line.trim())
            .with_context(|| format!("non-JSON line on MCP stdout: {line:?}"))?;
        ensure!(
            reply["id"] == json!(id),
            "MCP reply id mismatch: expected {id}, got {reply}"
        );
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
    let mut data = Vec::with_capacity(44 + samples * 4);
    let data_bytes = (samples * 4) as u32;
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
        let s = (2.0 * std::f32::consts::PI * freq_hz * t).sin() * amplitude;
        let v = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        data.extend_from_slice(&v.to_le_bytes());
        data.extend_from_slice(&v.to_le_bytes());
    }
    std::fs::write(path, data)?;
    Ok(())
}

#[test]
#[ignore = "requires VIDEO_SAMPLE with at least 180 frames, Metal and FFmpeg"]
fn p80_agent_mcp_stdio_propose_preview_apply_and_export_round_trip() -> Result<()> {
    let source = PathBuf::from(std::env::var_os("VIDEO_SAMPLE").context("Set VIDEO_SAMPLE")?);
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let rvt = root.join("demo.rvt");
    let music = root.join("music.wav");
    write_sine_wav(&music, 6, 440.0, 0.7)?;

    let initial = Project::demo(&source, 1, 150, false)?;
    initial.save(&rvt, false)?;
    let original_bytes = std::fs::read(&rvt)?;

    let mut mcp = McpClient::spawn()?;
    let init = mcp.call(
        "initialize",
        json!({ "protocolVersion": "2025-03-26", "clientInfo": { "name": "test" } }),
    )?;
    assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
    mcp.notify("notifications/initialized")?;

    let list = mcp.call("tools/list", json!({}))?;
    assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 7);

    // 1. Inspect project to get revision and clip ID.
    let inspected = mcp.tool("inspect_project", json!({ "projectPath": rvt }))?;
    assert!(inspected.get("isError").is_none(), "{inspected}");
    let rev = inspected["structuredContent"]["revision"]
        .as_str()
        .unwrap()
        .to_string();
    let clip_id = inspected["structuredContent"]["tracks"][0]["clips"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(clip_id, "c1");

    // 2. Propose batch edits: trim + addMusic + duckMusic + Unicode addCaption,
    //    with preview .rvt, thumbnail PNG, and listening WAV sample.
    let patch = json!({
        "baseRevision": rev,
        "assets": { "bed": music },
        "operations": [
            { "op": "trim", "clipId": "c1", "skip": 15, "length": 120 },
            { "op": "setClipRange", "clipId": "c1", "at": 0, "source": 15, "length": 120 },
            { "op": "addMusic", "id": "bgm", "assetId": "bed", "fit": "trimToProject", "gain": 0.4 },
            { "op": "duckMusic", "clipId": "bgm", "reductionDb": 10.0 },
            { "op": "addCaption", "id": "intro", "at": 10, "length": 60, "text": "Xin chào từ MCP 🐝" }
        ]
    });
    let proposal_rvt = root.join("proposal.rvt");
    let preview_dir = root.join("previews");
    std::fs::create_dir_all(&preview_dir)?;
    let proposed = mcp.tool(
        "propose_edits",
        json!({
            "projectPath": rvt,
            "patch": patch,
            "previewProjectPath": proposal_rvt,
            "previewDir": preview_dir,
            "previewFrames": [{ "frame": 25, "maxEdge": 540 }],
            "previewAudio": { "startFrame": 0, "endFrame": 90 }
        }),
    )?;
    assert!(proposed.get("isError").is_none(), "{proposed}");
    let ps = &proposed["structuredContent"];
    assert_eq!(ps["applied"], 5);
    assert!(proposal_rvt.is_file());
    let thumb_path = PathBuf::from(ps["thumbnails"][0]["path"].as_str().unwrap());
    let audio_path = PathBuf::from(ps["audioSample"]["path"].as_str().unwrap());
    assert!(thumb_path.is_file());
    assert!(audio_path.is_file());
    assert_eq!(ps["audioSample"]["stereoFrames"], 3 * EXPORT_RATE as usize);
    // Original project must remain completely untouched after propose_edits.
    assert_eq!(std::fs::read(&rvt)?, original_bytes);

    // 3. Render isolated clip thumbnail and read projected transcript on proposal.rvt.
    let clip_thumb = root.join("clip-thumb.png");
    let thumb = mcp.tool(
        "render_thumbnail",
        json!({
            "projectPath": proposal_rvt,
            "clipId": "c1",
            "offsetFrames": 25,
            "maxEdge": 360,
            "isolated": true,
            "outputPath": clip_thumb
        }),
    )?;
    assert!(thumb.get("isError").is_none(), "{thumb}");
    assert!(clip_thumb.is_file());

    let transcript = mcp.tool(
        "read_transcript",
        json!({ "projectPath": proposal_rvt, "clipId": "c1" }),
    )?;
    assert!(transcript.get("isError").is_none(), "{transcript}");
    let cue = &transcript["structuredContent"]["captions"][0];
    assert_eq!(cue["text"], "Xin chào từ MCP 🐝");
    assert_eq!(cue["clipSourceStart"], 25);
    assert_eq!(cue["clipSourceEnd"], 85);

    // 4. Verify the patch JSON deserializes cleanly through Patch::load_file.
    let patch_file = root.join("proposal.json");
    std::fs::write(&patch_file, serde_json::to_string_pretty(&patch)?)?;
    let loaded_patch = Patch::load_file(&patch_file)?;
    assert_eq!(loaded_patch.operations.len(), 5);

    // 5. Apply edits with default non-clobbering destination (<stem>-edited.rvt).
    let applied = mcp.tool("apply_edits", json!({ "projectPath": rvt, "patch": patch }))?;
    assert!(applied.get("isError").is_none(), "{applied}");
    let edited_rvt = PathBuf::from(applied["structuredContent"]["outputPath"].as_str().unwrap());
    assert_eq!(edited_rvt.file_name().unwrap(), "demo-edited.rvt");
    assert!(edited_rvt.is_file());
    assert_eq!(std::fs::read(&rvt)?, original_bytes);

    // 6. Export MP4 over MCP stdio without polluting stdout JSON-RPC framing.
    let out_mp4 = root.join("mcp-export.mp4");
    let exported = mcp.tool(
        "export_mp4",
        json!({ "projectPath": edited_rvt, "outputPath": out_mp4 }),
    )?;
    assert!(exported.get("isError").is_none(), "{exported}");
    assert!(out_mp4.is_file());
    assert_eq!(Decoder::open(&out_mp4)?.info().frames, 120);

    // 7. Mutate original .rvt and verify stale revision rejection.
    let mut diverged = Project::open(&rvt)?;
    diverged.hide_captions = true;
    diverged.save(&rvt, true)?;
    let stale = mcp.tool("apply_edits", json!({ "projectPath": rvt, "patch": patch }))?;
    assert_eq!(stale["isError"], true);
    assert!(
        stale["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Revision mismatch")
    );

    mcp.shutdown()?;
    Ok(())
}
