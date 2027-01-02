//! Integration tests for local ONNX dialogue isolation across CLI,
//! transactional agent patches, MCP stdio server, and real Bandit v2 inference.
use anyhow::{Context, Result, ensure};
use rust_video_engine::{audio::EXPORT_RATE, dialogue::read_stereo_wav_48k, timeline::Project};
use serde_json::{Value, json};
use std::{fs, path::PathBuf, process::Command};

mod support;
use support::{McpClient, write_sine_wav};

fn mock_dialogue_bin(bin: &std::path::Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::write(
        bin,
        r#"#!/bin/sh
IN=""
OUT=""
while [ "$#" -gt 0 ]; do
    case "$1" in
        --input) IN="$2"; shift 2 ;;
        --output) OUT="$2"; shift 2 ;;
        *) shift ;;
    esac
done
[ -n "$IN" ] && [ -n "$OUT" ] || exit 2
echo "PROGRESS 50" >&2
cp "$IN" "$OUT"
echo "PROGRESS 100" >&2
exit 0
"#,
    )?;
    fs::set_permissions(bin, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

fn mock_whisper_bin(bin: &std::path::Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::write(
        bin,
        r#"#!/bin/sh
while [ "$#" -gt 1 ]; do
    if [ "$1" = "-of" ]; then
        cat > "$2.json" <<'JSON'
{
  "result": { "language": "en" },
  "transcription": [
    { "offsets": { "from": 0, "to": 1800 }, "text": "Isolated voice line" }
  ]
}
JSON
        exit 0
    fi
    shift
done
exit 1
"#,
    )?;
    fs::set_permissions(bin, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

#[test]
fn p82_mock_dialogue_cli_agent_mcp_and_rollback() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let cache_dir = dir.path().join("dialogue-cache");
    let whisper_cache = dir.path().join("whisper-cache");
    let mock_dialogue = dir.path().join("mock-dialogue.sh");
    let mock_whisper = dir.path().join("mock-whisper.sh");
    let onnx_path = dir.path().join("dummy-bandit.onnx");
    let whisper_model = dir.path().join("dummy-whisper.bin");
    let voice_wav = dir.path().join("voice.wav");
    let music_wav = dir.path().join("music.wav");
    let rvt_path = dir.path().join("demo.rvt");
    let preview_orig = dir.path().join("preview-a.wav");
    let preview_iso = dir.path().join("preview-b.wav");
    let cli_preview = dir.path().join("cli-preview.wav");
    let rollback_wav = dir.path().join("should-rollback.wav");

    mock_dialogue_bin(&mock_dialogue)?;
    mock_whisper_bin(&mock_whisper)?;
    let mut dummy_onnx = vec![0x08u8, 0x07u8];
    dummy_onnx.resize(64, 0);
    fs::write(&onnx_path, dummy_onnx)?;
    let mut dummy_whisper = b"lmgg".to_vec();
    dummy_whisper.resize(2048, 0);
    fs::write(&whisper_model, dummy_whisper)?;

    write_sine_wav(&voice_wav, 4, 220.0, 0.4)?;
    write_sine_wav(&music_wav, 4, 440.0, 0.25)?;

    let p: Project = serde_json::from_str(&format!(
        r#"{{
            "version": 1,
            "size": [640, 360],
            "rate": [30, 1],
            "tracks": [[{{
                "path": "{}",
                "at": 0, "source": 0, "length": 120,
                "gain": 1.0, "opacity": 0.0, "rect": [0, 0, 1, 1],
                "audio_only": true
            }}]]
        }}"#,
        voice_wav.canonicalize()?.display()
    ))?;
    p.save(&rvt_path, false)?;
    let saved_before = fs::read(&rvt_path)?;

    // 1. CLI isolate-preview leaves project file untouched and writes exact 2s WAV.
    let cli = Command::new(env!("CARGO_BIN_EXE_rust-video-engine"))
        .env("RVE_DIALOGUE_BIN", &mock_dialogue)
        .env("RVE_DIALOGUE_CACHE_DIR", &cache_dir)
        .args([
            "timeline",
            "isolate-preview",
            rvt_path.to_str().unwrap(),
            "1",
            "30",
            cli_preview.to_str().unwrap(),
            "2",
            onnx_path.to_str().unwrap(),
        ])
        .output()?;
    ensure!(
        cli.status.success(),
        "isolate-preview failed: {}",
        String::from_utf8_lossy(&cli.stderr)
    );
    assert_eq!(fs::read(&rvt_path)?, saved_before);
    assert_eq!(
        read_stereo_wav_48k(&cli_preview)?.len(),
        2 * EXPORT_RATE as usize
    );

    // 2. MCP stdio: list 9 tools, run 2s A/B preview, apply full clip, and test stale rollback.
    let mut mcp = McpClient::spawn_with_env(&[
        ("RVE_DIALOGUE_BIN", &mock_dialogue),
        ("RVE_DIALOGUE_CACHE_DIR", &cache_dir),
        ("RVE_WHISPER_BIN", &mock_whisper),
        ("RVE_WHISPER_CACHE_DIR", &whisper_cache),
    ])?;
    let list = mcp.call("tools/list", json!({}))?;
    assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 10);
    mcp.notify("notifications/initialized")?;

    let inspected = mcp.tool("inspect_project", json!({ "projectPath": rvt_path }))?;
    let rev = inspected["structuredContent"]["revision"]
        .as_str()
        .unwrap()
        .to_owned();

    let ab = mcp.tool(
        "isolate_dialogue",
        json!({
            "projectPath": rvt_path,
            "clipId": "c1",
            "model": onnx_path,
            "previewStartFrame": 30,
            "previewSeconds": 2.0,
            "outputOriginalWavPath": preview_orig,
            "outputWavPath": preview_iso,
        }),
    )?;
    assert!(ab.get("isError").is_none(), "{ab}");
    assert_eq!(ab["structuredContent"]["preview"], true);
    assert_eq!(ab["structuredContent"]["appliedToDisk"], false);
    assert_eq!(ab["structuredContent"]["cacheHit"], true);
    assert_eq!(
        read_stereo_wav_48k(&preview_orig)?.len(),
        2 * EXPORT_RATE as usize
    );
    assert_eq!(
        read_stereo_wav_48k(&preview_iso)?.len(),
        2 * EXPORT_RATE as usize
    );

    // Stale revision rejects before writing rollback_wav.
    let stale = mcp.tool(
        "isolate_dialogue",
        json!({
            "projectPath": rvt_path,
            "clipId": "c1",
            "model": onnx_path,
            "inPlace": true,
            "baseRevision": "rev_stale",
            "outputWavPath": rollback_wav,
        }),
    )?;
    assert_eq!(stale["isError"], true);
    assert!(!rollback_wav.exists());

    // 3. Full 4-step Agent batch patch: isolateDialogue -> addMusic -> duckMusic -> transcribeCaptions.
    let patched_rvt = dir.path().join("agent-out.rvt");
    let applied = mcp.tool(
        "apply_edits",
        json!({
            "projectPath": rvt_path,
            "outputPath": patched_rvt,
            "patch": {
                "baseRevision": rev,
                "assets": { "bgm": music_wav },
                "operations": [
                    {
                        "op": "isolateDialogue",
                        "clipId": "c1",
                        "audioId": "dialogue1",
                        "model": onnx_path
                    },
                    {
                        "op": "addMusic",
                        "id": "music1",
                        "assetId": "bgm",
                        "fit": "trimToProject",
                        "gain": 0.3
                    },
                    {
                        "op": "duckMusic",
                        "clipId": "music1",
                        "reductionDb": 10.0
                    },
                    {
                        "op": "transcribeCaptions",
                        "clipId": "dialogue1",
                        "language": "en",
                        "model": whisper_model,
                        "vad": false
                    }
                ]
            }
        }),
    )?;
    assert!(applied.get("isError").is_none(), "{applied}");
    let out_proj = Project::open(&patched_rvt)?;
    assert!(out_proj.tracks[0][0].dialogue);
    assert!(out_proj.tracks[1][0].is_ducked());
    assert_eq!(out_proj.captions.len(), 1);
    assert_eq!(out_proj.captions[0].text, "Isolated voice line");

    // 4. Autosave guard blocks in-place isolate_dialogue before inference.
    let mut edited = p.clone();
    edited.tracks[0][0].muted = true;
    Project::write_autosave(&rvt_path, &p, &edited, 0, 0)?;
    let blocked = mcp.tool(
        "isolate_dialogue",
        json!({
            "projectPath": rvt_path,
            "clipId": "c1",
            "model": onnx_path,
            "inPlace": true,
        }),
    )?;
    assert_eq!(blocked["isError"], true);
    let err_text = blocked["content"][0]["text"].as_str().unwrap_or("");
    assert!(
        err_text.contains("autosave"),
        "unexpected error: {err_text}"
    );
    Project::remove_autosave(&rvt_path)?;

    // 5. CLI full apply updates .rvt in place cleanly.
    let cli_iso = Command::new(env!("CARGO_BIN_EXE_rust-video-engine"))
        .env("RVE_DIALOGUE_BIN", &mock_dialogue)
        .env("RVE_DIALOGUE_CACHE_DIR", &cache_dir)
        .args([
            "timeline",
            "isolate",
            rvt_path.to_str().unwrap(),
            "1",
            "0",
            onnx_path.to_str().unwrap(),
        ])
        .output()?;
    ensure!(
        cli_iso.status.success(),
        "cli isolate failed: {}",
        String::from_utf8_lossy(&cli_iso.stderr)
    );
    let updated = Project::open(&rvt_path)?;
    assert!(updated.tracks[0][0].dialogue);
    mcp.shutdown()?;
    Ok(())
}

