//! Integration tests for P8.3 caption-driven and silence-stripping ripple cuts
//! across CLI, transactional agent patches, and the local MCP stdio server.
use anyhow::{Result, ensure};
use rust_video_engine::{
    audio::EXPORT_RATE,
    dialogue::read_stereo_wav_48k,
    timeline::{Caption, Project},
};
use serde_json::{Value, json};
use std::{fs, path::Path, process::Command};

mod support;
use support::McpClient;

fn write_burst_wav(path: &Path, bursts_sec: &[(f64, f64)], total_sec: f64) -> Result<()> {
    let rate = EXPORT_RATE;
    let frames = (total_sec * f64::from(rate)).round() as usize;
    let data_bytes = (frames * 4) as u32;
    let mut buf = Vec::with_capacity(44 + data_bytes as usize);
    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    buf.extend_from_slice(b"WAVEfmt ");
    buf.extend_from_slice(&16u32.to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes());
    buf.extend_from_slice(&2u16.to_le_bytes());
    buf.extend_from_slice(&rate.to_le_bytes());
    buf.extend_from_slice(&(rate * 4).to_le_bytes());
    buf.extend_from_slice(&4u16.to_le_bytes());
    buf.extend_from_slice(&16u16.to_le_bytes());
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&data_bytes.to_le_bytes());
    for i in 0..frames {
        let t = i as f64 / f64::from(rate);
        let active = bursts_sec.iter().any(|&(a, b)| t >= a && t < b);
        let s = if active {
            (2.0 * std::f64::consts::PI * 260.0 * t).sin() * 0.45
        } else {
            0.0
        };
        let q = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        buf.extend_from_slice(&q.to_le_bytes());
        buf.extend_from_slice(&q.to_le_bytes());
    }
    fs::write(path, buf)?;
    Ok(())
}

