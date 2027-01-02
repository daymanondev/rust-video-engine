//! Local Model Context Protocol (MCP) server over stdio.
//! Supports newline-delimited JSON-RPC 2.0 (primary MCP stdio framing) as well
//! as Content-Length framed messages when sent by a client.
use crate::timeline::{
    Project,
    agent::{
        AudioPreviewRequest, MAX_PATCH_BYTES, Patch, ThumbnailRequest, apply_edits_to_disk,
        propose_edits, render_audio_sample_wav, render_thumbnail_png,
    },
    mp4,
};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io::{BufRead, Write},
    path::{Path, PathBuf},
};

const SUPPORTED_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];
const DEFAULT_PROTOCOL_VERSION: &str = "2025-03-26";
const MAX_MESSAGE_BYTES: usize = (MAX_PATCH_BYTES as usize) * 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Framing {
    Line,
    ContentLength,
}

fn read_message<R: BufRead>(reader: &mut R) -> Result<Option<(Framing, Vec<u8>)>> {
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            return Ok(None);
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(rest) = trimmed
            .strip_prefix("Content-Length:")
            .or_else(|| trimmed.strip_prefix("content-length:"))
        {
            let mut content_len = rest
                .trim()
                .parse::<usize>()
                .context("Invalid Content-Length header")?;
            ensure!(
                content_len <= MAX_MESSAGE_BYTES,
                "MCP message exceeds {MAX_MESSAGE_BYTES} byte limit"
            );
            loop {
                line.clear();
                let h = reader.read_line(&mut line)?;
                ensure!(h > 0, "Unexpected EOF inside MCP headers");
                let htrim = line.trim();
                if htrim.is_empty() {
                    break;
                }
                if let Some(v) = htrim
                    .strip_prefix("Content-Length:")
                    .or_else(|| htrim.strip_prefix("content-length:"))
                {
                    content_len = v
                        .trim()
                        .parse::<usize>()
                        .context("Invalid Content-Length header")?;
                    ensure!(
                        content_len <= MAX_MESSAGE_BYTES,
                        "MCP message exceeds {MAX_MESSAGE_BYTES} byte limit"
                    );
                }
            }
            let mut body = vec![0u8; content_len];
            reader.read_exact(&mut body)?;
            return Ok(Some((Framing::ContentLength, body)));
        }
        ensure!(
            trimmed.len() <= MAX_MESSAGE_BYTES,
            "MCP message exceeds {MAX_MESSAGE_BYTES} byte limit"
        );
        return Ok(Some((Framing::Line, trimmed.as_bytes().to_vec())));
    }
}

fn write_message<W: Write>(writer: &mut W, framing: Framing, value: &Value) -> Result<()> {
    let payload = serde_json::to_vec(value)?;
    match framing {
        Framing::Line => {
            writer.write_all(&payload)?;
            writer.write_all(b"\n")?;
        }
        Framing::ContentLength => {
            write!(writer, "Content-Length: {}\r\n\r\n", payload.len())?;
            writer.write_all(&payload)?;
        }
    }
    writer.flush()?;
    Ok(())
}

fn rpc_result(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

fn rpc_error(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message.into(),
        }
    })
}

fn tool_ok(payload: Value) -> Value {
    let text = serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string());
    json!({
        "content": [{ "type": "text", "text": text }],
        "structuredContent": payload,
    })
}

fn tool_err(err: &anyhow::Error) -> Value {
    json!({
        "isError": true,
        "content": [{ "type": "text", "text": format!("{err:#}") }],
    })
}