#[test]
fn p82_regression_propose_rollback_sidecar_double_isolate_and_env() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let cache_dir = dir.path().join("dialogue-cache");
    let mock_dialogue = dir.path().join("mock-dialogue.sh");
    let onnx_path = dir.path().join("dummy-bandit.onnx");
    let voice_wav = dir.path().join("voice.wav");
    let rvt_path = dir.path().join("demo.rvt");
    let proposed_wav = dir.path().join("proposed.wav");
    let leaked_wav = dir.path().join("leaked.wav");
    let orig_rollback_wav = dir.path().join("orig-rollback.wav");
    let iso_rollback_wav = dir.path().join("iso-rollback.wav");

    mock_dialogue_bin(&mock_dialogue)?;
    let mut dummy_onnx = vec![0x08u8, 0x07u8];
    dummy_onnx.resize(64, 0);
    fs::write(&onnx_path, dummy_onnx)?;
    write_sine_wav(&voice_wav, 4, 220.0, 0.4)?;

    let p: Project = serde_json::from_str(&format!(
        r#"{{
            "version": 1,
            "size": [640, 360],
            "rate": [30, 1],
            "tracks": [[{{
                "path": "{}",
                "at": 0, "source": 0, "length": 120,
                "gain": 1.0, "opacity": 0.0, "rect": [0, 0, 1, 1],
                "audio_only": true
            }}]]
        }}"#,
        voice_wav.canonicalize()?.display()
    ))?;
    p.save(&rvt_path, false)?;
    let rev = p.revision();
    let bin = env!("CARGO_BIN_EXE_rust-video-engine");

    // 1. RVE_ORT_DYLIB and RVE_ORT_LIB overrides are honored by dialogue-models.
    let missing_lib = dir.path().join("does-not-exist.dylib");
    let env_dylib = Command::new(bin)
        .env("RVE_ORT_DYLIB", &missing_lib)
        .env_remove("RVE_ORT_LIB")
        .args(["timeline", "dialogue-models"])
        .output()?;
    ensure!(env_dylib.status.success());
    let env_json: Value = serde_json::from_slice(&env_dylib.stdout)?;
    assert!(env_json["ortLibrary"].is_null(), "{env_json}");

    let env_legacy = Command::new(bin)
        .env_remove("RVE_ORT_DYLIB")
        .env("RVE_ORT_LIB", &missing_lib)
        .args(["timeline", "dialogue-models"])
        .output()?;
    ensure!(env_legacy.status.success());
    let env_legacy_json: Value = serde_json::from_slice(&env_legacy.stdout)?;
    assert!(env_legacy_json["ortLibrary"].is_null(), "{env_legacy_json}");

    // 2. Dry-run propose leaves outputPath untouched so subsequent patch succeeds.
    let patch_ok = dir.path().join("patch-ok.json");
    fs::write(
        &patch_ok,
        serde_json::to_vec(&json!({
            "baseRevision": rev,
            "operations": [{
                "op": "isolateDialogue",
                "clipId": "c1",
                "model": onnx_path,
                "outputPath": proposed_wav
            }]
        }))?,
    )?;
    let prop = Command::new(bin)
        .env("RVE_DIALOGUE_BIN", &mock_dialogue)
        .env("RVE_DIALOGUE_CACHE_DIR", &cache_dir)
        .args([
            "timeline",
            "propose",
            rvt_path.to_str().unwrap(),
            patch_ok.to_str().unwrap(),
        ])
        .output()?;
    ensure!(
        prop.status.success(),
        "propose failed: {}",
        String::from_utf8_lossy(&prop.stderr)
    );
    assert!(
        !proposed_wav.exists(),
        "propose must not publish outputPath"
    );

    let applied_rvt = dir.path().join("applied.rvt");
    let apply = Command::new(bin)
        .env("RVE_DIALOGUE_BIN", &mock_dialogue)
        .env("RVE_DIALOGUE_CACHE_DIR", &cache_dir)
        .args([
            "timeline",
            "patch",
            rvt_path.to_str().unwrap(),
            patch_ok.to_str().unwrap(),
            applied_rvt.to_str().unwrap(),
        ])
        .output()?;
    ensure!(
        apply.status.success(),
        "patch after propose failed: {}",
        String::from_utf8_lossy(&apply.stderr)
    );
    assert!(proposed_wav.is_file());

    // 3. Failed 2-op batch leaves no leaked WAV on disk.
    let patch_fail = dir.path().join("patch-fail.json");
    fs::write(
        &patch_fail,
        serde_json::to_vec(&json!({
            "baseRevision": rev,
            "operations": [
                {
                    "op": "isolateDialogue",
                    "clipId": "c1",
                    "model": onnx_path,
                    "outputPath": leaked_wav
                },
                {
                    "op": "split",
                    "clipId": "c1",
                    "at": 0
                }
            ]
        }))?,
    )?;
    let fail = Command::new(bin)
        .env("RVE_DIALOGUE_BIN", &mock_dialogue)
        .env("RVE_DIALOGUE_CACHE_DIR", &cache_dir)
        .args([
            "timeline",
            "patch",
            rvt_path.to_str().unwrap(),
            patch_fail.to_str().unwrap(),
            dir.path().join("should-not-exist.rvt").to_str().unwrap(),
        ])
        .output()?;
    assert!(!fail.status.success());
    assert!(!leaked_wav.exists(), "failed batch must not leak WAV");

    // 4. MCP isolate_dialogue with pending autosave rejects before publishing either WAV.
    let mut edited = p.clone();
    edited.tracks[0][0].muted = true;
    Project::write_autosave(&rvt_path, &p, &edited, 0, 0)?;
    let mut mcp = McpClient::spawn_with_env(&[
        ("RVE_DIALOGUE_BIN", &mock_dialogue),
        ("RVE_DIALOGUE_CACHE_DIR", &cache_dir),
    ])?;
    let blocked = mcp.tool(
        "isolate_dialogue",
        json!({
            "projectPath": rvt_path,
            "clipId": "c1",
            "model": onnx_path,
            "inPlace": true,
            "outputOriginalWavPath": orig_rollback_wav,
            "outputWavPath": iso_rollback_wav
        }),
    )?;
    assert_eq!(blocked["isError"], true);
    assert!(!orig_rollback_wav.exists());
    assert!(!iso_rollback_wav.exists());
    Project::remove_autosave(&rvt_path)?;

    // 5. Default CLI isolate materializes a durable sidecar that survives clear-dialogue-cache,
    //    and a second isolate call on the same clip is rejected.
    let sidecar_rvt = dir.path().join("sidecar.rvt");
    p.save(&sidecar_rvt, false)?;
    let iso1 = Command::new(bin)
        .env("RVE_DIALOGUE_BIN", &mock_dialogue)
        .env("RVE_DIALOGUE_CACHE_DIR", &cache_dir)
        .args([
            "timeline",
            "isolate",
            sidecar_rvt.to_str().unwrap(),
            "1",
            "0",
            onnx_path.to_str().unwrap(),
        ])
        .output()?;
    ensure!(
        iso1.status.success(),
        "iso1 failed: {}",
        String::from_utf8_lossy(&iso1.stderr)
    );
    let sidecar_proj = Project::open(&sidecar_rvt)?;
    let sidecar_wav = &sidecar_proj.tracks[0][0].path;
    assert!(!sidecar_wav.starts_with(&cache_dir));
    assert!(
        sidecar_wav
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("sidecar-dialogue-"),
        "unexpected sidecar name: {}",
        sidecar_wav.display()
    );

    let cleared = Command::new(bin)
        .env("RVE_DIALOGUE_CACHE_DIR", &cache_dir)
        .args(["timeline", "clear-dialogue-cache"])
        .output()?;
    ensure!(cleared.status.success());
    let reopened = Project::open(&sidecar_rvt)?;
    assert!(reopened.missing_media().is_empty());

    // Double-isolation rejected on both CLI and MCP.
    let iso2 = Command::new(bin)
        .env("RVE_DIALOGUE_BIN", &mock_dialogue)
        .env("RVE_DIALOGUE_CACHE_DIR", &cache_dir)
        .args([
            "timeline",
            "isolate",
            sidecar_rvt.to_str().unwrap(),
            "1",
            "0",
            onnx_path.to_str().unwrap(),
        ])
        .output()?;
    assert!(!iso2.status.success());
    let mcp_iso2 = mcp.tool(
        "isolate_dialogue",
        json!({
            "projectPath": sidecar_rvt,
            "clipId": "c1",
            "model": onnx_path,
            "inPlace": true
        }),
    )?;
    assert_eq!(mcp_iso2["isError"], true);
    mcp.shutdown()?;

    // 6. Flexible CLI isolate optional argument forms: `isolate p.rvt out.wav` and `isolate p.rvt 1 0 out.wav`.
    let opt1_rvt = dir.path().join("opt1.rvt");
    let opt1_wav = dir.path().join("opt1.wav");
    p.save(&opt1_rvt, false)?;
    let opt1 = Command::new(bin)
        .env("RVE_DIALOGUE_BIN", &mock_dialogue)
        .env("RVE_DIALOGUE_CACHE_DIR", &cache_dir)
        .env("RVE_DIALOGUE_MODEL", &onnx_path)
        .args([
            "timeline",
            "isolate",
            opt1_rvt.to_str().unwrap(),
            opt1_wav.to_str().unwrap(),
        ])
        .output()?;
    ensure!(
        opt1.status.success(),
        "opt1 failed: {}",
        String::from_utf8_lossy(&opt1.stderr)
    );
    assert!(opt1_wav.is_file());

    let opt2_rvt = dir.path().join("opt2.rvt");
    let opt2_wav = dir.path().join("opt2.wav");
    p.save(&opt2_rvt, false)?;
    let opt2 = Command::new(bin)
        .env("RVE_DIALOGUE_BIN", &mock_dialogue)
        .env("RVE_DIALOGUE_CACHE_DIR", &cache_dir)
        .env("RVE_DIALOGUE_MODEL", &onnx_path)
        .args([
            "timeline",
            "isolate",
            opt2_rvt.to_str().unwrap(),
            "1",
            "0",
            opt2_wav.to_str().unwrap(),
        ])
        .output()?;
    ensure!(
        opt2.status.success(),
        "opt2 failed: {}",
        String::from_utf8_lossy(&opt2.stderr)
    );
    assert!(opt2_wav.is_file());

    // 7. Warm cache hit reports identical inputRmsDbfs distinct from outputRmsDbfs.
    let quiet_worker = dir.path().join("quiet-worker.sh");
    use std::os::unix::fs::PermissionsExt;
    fs::write(
        &quiet_worker,
        r#"#!/bin/sh
IN=""; OUT=""
while [ "$#" -gt 0 ]; do
  case "$1" in --input) IN="$2"; shift 2;; --output) OUT="$2"; shift 2;; *) shift;; esac