#[test]
fn p83_cli_agent_and_mcp_caption_and_silence_cuts() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let voice_wav = dir.path().join("voice.wav");
    let music_wav = dir.path().join("music.wav");
    let continuous_wav = dir.path().join("continuous.wav");
    let rvt_path = dir.path().join("cut-test.rvt");
    let orig_sample = dir.path().join("cut-a.wav");
    let preview_sample = dir.path().join("cut-b.wav");
    let leaked_orig = dir.path().join("leaked-a.wav");
    let leaked_prev = dir.path().join("leaked-b.wav");

    // 6s dialogue: speech [0.5, 2.0) and [3.5, 5.5), pauses [0, 0.5), [2.0, 3.5), [5.5, 6.0).
    write_burst_wav(&voice_wav, &[(0.5, 2.0), (3.5, 5.5)], 6.0)?;
    // Continuous music bed for the full 6s.
    write_burst_wav(&music_wav, &[(0.0, 6.0)], 6.0)?;
    // Continuous speech with no pauses.
    write_burst_wav(&continuous_wav, &[(0.0, 4.0)], 4.0)?;

    let p: Project = serde_json::from_str(&format!(
        r#"{{
            "version": 1,
            "size": [640, 360],
            "rate": [30, 1],
            "tracks": [
                [{{
                    "path": "{}",
                    "at": 0, "source": 0, "length": 180,
                    "gain": 1.0, "opacity": 0.0, "rect": [0, 0, 1, 1],
                    "audio_only": true, "dialogue": true
                }}],
                [{{
                    "path": "{}",
                    "at": 0, "source": 0, "length": 180,
                    "gain": 0.3, "opacity": 0.0, "rect": [0, 0, 1, 1],
                    "audio_only": true
                }}]
            ],
            "captions": [
                {{ "at": 15, "length": 45, "text": "Intro" }},
                {{ "at": 60, "length": 30, "text": "Filler line" }},
                {{ "at": 105, "length": 60, "text": "Main point" }}
            ]
        }}"#,
        voice_wav.canonicalize()?.display(),
        music_wav.canonicalize()?.display(),
    ))?;
    let mut ducked = p.clone();
    ducked.duck_clip(1, 0, 10.0)?;
    ducked.save(&rvt_path, false)?;
    let initial_bytes = fs::read(&rvt_path)?;

    let bin = env!("CARGO_BIN_EXE_rust-video-engine");

    // 1. CLI caption-cut --dry-run leaves file untouched and reports 30 frames removed.
    let dry = Command::new(bin)
        .args([
            "timeline",
            "caption-cut",
            rvt_path.to_str().unwrap(),
            "--index",
            "2",
            "--dry-run",
        ])
        .output()?;
    ensure!(
        dry.status.success(),
        "caption-cut --dry-run failed: {}",
        String::from_utf8_lossy(&dry.stderr)
    );
    let dry_json: Value = serde_json::from_slice(&dry.stdout)?;
    assert_eq!(dry_json["framesBefore"], 180);
    assert_eq!(dry_json["framesAfter"], 150);
    assert_eq!(dry_json["framesRemoved"], 30);
    assert_eq!(dry_json["captionsRemoved"], 1);
    assert_eq!(fs::read(&rvt_path)?, initial_bytes);

    // 2. CLI strip-silence --dry-run detects 3 pauses while leaving file untouched.
    let sil_dry = Command::new(bin)
        .args([
            "timeline",
            "strip-silence",
            rvt_path.to_str().unwrap(),
            "0.45",
            "0.12",
            "auto",
            "--dry-run",
        ])
        .output()?;
    ensure!(
        sil_dry.status.success(),
        "strip-silence --dry-run failed: {}",
        String::from_utf8_lossy(&sil_dry.stderr)
    );
    let sil_json: Value = serde_json::from_slice(&sil_dry.stdout)?;
    assert_eq!(sil_json["ranges"].as_array().unwrap().len(), 3);
    assert_eq!(fs::read(&rvt_path)?, initial_bytes);

    // 3. MCP cut_segments (10th tool): dry-run with A/B listening WAVs, stale revision, autosave guard, and commit.
    let mut mcp = McpClient::spawn_with_env(&[])?;
    let list = mcp.call("tools/list", json!({}))?;
    assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 10);
    assert!(
        list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "cut_segments")
    );
    mcp.notify("notifications/initialized")?;

    let inspected = mcp.tool("inspect_project", json!({ "projectPath": rvt_path }))?;
    let rev = inspected["structuredContent"]["revision"]
        .as_str()
        .unwrap()
        .to_owned();

    // Dry-run caption cut + preview WAVs.
    let preview = mcp.tool(
        "cut_segments",
        json!({
            "projectPath": rvt_path,
            "captionIds": ["cap2"],
            "previewLeadSec": 1.0,
            "outputOriginalWavPath": orig_sample,
            "outputPreviewWavPath": preview_sample,
        }),
    )?;
    assert!(preview.get("isError").is_none(), "{preview}");
    assert_eq!(preview["structuredContent"]["appliedToDisk"], false);
    assert_eq!(preview["structuredContent"]["noCuts"], false);
    assert_eq!(preview["structuredContent"]["framesRemoved"], 30);
    assert_eq!(fs::read(&rvt_path)?, initial_bytes);
    assert!(read_stereo_wav_48k(&orig_sample)?.len() >= EXPORT_RATE as usize);
    assert!(read_stereo_wav_48k(&preview_sample)?.len() >= EXPORT_RATE as usize);

    // Stale revision rejects before creating WAVs.
    let stale = mcp.tool(
        "cut_segments",
        json!({
            "projectPath": rvt_path,
            "captionIds": ["cap2"],
            "inPlace": true,
            "baseRevision": "rev_stale",
            "outputOriginalWavPath": leaked_orig,
            "outputPreviewWavPath": leaked_prev,
        }),
    )?;
    assert_eq!(stale["isError"], true);
    assert!(!leaked_orig.exists());
    assert!(!leaked_prev.exists());

    // Pending autosave blocks in-place cut_segments.
    let mut dirty = ducked.clone();
    dirty.hide_captions = true;
    Project::write_autosave(&rvt_path, &ducked, &dirty, 0, 0)?;
    let blocked = mcp.tool(
        "cut_segments",
        json!({
            "projectPath": rvt_path,
            "captionIds": ["cap2"],
            "inPlace": true,
            "outputOriginalWavPath": leaked_orig,
        }),
    )?;
    assert_eq!(blocked["isError"], true);
    assert!(!leaked_orig.exists());
    Project::remove_autosave(&rvt_path)?;

    // 4. Transactional Agent Patch chaining: addCaption -> cutCaption -> editCaption on surviving ID -> stripSilence -> duckMusic.
    let agent_out = dir.path().join("agent-cut.rvt");
    let applied = mcp.tool(
        "apply_edits",
        json!({
            "projectPath": rvt_path,
            "outputPath": agent_out,
            "patch": {
                "baseRevision": rev,
                "operations": [
                    {
                        "op": "cutCaption",
                        "captionId": "cap2"
                    },
                    {
                        "op": "editCaption",
                        "captionId": "cap3",
                        "text": "Edited surviving point"
                    },
                    {
                        "op": "stripSilence",
                        "minSilenceSec": 0.45,
                        "paddingSec": 0.12
                    }
                ]
            }
        }),
    )?;
    assert!(applied.get("isError").is_none(), "{applied}");
    let out_proj = Project::open(&agent_out)?;
    assert!(out_proj.info().frames < 150);
    // Music track stayed 1 continuous clip trimmed to the new timeline end and re-ducked.
    assert_eq!(out_proj.tracks[1].len(), 1);
    assert_eq!(out_proj.tracks[1][0].length, out_proj.info().frames);
    assert!(out_proj.tracks[1][0].is_ducked());
    assert_eq!(out_proj.captions.len(), 2);
    assert_eq!(out_proj.captions[1].text, "Edited surviving point");

    // 5. Continuous audio with no pauses yields noCuts=true and leaves files untouched.
    let no_pause_rvt = dir.path().join("no-pause.rvt");
    let np: Project = serde_json::from_str(&format!(
        r#"{{
            "version": 1, "size": [640, 360], "rate": [30, 1],
            "tracks": [[{{
                "path": "{}",
                "at": 0, "source": 0, "length": 120,
                "gain": 1.0, "opacity": 0.0, "rect": [0, 0, 1, 1],
                "audio_only": true, "dialogue": true
            }}]]
        }}"#,
        continuous_wav.canonicalize()?.display()
    ))?;
    np.save(&no_pause_rvt, false)?;
    let np_bytes = fs::read(&no_pause_rvt)?;
    let no_cuts = mcp.tool(
        "cut_segments",
        json!({
            "projectPath": no_pause_rvt,
            "stripSilence": true,
            "inPlace": true,
        }),
    )?;
    assert!(no_cuts.get("isError").is_none(), "{no_cuts}");
    assert_eq!(no_cuts["structuredContent"]["noCuts"], true);
    assert_eq!(no_cuts["structuredContent"]["appliedToDisk"], false);
    assert_eq!(fs::read(&no_pause_rvt)?, np_bytes);

    // 6. CLI cut-range + caption-cut frame commit cleanly.
    let cut_range = Command::new(bin)
        .args([
            "timeline",
            "cut-range",
            rvt_path.to_str().unwrap(),
            "60",
            "90",
        ])
        .output()?;
    ensure!(
        cut_range.status.success(),
        "cut-range failed: {}",
        String::from_utf8_lossy(&cut_range.stderr)
    );
    let after_cli = Project::open(&rvt_path)?;
    assert_eq!(after_cli.info().frames, 150);
    assert_eq!(after_cli.captions.len(), 2);
    assert_eq!(
        after_cli.captions[1],
        Caption {
            at: 75,
            length: 60,
            text: "Main point".into()
        }
    );

    mcp.shutdown()?;
    Ok(())
}
