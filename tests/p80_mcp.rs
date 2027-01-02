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
            { "op": "addCaption", "id": "intro", "at": 10, "length": 60, "text": "Hello from MCP 🐝" }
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
    assert_eq!(cue["text"], "Hello from MCP 🐝");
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

fn short_project(root: &Path) -> Result<(PathBuf, Project)> {
    let tone = root.join("tone.wav");
    write_sine_wav(&tone, 4, 440.0, 0.2)?;
    let path = root.join("cut.rvt");
    let project: Project = serde_json::from_value(json!({
        "version":1,"size":[640,360],"rate":[30,1],
        "tracks":[[{"path":tone,"at":0,"source":0,"length":60,"gain":1.0,
        "opacity":0.0,"rect":[0,0,1,1],"audio_only":true}]]
    }))?;
    project.save(&path, false)?;
    Ok((path, project))
}

#[test]
fn in_place_writers_preserve_unrecovered_edits() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (path, base) = short_project(&dir.path().canonicalize()?)?;
    let mut changed = base.clone();
    changed.tracks[0][0].muted = true;
    Project::write_autosave(&path, &base, &changed, 0, 20)?;
    let original = std::fs::read(&path)?;
    let recovery = std::fs::read(Project::autosave_path(&path))?;
    let mut client = McpClient::spawn()?;
    let reply = client.tool("apply_edits",json!({"projectPath":path,"inPlace":true,
        "patch":{"baseRevision":base.revision(),"operations":[{"op":"setLevels","clipId":"c1","gain":0.4}]}}))?;
    assert_eq!(reply["isError"], true);
    client.shutdown()?;
    let cli = Command::new(env!("CARGO_BIN_EXE_rust-video-engine"))
        .args(["timeline", "mute"])
        .arg(&path)
        .args(["1", "0"])
        .output()?;
    assert!(!cli.status.success());
    assert_eq!(std::fs::read(&path)?, original);
    assert_eq!(std::fs::read(Project::autosave_path(&path))?, recovery);
    Project::recover(&path)?;
    assert_eq!(Project::open(&path)?, changed);
    assert!(!Project::autosave_path(&path).exists());
    Ok(())
}

#[test]
fn concurrent_mcp_updates_require_a_fresh_revision() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (path, base) = short_project(&dir.path().canonicalize()?)?;
    let gate = std::sync::Arc::new(std::sync::Barrier::new(2));
    let mut jobs = Vec::new();
    for gain in [0.25, 0.75] {
        let mut client = McpClient::spawn()?;
        let gate = gate.clone();
        let ops = vec![json!({"op":"setLevels","clipId":"c1","gain":gain}); 128];
        let args = json!({"projectPath":path,"inPlace":true,"patch":{"baseRevision":base.revision(),"operations":ops}});
        jobs.push(std::thread::spawn(move || -> Result<Value> {
            gate.wait();
            let response = client.tool("apply_edits", args)?;
            client.shutdown()?;
            Ok(response)
        }));
    }
    let results = jobs
        .into_iter()
        .map(|j| j.join().unwrap())
        .collect::<Result<Vec<_>>>()?;
    let successes: Vec<_> = results.iter().filter(|r| r["isError"] != true).collect();
    assert_eq!(successes.len(), 1);
    assert_eq!(
        successes[0]["structuredContent"]["newRevision"],
        Project::open(&path)?.revision()
    );
    assert!(results.iter().any(|r| {
        r["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Revision mismatch")
    }));
    Ok(())
}

#[test]
fn source_fit_and_failed_preview_are_independent_of_project_length() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let (path, base) = short_project(&root)?;
    let mut client = McpClient::spawn()?;
    let preview = root.join("preview.rvt");
    let patch = json!({"baseRevision":base.revision(),"operations":[{"op":"addMusic","assetId":"a1","fit":"source"}]});
    let mut args = json!({"projectPath":path,"patch":patch,"previewProjectPath":preview,
        "previewAudio":{"startFrame":0,"endFrame":121}});
    assert_eq!(client.tool("propose_edits", args.clone())?["isError"], true);
    assert!(!preview.exists());
    args["previewAudio"]["endFrame"] = json!(120);
    let result = client.tool("propose_edits", args)?;
    assert_ne!(result["isError"], true, "{result}");
    assert_eq!(Project::open(&preview)?.tracks[1][0].length, 120);
    client.shutdown()
}