done
ffmpeg -v error -y -i "$IN" -af "volume=0.25" -ar 48000 -ac 2 -c:a pcm_s16le "$OUT"
"#,
    )?;
    fs::set_permissions(&quiet_worker, fs::Permissions::from_mode(0o700))?;
    let rms_rvt = dir.path().join("rms.rvt");
    p.save(&rms_rvt, false)?;
    let cold_out = Command::new(bin)
        .env("RVE_DIALOGUE_BIN", &quiet_worker)
        .env("RVE_DIALOGUE_CACHE_DIR", &cache_dir)
        .args([
            "timeline",
            "isolate-preview",
            rms_rvt.to_str().unwrap(),
            "1",
            "0",
            dir.path().join("rms-cold.wav").to_str().unwrap(),
            "2",
            onnx_path.to_str().unwrap(),
        ])
        .output()?;
    ensure!(
        cold_out.status.success(),
        "rms cold failed: {}",
        String::from_utf8_lossy(&cold_out.stderr)
    );
    let cold_json: Value = serde_json::from_slice(&cold_out.stdout)?;
    let warm_out = Command::new(bin)
        .env("RVE_DIALOGUE_BIN", &quiet_worker)
        .env("RVE_DIALOGUE_CACHE_DIR", &cache_dir)
        .args([
            "timeline",
            "isolate-preview",
            rms_rvt.to_str().unwrap(),
            "1",
            "0",
            dir.path().join("rms-warm.wav").to_str().unwrap(),
            "2",
            onnx_path.to_str().unwrap(),
        ])
        .output()?;
    ensure!(
        warm_out.status.success(),
        "rms warm failed: {}",
        String::from_utf8_lossy(&warm_out.stderr)
    );
    let warm_json: Value = serde_json::from_slice(&warm_out.stdout)?;
    assert_eq!(cold_json["cacheHit"], false);
    assert_eq!(warm_json["cacheHit"], true);
    let cold_in = cold_json["inputRmsDbfs"].as_f64().unwrap();
    let cold_out_db = cold_json["outputRmsDbfs"].as_f64().unwrap();
    let warm_in = warm_json["inputRmsDbfs"].as_f64().unwrap();
    let warm_out_db = warm_json["outputRmsDbfs"].as_f64().unwrap();
    assert!((cold_in - cold_out_db).abs() > 6.0, "{cold_json}");
    assert!(
        (warm_in - cold_in).abs() < 1e-4,
        "cold={cold_json} warm={warm_json}"
    );
    assert!(
        (warm_out_db - cold_out_db).abs() < 1e-4,
        "cold={cold_json} warm={warm_json}"
    );
    Ok(())
}