#[derive(serde::Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Tool {
    InspectProject,
    ReadTranscript,
    TranscribeCaptions,
    RenderThumbnail,
    RenderAudioSample,
    ProposeEdits,
    ApplyEdits,
    ExportMp4,
}
fn tool_definitions() -> Value {
    json!([
        {
            "name": Tool::InspectProject,
            "description": "Inspect a .rvt project file and return its revision token, canvas/rate metadata, assets, tracks/clips with stable IDs, captions, and missing media.",
            "annotations": { "readOnlyHint": true, "destructiveHint": false },
            "inputSchema": {
                "type": "object",
                "required": ["projectPath"],
                "additionalProperties": false,
                "properties": {
                    "projectPath": { "type": "string", "description": "Path to the .rvt project file." }
                }
            }
        },
        {
            "name": Tool::ReadTranscript,
            "description": "Read caption cues for the project or projected onto a specific clip ID's source time range.",
            "annotations": { "readOnlyHint": true, "destructiveHint": false },
            "inputSchema": {
                "type": "object",
                "required": ["projectPath"],
                "additionalProperties": false,
                "properties": {
                    "projectPath": { "type": "string" },
                    "clipId": { "type": "string", "description": "Optional clip ID from inspect_project (e.g. c1)." }
                }
            }
        },
        {
            "name": Tool::TranscribeCaptions,
            "description": "Transcribe dialogue audio locally using whisper.cpp (Metal on macOS) into frame-aligned caption cues. Defaults to dry-run analysis without modifying projectPath; pass outputSrtPath, outputProjectPath, or inPlace=true (with optional baseRevision) to write results.",
            "annotations": { "readOnlyHint": false, "destructiveHint": false },
            "inputSchema": {
                "type": "object",
                "required": ["projectPath"],
                "additionalProperties": false,
                "properties": {
                    "projectPath": { "type": "string" },
                    "clipId": { "type": "string", "description": "Optional clip ID from inspect_project (e.g. c1)." },
                    "track": { "type": "integer", "minimum": 1, "maximum": 16, "description": "Optional 1-based track filter." },
                    "language": { "type": "string", "default": "auto", "description": "Spoken language code (e.g. auto, vi, en)." },
                    "model": { "type": "string", "default": "turbo", "description": "Model preset (base, small, turbo) or path to a local GGML .bin file." },
                    "translate": { "type": "boolean", "default": false },
                    "maxChars": { "type": "integer", "minimum": 0, "maximum": 200, "default": 42 },
                    "vad": { "type": "boolean", "default": true },
                    "replace": { "type": "boolean" },
                    "outputSrtPath": { "type": "string", "description": "Optional new .srt file path." },
                    "outputProjectPath": { "type": "string", "description": "Optional new .rvt destination path." },
                    "inPlace": { "type": "boolean", "default": false },
                    "baseRevision": { "type": "string", "description": "Expected project revision token (required when overwriting safely)." }
                }
            }
        },
        {
            "name": Tool::RenderThumbnail,
            "description": "Render a frame or isolated clip thumbnail to a new PNG file (never overwrites existing files).",
            "annotations": { "readOnlyHint": false, "destructiveHint": false },
            "inputSchema": {
                "type": "object",
                "required": ["projectPath", "outputPath"],
                "additionalProperties": false,
                "properties": {
                    "projectPath": { "type": "string" },
                    "outputPath": { "type": "string", "description": "New .png file path." },
                    "clipId": { "type": "string" },
                    "frame": { "type": "integer", "minimum": 0 },
                    "offsetFrames": { "type": "integer", "minimum": 0 },
                    "maxEdge": { "type": "integer", "minimum": 64, "maximum": 8192 },
                    "isolated": { "type": "boolean" }
                }
            }
        },
        {
            "name": Tool::RenderAudioSample,
            "description": "Render a short stereo 48 kHz PCM16 WAV listening sample for [startFrame, endFrame) with full gain envelope parity.",
            "annotations": { "readOnlyHint": false, "destructiveHint": false },
            "inputSchema": {
                "type": "object",
                "required": ["projectPath", "startFrame", "endFrame", "outputPath"],
                "additionalProperties": false,
                "properties": {
                    "projectPath": { "type": "string" },
                    "startFrame": { "type": "integer", "minimum": 0 },
                    "endFrame": { "type": "integer", "minimum": 1 },
                    "outputPath": { "type": "string", "description": "New .wav file path." }
                }
            }
        },
        {
            "name": Tool::ProposeEdits,
            "description": "Validate a revision-checked batch patch against a project snapshot without modifying the source .rvt. Optionally writes a preview .rvt, thumbnail PNGs, and a listening WAV sample.",
            "annotations": { "readOnlyHint": false, "destructiveHint": false },
            "inputSchema": {
                "type": "object",
                "required": ["projectPath", "patch"],
                "additionalProperties": false,
                "properties": {
                    "projectPath": { "type": "string" },
                    "patch": {
                        "type": "object",
                        "required": ["baseRevision", "operations"],
                        "properties": {
                            "baseRevision": { "type": "string" },
                            "assets": { "type": "object" },
                            "operations": { "type": "array", "minItems": 1, "maxItems": 256 }
                        }
                    },
                    "previewProjectPath": { "type": "string", "description": "Optional new .rvt path to save the proposed timeline." },
                    "previewDir": { "type": "string", "description": "Optional existing directory for preview PNG and WAV artifacts." },
                    "previewFrames": {
                        "type": "array",
                        "maxItems": 8,
                        "items": {
                            "type": "object",
                            "properties": {
                                "clipId": { "type": "string" },
                                "frame": { "type": "integer", "minimum": 0 },
                                "offsetFrames": { "type": "integer", "minimum": 0 },
                                "maxEdge": { "type": "integer", "minimum": 64, "maximum": 8192 },
                                "isolated": { "type": "boolean" }
                            }
                        }
                    },
                    "previewAudio": {
                        "type": "object",
                        "required": ["startFrame", "endFrame"],
                        "properties": {
                            "startFrame": { "type": "integer", "minimum": 0 },
                            "endFrame": { "type": "integer", "minimum": 1 },
                            "outputPath": { "type": "string" }
                        }
                    }
                }
            }
        },
        {
            "name": Tool::ApplyEdits,
            "description": "Apply a revision-checked patch up to 1 MiB. Writes a new .rvt by default. In-place writes require a current revision and no pending recovery file.",
            "annotations": { "readOnlyHint": false, "destructiveHint": true },
            "inputSchema": {
                "type": "object",
                "required": ["projectPath", "patch"],
                "additionalProperties": false,
                "properties": {
                    "projectPath": { "type": "string" },
                    "patch": {
                        "type": "object",
                        "required": ["baseRevision", "operations"],
                        "properties": {
                            "baseRevision": { "type": "string" },
                            "assets": { "type": "object" },
                            "operations": { "type": "array", "minItems": 1, "maxItems": 256 }
                        }
                    },
                    "outputPath": { "type": "string", "description": "Optional new .rvt destination path." },
                    "inPlace": { "type": "boolean", "default": false }
                }
            }
        },
        {
            "name": Tool::ExportMp4,
            "description": "Render and export a project to a new H.264/AAC MP4 file (never overwrites existing files).",
            "annotations": { "readOnlyHint": false, "destructiveHint": false },
            "inputSchema": {
                "type": "object",
                "required": ["projectPath", "outputPath"],
                "additionalProperties": false,
                "properties": {
                    "projectPath": { "type": "string" },
                    "outputPath": { "type": "string", "description": "New .mp4 file path." }
                }
            }
        }
    ])
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct InspectArgs {
    #[serde(alias = "project_path")]
    project_path: PathBuf,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TranscriptArgs {
    #[serde(alias = "project_path")]
    project_path: PathBuf,
    #[serde(default, alias = "clip_id")]
    clip_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TranscribeArgs {
    #[serde(alias = "project_path")]
    project_path: PathBuf,
    #[serde(default, alias = "clip_id")]
    clip_id: Option<String>,
    #[serde(default)]
    track: Option<usize>,
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    translate: Option<bool>,
    #[serde(default, alias = "max_chars")]
    max_chars: Option<usize>,
    #[serde(default)]
    vad: Option<bool>,
    #[serde(default)]
    replace: Option<bool>,
    #[serde(default, alias = "output_srt_path")]
    output_srt_path: Option<PathBuf>,
    #[serde(default, alias = "output_project_path")]
    output_project_path: Option<PathBuf>,
    #[serde(default, alias = "in_place")]
    in_place: bool,
    #[serde(default, alias = "base_revision")]
    base_revision: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ThumbnailArgs {
    #[serde(alias = "project_path")]
    project_path: PathBuf,
    #[serde(alias = "output_path")]
    output_path: PathBuf,
    #[serde(default, alias = "clip_id")]
    clip_id: Option<String>,
    #[serde(default)]
    frame: Option<u32>,
    #[serde(default, alias = "offset_frames")]
    offset_frames: Option<u32>,
    #[serde(default, alias = "max_edge")]
    max_edge: Option<u32>,
    #[serde(default)]
    isolated: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AudioSampleArgs {
    #[serde(alias = "project_path")]
    project_path: PathBuf,
    #[serde(alias = "start_frame")]
    start_frame: u32,
    #[serde(alias = "end_frame")]
    end_frame: u32,
    #[serde(alias = "output_path")]
    output_path: PathBuf,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProposeArgs {
    #[serde(alias = "project_path")]
    project_path: PathBuf,
    patch: Patch,
    #[serde(default, alias = "preview_project_path")]
    preview_project_path: Option<PathBuf>,
    #[serde(default, alias = "preview_dir")]
    preview_dir: Option<PathBuf>,
    #[serde(default, alias = "preview_frames")]
    preview_frames: Vec<ThumbnailRequest>,
    #[serde(default, alias = "preview_audio")]
    preview_audio: Option<AudioPreviewRequest>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ApplyArgs {
    #[serde(alias = "project_path")]
    project_path: PathBuf,
    patch: Patch,
    #[serde(default, alias = "output_path")]
    output_path: Option<PathBuf>,
    #[serde(default, alias = "in_place")]
    in_place: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ExportArgs {
    #[serde(alias = "project_path")]
    project_path: PathBuf,
    #[serde(alias = "output_path")]
    output_path: PathBuf,
}

fn call_tool(name: &str, args: Value, raw: &[u8]) -> std::result::Result<Value, (i64, String)> {
    let tool: Tool = serde_json::from_value(json!(name))
        .map_err(|_| (-32602, format!("Unknown tool: {name}")))?;
    let run = || -> Result<Value> {
        if matches!(tool, Tool::ProposeEdits | Tool::ApplyEdits) {
            check_inline_patch(raw)?;
        }
        match tool {
            Tool::InspectProject => {
                let a: InspectArgs = serde_json::from_value(args)?;
                let p = Project::open_allowing_missing(&a.project_path)?;
                Ok(serde_json::to_value(p.inspect())?)
            }
            Tool::ReadTranscript => {
                let a: TranscriptArgs = serde_json::from_value(args)?;
                let p = Project::open_allowing_missing(&a.project_path)?;
                Ok(serde_json::to_value(
                    p.inspect_transcript(a.clip_id.as_deref())?,
                )?)
            }
            Tool::TranscribeCaptions => {
                let a: TranscribeArgs = serde_json::from_value(args)?;
                ensure!(
                    a.clip_id.is_none() || a.track.is_none(),
                    "Provide either clipId or track, not both"
                );
                ensure!(
                    a.output_project_path.is_none() || !a.in_place,
                    "Provide either outputProjectPath or inPlace, not both"
                );
                let source_canon = a.project_path.canonicalize()?;
                let base = Project::open(&source_canon)?;
                let base_rev = base.revision();
                if let Some(expected) = a.base_revision.as_deref() {
                    ensure!(
                        base_rev == expected,
                        "Revision mismatch: expected {expected}, current project is {base_rev}"
                    );
                }
                let scope = if let Some(id) = a.clip_id.as_deref() {
                    let snap = base.inspect();
                    let found = snap
                        .tracks
                        .iter()
                        .enumerate()
                        .find_map(|(lane, t)| {
                            t.clips.iter().find(|c| c.id == id).map(|c| (lane, c.index))
                        })
                        .with_context(|| format!("Unknown clip ID: {id}"))?;
                    crate::whisper::Scope::Clip(found.0, found.1)
                } else if let Some(t) = a.track {
                    let lane = t.checked_sub(1).context("Tracks start at 1")?;
                    crate::whisper::Scope::Track(lane)
                } else {
                    crate::whisper::Scope::Auto
                };
                let model_spec = match a.model.as_deref() {
                    Some(m) => {
                        let resolved = if m.ends_with(".bin") || m.contains('/') || m.contains('\\')
                        {
                            let p = PathBuf::from(m);
                            if p.is_absolute() {
                                m.to_owned()
                            } else {
                                source_canon
                                    .parent()
                                    .unwrap_or(Path::new("."))
                                    .join(p)
                                    .to_string_lossy()
                                    .into_owned()
                            }
                        } else {
                            m.to_owned()
                        };
                        crate::whisper::ModelSpec::parse(&resolved)?
                    }
                    None => crate::whisper::ModelSpec::from_env_or_default()?,
                };
                let opts = crate::whisper::TranscribeOptions {
                    language: a.language.unwrap_or_else(|| "auto".into()),
                    model: model_spec,
                    translate: a.translate.unwrap_or(false),
                    max_chars: a.max_chars.unwrap_or(42),
                    vad: a.vad.unwrap_or(true),
                    scope,
                    replace: a.replace,
                };
                if let Some(out_rvt) = a.output_project_path.as_deref() {
                    ensure!(
                        out_rvt
                            .extension()
                            .is_some_and(|e| e.eq_ignore_ascii_case("rvt")),
                        "Expected a .rvt output file"
                    );
                    ensure!(
                        !out_rvt.try_exists()?,
                        "Output already exists: {}",
                        out_rvt.display()
                    );
                    let parent = out_rvt
                        .parent()
                        .filter(|p| !p.as_os_str().is_empty())
                        .unwrap_or(Path::new("."));
                    let dest_canon = parent
                        .canonicalize()?
                        .join(out_rvt.file_name().context("Invalid output filename")?);
                    ensure!(
                        dest_canon != source_canon,
                        "outputProjectPath matches projectPath; pass inPlace=true to overwrite"
                    );
                }
                if let Some(srt_out) = a.output_srt_path.as_deref() {
                    ensure!(
                        srt_out
                            .extension()
                            .is_some_and(|e| e.eq_ignore_ascii_case("srt")),
                        "Expected a .srt output file"
                    );
                    ensure!(
                        !srt_out.try_exists()?,
                        "Cannot write SRT to an existing file: {}",
                        srt_out.display()
                    );
                }

                let cancel = std::sync::atomic::AtomicBool::new(false);
                let report = crate::whisper::transcribe_project(&base, &opts, &cancel, |_, _| {})?;
                let mut draft = base.clone();
                let count = draft.apply_transcribed_captions(report.captions.clone())?;
                let proposed_rev = draft.revision();
                let srt_text = crate::timeline::srt::format_srt(&draft.captions, draft.rate);

                let (applied_to_disk, output_project_path) = if a.in_place {
                    crate::timeline::ProjectFile::new(&source_canon, &base)?.save(&draft)?;
                    (true, Some(source_canon.clone()))
                } else if let Some(out_rvt) = a.output_project_path.as_deref() {
                    draft.save(out_rvt, false)?;
                    (true, Some(out_rvt.canonicalize()?))
                } else {
                    (false, None)
                };

                let written_srt = if let Some(srt_out) = a.output_srt_path.as_deref() {
                    crate::timeline::srt::write_srt(srt_out, &draft.captions, draft.rate, false)?;
                    Some(srt_out.canonicalize()?)
                } else {
                    None
                };

                Ok(json!({
                    "projectPath": source_canon,
                    "baseRevision": base_rev,
                    "proposedRevision": proposed_rev,
                    "appliedToDisk": applied_to_disk,
                    "outputProjectPath": output_project_path,
                    "outputSrtPath": written_srt,
                    "detectedLanguage": report.detected_language,
                    "model": report.model,
                    "clipsProcessed": report.clips_processed,
                    "cacheHits": report.cache_hits,
                    "elapsedMs": report.elapsed_ms,
                    "captionCount": count,
                    "captions": draft.inspect().captions,
                    "srt": srt_text,
                }))
            }
            Tool::RenderThumbnail => {
                let a: ThumbnailArgs = serde_json::from_value(args)?;
                let p = Project::open(&a.project_path)?;
                let req = ThumbnailRequest {
                    clip_id: a.clip_id,
                    frame: a.frame,
                    offset_frames: a.offset_frames,
                    max_edge: a.max_edge,
                    isolated: a.isolated,
                };
                Ok(serde_json::to_value(render_thumbnail_png(
                    &p,
                    &req,
                    &a.output_path,
                )?)?)
            }
            Tool::RenderAudioSample => {
                let a: AudioSampleArgs = serde_json::from_value(args)?;
                let p = Project::open(&a.project_path)?;
                Ok(serde_json::to_value(render_audio_sample_wav(
                    &p,
                    a.start_frame,
                    a.end_frame,
                    &a.output_path,
                )?)?)
            }
            Tool::ProposeEdits => {
                let mut a: ProposeArgs = serde_json::from_value(args)?;
                if let Some(dir) = a.project_path.parent()
                    && !dir.as_os_str().is_empty()
                {
                    a.patch.resolve_paths(dir);
                }
                let summary = propose_edits(
                    &a.project_path,
                    &a.patch,
                    a.preview_project_path.as_deref(),
                    a.preview_dir.as_deref(),
                    &a.preview_frames,
                    a.preview_audio.as_ref(),
                )?;
                Ok(serde_json::to_value(summary)?)
            }
            Tool::ApplyEdits => {
                let mut a: ApplyArgs = serde_json::from_value(args)?;
                if let Some(dir) = a.project_path.parent()
                    && !dir.as_os_str().is_empty()
                {
                    a.patch.resolve_paths(dir);
                }
                let summary = apply_edits_to_disk(
                    &a.project_path,
                    &a.patch,
                    a.output_path.as_deref(),
                    a.in_place,
                )?;
                Ok(serde_json::to_value(summary)?)
            }
            Tool::ExportMp4 => {
                let a: ExportArgs = serde_json::from_value(args)?;
                let p = Project::open(&a.project_path)?;
                mp4::export(&p, &a.output_path, |_| Ok(()))?;
                let canon_out = a.output_path.canonicalize()?;
                Ok(json!({
                    "projectPath": a.project_path.canonicalize()?,
                    "revision": p.revision(),
                    "outputPath": canon_out,
                    "frames": p.info().frames,
                    "size": p.size,
                    "rate": p.rate,
                }))
            }
        }
    };
    Ok(match run() {
        Ok(value) => tool_ok(value),
        Err(err) => tool_err(&err),
    })
}

// For large messages, count the original bytes including whitespace inside
// the patch object before deserialization can normalize its representation.
fn check_inline_patch(raw: &[u8]) -> Result<()> {
    if raw.len() as u64 <= MAX_PATCH_BYTES {
        return Ok(());
    }
    #[derive(Deserialize)]
    struct Request<'a> {
        #[serde(borrow)]
        params: Params<'a>,
    }
    #[derive(Deserialize)]
    struct Params<'a> {
        #[serde(borrow)]
        arguments: Arguments<'a>,
    }
    #[derive(Deserialize)]
    struct Arguments<'a> {
        #[serde(borrow)]
        patch: &'a serde_json::value::RawValue,
    }
    let msg: Request = serde_json::from_slice(raw)?;
    Patch::check_size(msg.params.arguments.patch.get().len() as u64)
}

fn handle_request(msg: &Value, raw: &[u8]) -> Option<Value> {
    let id = msg.get("id").cloned();
    let method = msg.get("method").and_then(Value::as_str);
    // Notifications omit "id" and must never receive a response.
    let id = id?;
    let Some(method) = method else {
        return Some(rpc_error(id, -32600, "Invalid Request: missing method"));
    };
    let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));
    let response = match method {
        "initialize" => {
            let requested = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or(DEFAULT_PROTOCOL_VERSION);
            let negotiated = if SUPPORTED_VERSIONS.contains(&requested) {
                requested
            } else {
                DEFAULT_PROTOCOL_VERSION
            };
            rpc_result(
                id,
                json!({
                    "protocolVersion": negotiated,
                    "capabilities": {
                        "tools": { "listChanged": false }
                    },
                    "serverInfo": {
                        "name": "bee-editor",
                        "version": env!("CARGO_PKG_VERSION"),
                    },
                    "instructions": "Inspect .rvt projects for their revision token and stable clip/caption IDs. Propose revision-checked batch edits with preview frames and listening WAV samples before calling apply_edits. Outputs never overwrite existing files by default."
                }),
            )
        }
        "ping" => rpc_result(id, json!({})),
        "tools/list" => rpc_result(id, json!({ "tools": tool_definitions() })),
        "resources/list" => rpc_result(id, json!({ "resources": [] })),
        "resources/templates/list" => rpc_result(id, json!({ "resourceTemplates": [] })),
        "prompts/list" => rpc_result(id, json!({ "prompts": [] })),
        "tools/call" => {
            let Some(name) = params.get("name").and_then(Value::as_str) else {
                return Some(rpc_error(id, -32602, "Invalid params: missing tool name"));
            };
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            match call_tool(name, args, raw) {
                Ok(result) => rpc_result(id, result),
                Err((code, message)) => rpc_error(id, code, message),
            }
        }
        _ => rpc_error(id, -32601, format!("Method not found: {method}")),
    };
    Some(response)
}

/// Run the MCP server loop over arbitrary buffered streams.
pub fn serve<R: BufRead, W: Write>(mut reader: R, mut writer: W) -> Result<()> {
    while let Some((framing, raw)) = read_message(&mut reader)? {
        let parsed: Value = match serde_json::from_slice(&raw) {
            Ok(v) => v,
            Err(err) => {
                write_message(
                    &mut writer,
                    framing,
                    &rpc_error(Value::Null, -32700, format!("Parse error: {err}")),
                )?;
                continue;
            }
        };
        if let Some(reply) = handle_request(&parsed, &raw) {
            write_message(&mut writer, framing, &reply)?;
        }
    }
    Ok(())
}

/// Run the MCP server over standard input/output.
pub fn serve_stdio() -> Result<()> {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    serve(stdin.lock(), stdout.lock())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn write_sample_project(dir: &Path) -> Result<PathBuf> {
        let media = dir.join("sample.mp4");
        std::fs::write(&media, b"placeholder")?;
        let rvt = dir.join("demo.rvt");
        let json = serde_json::json!({
            "version": 1,
            "size": [640, 360],
            "rate": [30, 1],
            "tracks": [[{
                "path": "sample.mp4",
                "at": 0,
                "source": 0,
                "length": 90,
                "gain": 1.0,
                "opacity": 1.0,
                "rect": [0, 0, 1, 1],
                "audio_only": true
            }]],
            "captions": [{ "at": 10, "length": 30, "text": "Hello" }]
        });
        std::fs::write(&rvt, serde_json::to_string_pretty(&json)?)?;
        Ok(rvt)
    }

    #[test]
    fn mcp_line_framing_lifecycle_and_errors() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let rvt = write_sample_project(dir.path())?;
        let requests = [
            json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-03-26" } }),
            json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
            json!({ "jsonrpc": "2.0", "id": 2, "method": "ping" }),
            json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list" }),
            json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": { "name": "inspect_project", "arguments": { "projectPath": rvt } } }),
            json!({ "jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": { "name": "read_transcript", "arguments": { "projectPath": rvt, "clipId": "c1" } } }),
            json!({ "jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": { "name": "apply_edits", "arguments": {
                "projectPath": rvt,
                "patch": { "baseRevision": "rev_stale", "operations": [{ "op": "setCaptionsVisible", "visible": false }] }
            }}}),
            json!({ "jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": { "name": "no_such_tool", "arguments": {} } }),
            json!({ "jsonrpc": "2.0", "id": 8, "method": "no/such/method" }),
        ];
        let mut input = String::new();
        for req in &requests {
            input.push_str(&serde_json::to_string(req)?);
            input.push('\n');
        }
        input.push_str("{broken json\n");

        let mut output = Vec::new();
        serve(input.as_bytes(), &mut output)?;
        let lines: Vec<Value> = String::from_utf8(output)?
            .lines()
            .map(serde_json::from_str)
            .collect::<std::result::Result<_, _>>()?;

        // Notification produced no reply: 9 replies total (ids 1..=8 + parse error).
        assert_eq!(lines.len(), 9);
        assert_eq!(lines[0]["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(lines[0]["result"]["serverInfo"]["name"], "bee-editor");
        assert_eq!(lines[1]["id"], 2);
        assert_eq!(lines[2]["result"]["tools"].as_array().unwrap().len(), 8);
        assert_eq!(
            lines[3]["result"]["structuredContent"]["clipCount"],
            json!(1)
        );
        assert_eq!(
            lines[4]["result"]["structuredContent"]["captions"][0]["text"],
            "Hello"
        );
        assert_eq!(lines[5]["result"]["isError"], true);
        assert_eq!(lines[6]["error"]["code"], -32602);
        assert_eq!(lines[7]["error"]["code"], -32601);
        assert_eq!(lines[8]["error"]["code"], -32700);
        Ok(())
    }

    #[test]
    fn mcp_content_length_framing_round_trip() -> Result<()> {
        let req = serde_json::to_vec(&json!({ "jsonrpc": "2.0", "id": "a1", "method": "ping" }))?;
        let mut framed = format!("Content-Length: {}\r\n\r\n", req.len()).into_bytes();
        framed.extend_from_slice(&req);

        let mut out = Vec::new();
        serve(framed.as_slice(), &mut out)?;
        let text = String::from_utf8(out)?;
        assert!(text.starts_with("Content-Length: "));
        let (_, body) = text.split_once("\r\n\r\n").unwrap();
        let reply: Value = serde_json::from_str(body)?;
        assert_eq!(reply["id"], "a1");
        assert_eq!(reply["result"], json!({}));
        Ok(())
    }
}