#[test]
fn relink_persists_each_replacement_but_export_requires_every_file() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let (path, mut p) = short_project(&root)?;
    let mut other = p.tracks[0][0].clone();
    p.tracks[0][0].path = "first.wav".into();
    other.path = "second.wav".into();
    other.at = 60;
    p.tracks[0].push(other);
    std::fs::write(&path, serde_json::to_vec(&p)?)?;
    for (name, remaining) in [("first.wav", 1), ("second.wav", 0)] {
        let result = Command::new(env!("CARGO_BIN_EXE_rust-video-engine"))
            .args(["timeline", "relink"])
            .arg(&path)
            .arg(name)
            .arg(root.join("tone.wav"))
            .output()?;
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(
            Project::open_allowing_missing(&path)?.missing_media().len(),
            remaining
        );
        assert_eq!(Project::open(&path).is_err(), remaining > 0);
    }
    Ok(())
}

#[test]
fn mcp_and_file_patch_limits_match() -> Result<()> {
    use rust_video_engine::timeline::agent::MAX_PATCH_BYTES;
    let dir = tempfile::tempdir()?;
    let (path, base) = short_project(&dir.path().canonicalize()?)?;
    let mut client = McpClient::spawn()?;
    let file = dir.path().join("patch.json");
    let mut patch = json!({"baseRevision":base.revision(),"assets":{"unused":""},"operations":[{"op":"setMute","clipId":"c1"}]});
    let padding = MAX_PATCH_BYTES as usize - serde_json::to_vec(&patch)?.len();
    for extra in [0, 1] {
        patch["assets"]["unused"] = json!("a".repeat(padding + extra));
        std::fs::write(&file, serde_json::to_vec(&patch)?)?;
        assert_eq!(Patch::load_file(&file).is_err(), extra == 1);
        for name in ["propose_edits", "apply_edits"] {
            let reply = client.tool(name, json!({"projectPath":path,"patch":patch}))?;
            assert_eq!(reply["isError"] == true, extra == 1, "{name}");
        }
    }
    client.shutdown()
}

#[test]
#[ignore = "requires VIDEO_SAMPLE and FFmpeg"]
fn ducking_uses_captions_only_when_audio_is_absent() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let (_, tone) = short_project(&root)?;
    let video = root.join("silent.mp4");
    let result = Command::new("ffmpeg")
        .args(["-nostdin", "-loglevel", "error", "-i"])
        .arg(std::env::var_os("VIDEO_SAMPLE").unwrap())
        .args(["-map", "0:v:0", "-an", "-c:v", "copy", "-frames:v", "70"])
        .arg(&video)
        .status()?;
    ensure!(result.success());
    let mut p = Project::demo(&video, 1, 60, false)?;
    p.tracks.push(tone.tracks[0].clone());
    p.add_caption(15, 20, "Speech")?;
    assert!(p.duck_clip(1, 0, 10.0)? > 0);
    let silence = root.join("silence.wav");
    write_sine_wav(&silence, 2, 440.0, 0.0)?;
    p.tracks[0][0].path = silence;
    p.tracks[0][0].audio_only = true;
    assert!(p.duck_clip(1, 0, 10.0).is_err());
    Ok(())
}

#[test]
fn stale_editor_cannot_overwrite_or_discard_other_edits() -> Result<()> {
    use rust_video_engine::timeline::ProjectFile;
    let dir = tempfile::tempdir()?;
    let (path, base) = short_project(&dir.path().canonicalize()?)?;
    let mut first = ProjectFile::new(&path, &base)?;
    let mut second = ProjectFile::new(&path, &base)?;
    let mut changed = base.clone();
    changed.tracks[0][0].gain = 0.25;
    first.autosave(&base, &changed, 0, 10)?;
    assert!(second.save(&base).is_err());
    assert!(second.autosave(&base, &base, 0, 0).is_err());
    assert_eq!(second.recovery(&base)?.unwrap().project, changed);
    changed.tracks[0][0].gain = 0.5;
    first.autosave(&base, &changed, 0, 20)?;
    assert!(second.discard().is_err());
    assert_eq!(
        Project::load_autosave(&path, &base)?.unwrap().project,
        changed
    );
    first.save(&changed)?;
    assert!(second.save(&base).is_err());
    assert_eq!(Project::open(&path)?, changed);
    Ok(())
}