fn tone_energy_db(stereo: &[[f32; 2]], freq_hz: f64) -> f64 {
    // Goertzel power for exact narrowband tone measurement at 48 kHz.
    let n = stereo.len();
    if n == 0 {
        return -120.0;
    }
    let omega = 2.0 * std::f64::consts::PI * freq_hz / f64::from(EXPORT_RATE);
    let coeff = 2.0 * omega.cos();
    let mut s1 = 0.0_f64;
    let mut s2 = 0.0_f64;
    for &[l, r] in stereo {
        let x = 0.5 * (f64::from(l) + f64::from(r));
        let s0 = x + coeff * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    let power = (s1 * s1 + s2 * s2 - coeff * s1 * s2) / (n as f64 * n as f64);
    if power <= 1e-12 {
        -120.0
    } else {
        10.0 * power.log10()
    }
}

#[test]
#[ignore = "requires VIDEO_SAMPLE, onnxruntime and Bandit v2"]
fn p82_real_bandit_speech_isolation_over_music_and_mp4_export() -> Result<()> {
    let source = PathBuf::from(std::env::var_os("VIDEO_SAMPLE").context("Set VIDEO_SAMPLE")?);
    let dir = tempfile::tempdir()?;
    let cache_dir = dir.path().join("dialogue-cache");
    let mixed_mp4 = dir.path().join("speech_plus_tone.mp4");
    let rvt = dir.path().join("mix.rvt");
    let out_wav = dir.path().join("isolated.wav");
    let out_mp4 = dir.path().join("exported.mp4");

    // Build an 8-second test clip containing real speech + loud 440 Hz / 880 Hz musical tone bed.
    let status = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-i"])
        .arg(&source)
        .args([
            "-t",
            "8",
            "-filter_complex",
            "sine=f=440:r=48000:d=8[s1];sine=f=880:r=48000:d=8[s2];[s1][s2]amix=2:weights='0.35 0.2'[bed];[0:a][bed]amix=2:duration=first:weights='1 1':normalize=0[aout]",
            "-map",
            "0:v:0",
            "-map",
            "[aout]",
            "-c:v",
            "copy",
            "-c:a",
            "aac",
            "-ar",
            "48000",
            "-ac",
            "2",
        ])
        .arg(&mixed_mp4)
        .status()?;
    ensure!(
        status.success(),
        "ffmpeg failed to synthesize speech+tone clip"
    );

    Project::from_video(&mixed_mp4)?.save(&rvt, false)?;
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let (mixed_pcm, _) = rust_video_engine::dialogue::extract_stereo_48k(
        &mixed_mp4,
        0,
        8 * EXPORT_RATE as usize,
        &cancel,
    )?;
    let pre_440 = tone_energy_db(&mixed_pcm, 440.0);
    let pre_880 = tone_energy_db(&mixed_pcm, 880.0);

    let mut mcp = McpClient::spawn_with_env(&[("RVE_DIALOGUE_CACHE_DIR", &cache_dir)])?;
    let cold = mcp.tool(
        "isolate_dialogue",
        json!({
            "projectPath": rvt,
            "clipId": "c1",
            "model": "bandit",
            "outputWavPath": out_wav,
        }),
    )?;
    assert!(cold.get("isError").is_none(), "{cold}");
    assert_eq!(cold["structuredContent"]["cacheHit"], false);
    assert_eq!(cold["structuredContent"]["license"], "CC-BY-SA-4.0");

    // Warm cache hit check on exact same source slice while applying in place.
    let warm = mcp.tool(
        "isolate_dialogue",
        json!({
            "projectPath": rvt,
            "clipId": "c1",
            "model": "bandit",
            "inPlace": true,
        }),
    )?;
    assert!(warm.get("isError").is_none(), "{warm}");
    assert_eq!(warm["structuredContent"]["cacheHit"], true);
    assert!(
        warm["structuredContent"]["elapsedMs"].as_u64().unwrap() < 150,
        "expected fast cache hit, got {warm}"
    );

    let iso_pcm = read_stereo_wav_48k(&out_wav)?;
    ensure!(
        iso_pcm.iter().all(|&[l, r]| l.is_finite() && r.is_finite()),
        "non-finite sample in Bandit v2 output"
    );
    let post_440 = tone_energy_db(&iso_pcm, 440.0);
    let post_880 = tone_energy_db(&iso_pcm, 880.0);
    let drop_440 = pre_440 - post_440;
    let drop_880 = pre_880 - post_880;
    eprintln!(
        "Bandit v2 tone suppression: 440 Hz {pre_440:.1} -> {post_440:.1} dB (drop {drop_440:.1} dB), 880 Hz {pre_880:.1} -> {post_880:.1} dB (drop {drop_880:.1} dB), cold={}ms, warm={}ms",
        cold["structuredContent"]["elapsedMs"], warm["structuredContent"]["elapsedMs"]
    );
    ensure!(
        drop_440 > 15.0 && drop_880 > 10.0,
        "Expected > 15 dB at 440 Hz and > 10 dB at 880 Hz tone suppression (got {drop_440:.1} dB / {drop_880:.1} dB)"
    );

    let exported = mcp.tool(
        "export_mp4",
        json!({ "projectPath": rvt, "outputPath": out_mp4 }),
    )?;
    assert!(exported.get("isError").is_none(), "{exported}");
    let probe = Command::new("ffprobe")
        .args(["-v", "error", "-show_streams", "-of", "json"])
        .arg(&out_mp4)
        .output()?;
    let info: Value = serde_json::from_slice(&probe.stdout)?;
    assert_eq!(info["streams"].as_array().unwrap().len(), 2);
    mcp.shutdown()?;
    Ok(())
}