#[test]
#[ignore = "requires VIDEO_SAMPLE with audio, at least 90 frames and Metal"]
fn mixed_batch_preserves_ids_and_cleans_up_a_failed_thumbnail_set() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let source = PathBuf::from(std::env::var_os("VIDEO_SAMPLE").unwrap()).canonicalize()?;
    let base = Project::demo(&source, 1, 90, false)?;
    let path = root.join("base.rvt");
    base.save(&path, false)?;
    let preview = root.join("preview.rvt");
    let tone = root.join("tone.wav");
    write_sine_wav(&tone, 3, 440.0, 0.2)?;
    let captions = root.join("sample.srt");
    std::fs::write(&captions, "1\n00:00:00,100 --> 00:00:01,000\nExample\n")?;
    let patch = json!({
        "baseRevision":base.revision(),
        "assets":{"tone":tone},
        "operations":[
            {"op":"split","clipId":"c1","at":30,"rightId":"right"},
            {"op":"join","clipId":"c1"},
            {"op":"trim","clipId":"c1","skip":0,"length":60},
            {"op":"addClip","id":"extra","assetId":"a1","track":1,"at":"end","source":60,"length":15},
            {"op":"moveClip","clipId":"extra","track":1,"at":75},
            {"op":"setClipRange","clipId":"extra","at":60,"source":60,"length":30},
            {"op":"split","clipId":"extra","at":75,"rightId":"tail"},
            {"op":"rippleDelete","clipId":"extra"},
            {"op":"setLevels","clipId":"tail","gain":0.35},
            {"op":"setMute","clipId":"tail","muted":true},
            {"op":"setRect","clipId":"tail","rect":[0,0,0.5,0.5]},
            {"op":"arrangeGrid"},
            {"op":"rotate","clipId":"tail"},
            {"op":"detachAudio","clipId":"c1","audioId":"voice"},
            {"op":"replaceAudio","clipId":"voice","assetId":"tone"},
            {"op":"setEnvelopePoint","clipId":"voice","at":10,"gain":0.1},
            {"op":"unduckMusic","clipId":"voice"},
            {"op":"remove","clipId":"voice"},
            {"op":"importSrt","path":captions},
            {"op":"clearCaptions"},
            {"op":"addCaption","id":"title","at":0,"length":12,"text":"Title"},
            {"op":"editCaption","captionId":"title","text":"Updated"},
            {"op":"retimeCaption","captionId":"title","at":4,"length":10},
            {"op":"addCaption","id":"unused","at":0,"length":3,"text":"Unused"},
            {"op":"removeCaption","captionId":"unused"},
            {"op":"setCaptionsVisible","visible":false},
            {"op":"relinkMedia","target":source,"replacementPath":source}
        ]
    });
    let mut client = McpClient::spawn()?;
    let mut args = json!({"projectPath":path,"patch":patch,"previewProjectPath":preview,
        "previewFrames":[{"clipId":"tail","maxEdge":180},{"frame":75}]});
    let failed = client.tool("propose_edits", args.clone())?;
    assert_eq!(failed["isError"], true);
    assert!(
        failed["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Frame 75 outside"),
        "{failed}"
    );
    assert!(!preview.exists());
    assert_eq!(std::fs::read_dir(&root)?.count(), 3);
    args["previewFrames"][1] = json!({"frame":74,"maxEdge":180});
    let retry = client.tool("propose_edits", args)?;
    assert_ne!(retry["isError"], true, "{retry}");
    let saved = Project::open(&preview)?;
    assert_eq!(saved.tracks[0].len(), 2);
    let tail = &saved.tracks[0][1];
    assert_eq!(
        (tail.at, tail.source, tail.length, tail.turn),
        (60, 75, 15, 1)
    );
    assert!(tail.muted && tail.gain == 0.35);
    assert!(saved.hide_captions);
    assert_eq!(saved.captions[0].text, "Updated");
    assert_eq!(saved.captions[0].at, 4);
    assert_eq!(Project::open(&path)?, base);
    client.shutdown()
}
