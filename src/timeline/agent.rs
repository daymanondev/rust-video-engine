//! Schema-based command layer shared by the CLI, local MCP stdio server, and
//! editor undo/redo history. Every edit validates against an explicit project
//! revision and runs transactionally on a cloned draft.
use super::{Clip, Edit, MAX_TRACKS, Project, video::Compositor};
use crate::{
    audio::{EXPORT_RATE, duck::DEFAULT_REDUCTION_DB, sample_at, timeline::TimelineMix},
    decode::Decoder,
    gpu,
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fmt::Write as _,
    fs::File,
    io::Read as _,
    path::{Path, PathBuf},
};

pub const MAX_PATCH_OPERATIONS: usize = 256;
pub const MAX_PATCH_BYTES: u64 = 1 << 20;
pub const MAX_PREVIEW_FRAMES: usize = 8;
pub const MAX_THUMBNAIL_EDGE: u32 = 8192;
pub const MIN_THUMBNAIL_EDGE: u32 = 64;
pub const MAX_AUDIO_SAMPLE_SECONDS: f64 = 60.0;

fn normalize_zero(x: f32) -> f32 {
    if x == 0.0 { 0.0 } else { x }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn frames_to_sec(frames: u32, fps: f64) -> f64 {
    if fps <= 0.0 {
        0.0
    } else {
        (f64::from(frames) / fps * 1000.0).round() / 1000.0
    }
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

fn resolve_relative_to(base_dir: &Path, raw: &Path) -> PathBuf {
    let joined = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        base_dir.join(raw)
    };
    if let Ok(canon) = joined.canonicalize() {
        return canon;
    }
    let mut normalized = PathBuf::new();
    for comp in joined.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

fn ensure_parent_dir(path: &Path) -> Result<PathBuf> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    ensure!(
        parent.is_dir(),
        "Output directory does not exist: {}",
        parent.display()
    );
    Ok(parent.canonicalize()?)
}

fn ensure_new_file_with_ext(path: &Path, ext: &str) -> Result<PathBuf> {
    ensure!(
        path.extension()
            .is_some_and(|e| e.eq_ignore_ascii_case(ext)),
        "Expected a .{ext} output file: {}",
        path.display()
    );
    let parent = ensure_parent_dir(path)?;
    ensure!(
        !path.try_exists()?,
        "Output already exists: {}",
        path.display()
    );
    let file_name = path
        .file_name()
        .with_context(|| format!("Invalid output filename: {}", path.display()))?;
    Ok(parent.join(file_name))
}

fn canonical_target(path: &Path) -> Result<PathBuf> {
    let parent = ensure_parent_dir(path)?;
    let file_name = path
        .file_name()
        .with_context(|| format!("Invalid path: {}", path.display()))?;
    Ok(parent.join(file_name))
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

/// Generate a non-clobbering `<stem>-edited.rvt`, `<stem>-edited-2.rvt`, ... path
/// next to `project_path`.
pub fn default_patched_rvt_path(project_path: &Path) -> Result<PathBuf> {
    let parent = project_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let stem = project_path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("project");
    for n in 1..=9999 {
        let name = if n == 1 {
            format!("{stem}-edited.rvt")
        } else {
            format!("{stem}-edited-{n}.rvt")
        };
        let candidate = parent.join(name);
        if !candidate.try_exists()? {
            return Ok(candidate);
        }
    }
    bail!("Too many edited project files in {}", parent.display())
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AssetInfo {
    pub id: String,
    pub path: PathBuf,
    pub exists: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ClipSnapshot {
    pub id: String,
    /// 1-based track number matching CLI conventions.
    pub track: usize,
    /// 0-based index within the track.
    pub index: usize,
    pub asset_id: String,
    pub path: PathBuf,
    pub exists: bool,
    pub at: u32,
    pub end: u32,
    pub source: u32,
    pub source_end: u32,
    pub length: u32,
    pub start_sec: f64,
    pub end_sec: f64,
    pub duration_sec: f64,
    pub gain: f32,
    pub muted: bool,
    pub opacity: f32,
    pub rect: [f32; 4],
    pub turn: u8,
    pub degrees: u16,
    pub audio_only: bool,
    pub ducked: bool,
    pub envelope_points: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TrackSnapshot {
    pub track: usize,
    pub clips: Vec<ClipSnapshot>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CaptionSnapshot {
    pub id: String,
    pub index: usize,
    pub at: u32,
    pub end: u32,
    pub length: u32,
    pub start_sec: f64,
    pub end_sec: f64,
    pub text: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProjectSnapshot {
    pub revision: String,
    pub size: [u32; 2],
    pub rate: [i32; 2],
    pub fps: f64,
    pub frames: u32,
    pub duration_sec: f64,
    pub track_count: usize,
    pub clip_count: usize,
    pub caption_count: usize,
    pub captions_visible: bool,
    pub missing_media: Vec<PathBuf>,
    pub assets: Vec<AssetInfo>,
    pub tracks: Vec<TrackSnapshot>,
    pub captions: Vec<CaptionSnapshot>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptCue {
    pub id: String,
    pub index: usize,
    pub at: u32,
    pub end: u32,
    pub length: u32,
    pub start_sec: f64,
    pub end_sec: f64,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clip_source_start: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clip_source_end: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clip_source_start_sec: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clip_source_end_sec: Option<f64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptSnapshot {
    pub revision: String,
    pub captions_visible: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clip_id: Option<String>,
    pub captions: Vec<TranscriptCue>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ThumbnailRequest {
    #[serde(default, alias = "clip_id")]
    pub clip_id: Option<String>,
    #[serde(default)]
    pub frame: Option<u32>,
    #[serde(default, alias = "offset_frames")]
    pub offset_frames: Option<u32>,
    #[serde(default, alias = "max_edge")]
    pub max_edge: Option<u32>,
    #[serde(default)]
    pub isolated: Option<bool>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ThumbnailArtifact {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub frame: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clip_id: Option<String>,
    pub isolated: bool,
    pub sha256: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AudioPreviewRequest {
    #[serde(alias = "start_frame")]
    pub start_frame: u32,
    #[serde(alias = "end_frame")]
    pub end_frame: u32,
    #[serde(default, alias = "output_path")]
    pub output_path: Option<PathBuf>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AudioSampleArtifact {
    pub path: PathBuf,
    pub sample_rate: u32,
    pub channels: u16,
    pub start_frame: u32,
    pub end_frame: u32,
    pub duration_sec: f64,
    pub stereo_frames: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum ClipPlacement {
    Frame(u32),
    Keyword(String),
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum MusicFit {
    #[default]
    #[serde(alias = "trim_to_project")]
    TrimToProject,
    Source,
    Explicit,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Patch {
    #[serde(alias = "base_revision")]
    pub base_revision: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub assets: BTreeMap<String, PathBuf>,
    pub operations: Vec<Operation>,
}

impl Patch {
    /// Load a JSON patch file, enforcing size bounds and resolving relative paths
    /// against the patch file's directory.
    pub fn load_file(path: &Path) -> Result<Self> {
        ensure!(
            path.extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("json")),
            "Expected a .json patch file"
        );
        let canon = path.canonicalize()?;
        let len = canon.metadata()?.len();
        ensure!(
            len <= MAX_PATCH_BYTES,
            "Patch file exceeds {MAX_PATCH_BYTES} byte limit"
        );
        let mut raw = String::new();
        File::open(&canon)?
            .take(MAX_PATCH_BYTES + 1)
            .read_to_string(&mut raw)?;
        ensure!(
            raw.len() as u64 <= MAX_PATCH_BYTES,
            "Patch file exceeds {MAX_PATCH_BYTES} byte limit"
        );
        let mut patch: Self = serde_json::from_str(&raw).context("Invalid patch JSON")?;
        if let Some(dir) = canon.parent() {
            patch.resolve_paths(dir);
        }
        Ok(patch)
    }

    pub fn resolve_paths(&mut self, base_dir: &Path) {
        for p in self.assets.values_mut() {
            *p = resolve_relative_to(base_dir, p);
        }
        for op in &mut self.operations {
            match op {
                Operation::AddClip { path, .. }
                | Operation::AddMusic { path, .. }
                | Operation::ReplaceAudio { path, .. }
                | Operation::ImportSrt { path, .. } => {
                    if let Some(p) = path.as_mut() {
                        *p = resolve_relative_to(base_dir, p);
                    }
                }
                Operation::RelinkMedia {
                    replacement_path, ..
                } => {
                    *replacement_path = resolve_relative_to(base_dir, replacement_path);
                }
                _ => {}
            }
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(
    tag = "op",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Operation {
    Split {
        #[serde(alias = "clip_id")]
        clip_id: String,
        at: u32,
        #[serde(default, alias = "right_id")]
        right_id: Option<String>,
    },
    Join {
        #[serde(alias = "clip_id")]
        clip_id: String,
    },
    Trim {
        #[serde(alias = "clip_id")]
        clip_id: String,
        skip: u32,
        length: u32,
    },
    #[serde(alias = "set_clip_range")]
    SetClipRange {
        #[serde(alias = "clip_id")]
        clip_id: String,
        at: u32,
        source: u32,
        length: u32,
    },
    Remove {
        #[serde(alias = "clip_id")]
        clip_id: String,
    },
    #[serde(alias = "ripple_delete")]
    RippleDelete {
        #[serde(alias = "clip_id")]
        clip_id: String,
    },
    #[serde(alias = "move_clip")]
    MoveClip {
        #[serde(alias = "clip_id")]
        clip_id: String,
        /// 1-based destination track.
        track: usize,
        at: u32,
    },
    Rotate {
        #[serde(alias = "clip_id")]
        clip_id: String,
        #[serde(default, alias = "quarter_turns")]
        quarter_turns: Option<u8>,
    },
    #[serde(alias = "set_levels")]
    SetLevels {
        #[serde(alias = "clip_id")]
        clip_id: String,
        #[serde(default)]
        gain: Option<f32>,
        #[serde(default)]
        opacity: Option<f32>,
    },
    #[serde(alias = "set_mute")]
    SetMute {
        #[serde(alias = "clip_id")]
        clip_id: String,
        #[serde(default)]
        muted: Option<bool>,
    },
    #[serde(alias = "set_rect")]
    SetRect {
        #[serde(alias = "clip_id")]
        clip_id: String,
        rect: [f32; 4],
    },
    #[serde(alias = "arrange_grid")]
    ArrangeGrid,
    #[serde(alias = "add_clip")]
    AddClip {
        #[serde(default)]
        id: Option<String>,
        #[serde(default, alias = "asset_id")]
        asset_id: Option<String>,
        #[serde(default)]
        path: Option<PathBuf>,
        /// 1-based destination track. Defaults to a new track.
        #[serde(default)]
        track: Option<usize>,
        #[serde(default)]
        at: Option<ClipPlacement>,
        #[serde(default)]
        source: Option<u32>,
        #[serde(default)]
        length: Option<u32>,
        #[serde(default, alias = "audio_only")]
        audio_only: Option<bool>,
        #[serde(default)]
        gain: Option<f32>,
        #[serde(default)]
        opacity: Option<f32>,
        #[serde(default)]
        rect: Option<[f32; 4]>,
        #[serde(default)]
        turn: Option<u8>,
    },
    #[serde(alias = "add_music")]
    AddMusic {
        #[serde(default)]
        id: Option<String>,
        #[serde(default, alias = "asset_id")]
        asset_id: Option<String>,
        #[serde(default)]
        path: Option<PathBuf>,
        /// 1-based destination track. Defaults to a new audio-only track.
        #[serde(default)]
        track: Option<usize>,
        #[serde(default)]
        at: Option<u32>,
        #[serde(default)]
        source: Option<u32>,
        #[serde(default)]
        length: Option<u32>,
        #[serde(default)]
        fit: Option<MusicFit>,
        #[serde(default)]
        gain: Option<f32>,
    },
    #[serde(alias = "replace_audio")]
    ReplaceAudio {
        #[serde(alias = "clip_id")]
        clip_id: String,
        #[serde(default)]
        id: Option<String>,
        #[serde(default, alias = "asset_id")]
        asset_id: Option<String>,
        #[serde(default)]
        path: Option<PathBuf>,
        #[serde(default)]
        source: Option<u32>,
        #[serde(default)]
        gain: Option<f32>,
    },
    #[serde(alias = "detach_audio")]
    DetachAudio {
        #[serde(alias = "clip_id")]
        clip_id: String,
        #[serde(default, alias = "audio_id")]
        audio_id: Option<String>,
    },
    #[serde(alias = "duck_music")]
    DuckMusic {
        #[serde(alias = "clip_id")]
        clip_id: String,
        #[serde(default, alias = "reduction_db")]
        reduction_db: Option<f32>,
    },
    #[serde(alias = "unduck_music")]
    UnduckMusic {
        #[serde(alias = "clip_id")]
        clip_id: String,
    },
    #[serde(alias = "set_envelope_point")]
    SetEnvelopePoint {
        #[serde(alias = "clip_id")]
        clip_id: String,
        at: u32,
        gain: f32,
    },
    #[serde(alias = "add_caption")]
    AddCaption {
        #[serde(default)]
        id: Option<String>,
        at: u32,
        length: u32,
        text: String,
    },
    #[serde(alias = "edit_caption")]
    EditCaption {
        #[serde(alias = "caption_id")]
        caption_id: String,
        text: String,
    },
    #[serde(alias = "retime_caption")]
    RetimeCaption {
        #[serde(alias = "caption_id")]
        caption_id: String,
        at: u32,
        length: u32,
    },
    #[serde(alias = "remove_caption")]
    RemoveCaption {
        #[serde(alias = "caption_id")]
        caption_id: String,
    },
    #[serde(alias = "clear_captions")]
    ClearCaptions,
    #[serde(alias = "import_srt")]
    ImportSrt {
        #[serde(default, alias = "asset_id")]
        asset_id: Option<String>,
        #[serde(default)]
        path: Option<PathBuf>,
    },
    #[serde(alias = "set_captions_visible")]
    SetCaptionsVisible { visible: bool },
    #[serde(alias = "relink_media")]
    RelinkMedia {
        target: String,
        #[serde(alias = "replacement_path")]
        replacement_path: PathBuf,
    },
}

#[derive(Clone, Debug)]
pub struct PatchOutcome {
    pub project: Project,
    pub base_revision: String,
    pub new_revision: String,
    pub applied: usize,
    /// Optional `(lane, frame)` focus target for editor history restoration.
    pub focus: Option<(usize, u32)>,
    /// Maps IDs assigned during the patch (e.g. `rightId: "part2"`) to canonical snapshot IDs.
    pub clip_aliases: HashMap<String, String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProposalSummary {
    pub source_project: PathBuf,
    pub base_revision: String,
    pub proposed_revision: String,
    pub applied: usize,
    pub operations_summary: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview_project_path: Option<PathBuf>,
    pub thumbnails: Vec<ThumbnailArtifact>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_sample: Option<AudioSampleArtifact>,
    pub snapshot: ProjectSnapshot,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ApplySummary {
    pub source_project: PathBuf,
    pub output_path: PathBuf,
    pub in_place: bool,
    pub base_revision: String,
    pub new_revision: String,
    pub applied: usize,
    pub snapshot: ProjectSnapshot,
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

fn operation_label(op: &Operation) -> String {
    match op {
        Operation::Split { clip_id, at, .. } => format!("split {clip_id} at {at}"),
        Operation::Join { clip_id } => format!("join {clip_id}"),
        Operation::Trim {
            clip_id,
            skip,
            length,
        } => format!("trim {clip_id} skip={skip} length={length}"),
        Operation::SetClipRange {
            clip_id,
            at,
            source,
            length,
        } => format!("setClipRange {clip_id} at={at} source={source} length={length}"),
        Operation::Remove { clip_id } => format!("remove {clip_id}"),
        Operation::RippleDelete { clip_id } => format!("rippleDelete {clip_id}"),
        Operation::MoveClip { clip_id, track, at } => {
            format!("moveClip {clip_id} track={track} at={at}")
        }
        Operation::Rotate {
            clip_id,
            quarter_turns,
        } => format!(
            "rotate {clip_id} turns={}",
            quarter_turns.map_or("cw".into(), |n| n.to_string())
        ),
        Operation::SetLevels { clip_id, .. } => format!("setLevels {clip_id}"),
        Operation::SetMute { clip_id, muted } => format!(
            "setMute {clip_id} muted={}",
            muted.map_or("toggle".into(), |m| m.to_string())
        ),
        Operation::SetRect { clip_id, .. } => format!("setRect {clip_id}"),
        Operation::ArrangeGrid => "arrangeGrid".into(),
        Operation::AddClip { track, .. } => format!(
            "addClip track={}",
            track.map_or("new".into(), |t| t.to_string())
        ),
        Operation::AddMusic { track, .. } => format!(
            "addMusic track={}",
            track.map_or("new".into(), |t| t.to_string())
        ),
        Operation::ReplaceAudio { clip_id, .. } => format!("replaceAudio {clip_id}"),
        Operation::DetachAudio { clip_id, .. } => format!("detachAudio {clip_id}"),
        Operation::DuckMusic {
            clip_id,
            reduction_db,
        } => format!(
            "duckMusic {clip_id} db={}",
            reduction_db.unwrap_or(DEFAULT_REDUCTION_DB)
        ),
        Operation::UnduckMusic { clip_id } => format!("unduckMusic {clip_id}"),
        Operation::SetEnvelopePoint { clip_id, at, gain } => {
            format!("setEnvelopePoint {clip_id} at={at} gain={gain}")
        }
        Operation::AddCaption { at, length, .. } => format!("addCaption at={at} length={length}"),
        Operation::EditCaption { caption_id, .. } => format!("editCaption {caption_id}"),
        Operation::RetimeCaption {
            caption_id,
            at,
            length,
        } => format!("retimeCaption {caption_id} at={at} length={length}"),
        Operation::RemoveCaption { caption_id } => format!("removeCaption {caption_id}"),
        Operation::ClearCaptions => "clearCaptions".into(),
        Operation::ImportSrt { .. } => "importSrt".into(),
        Operation::SetCaptionsVisible { visible } => format!("setCaptionsVisible {visible}"),
        Operation::RelinkMedia { target, .. } => format!("relinkMedia {target}"),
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

fn insert_clip_with_id(
    draft: &mut Project,
    clip_ids: &mut Vec<Vec<String>>,
    lane: usize,
    clip: Clip,
    id: String,
) -> Result<usize> {
    ensure!(lane < MAX_TRACKS, "Lane outside project limit");
    if draft.tracks.len() <= lane {
        draft.tracks.resize_with(lane + 1, Vec::new);
    }
    let idx = draft.tracks[lane].partition_point(|other| other.at < clip.at);
    draft.tracks[lane].insert(idx, clip);
    sync_id_insert(clip_ids, lane, idx, id);
    Ok(idx)
}

impl Project {
    /// Deterministic revision fingerprint over the canonical project state.
    pub fn revision(&self) -> String {
        let mut norm = self.clone();
        for c in norm.tracks.iter_mut().flatten() {
            c.gain = normalize_zero(c.gain);
            c.opacity = normalize_zero(c.opacity);
            c.rect = c.rect.map(normalize_zero);
            for pt in &mut c.envelope {
                pt.gain = normalize_zero(pt.gain);
            }
        }
        let payload = serde_json::to_vec(&norm).expect("Project serialization cannot fail");
        let mut hasher = Sha256::new();
        hasher.update(b"bee-editor-project-v1\0");
        hasher.update(payload);
        let digest = hasher.finalize();
        let mut hex = String::with_capacity(36);
        hex.push_str("rev_");
        for b in &digest[..16] {
            let _ = write!(&mut hex, "{b:02x}");
        }
        hex
    }

    /// Return a structured snapshot with deterministic revision and addressable IDs.
    pub fn inspect(&self) -> ProjectSnapshot {
        let info = self.info();
        let fps = info.fps();
        let mut asset_map: HashMap<PathBuf, String> = HashMap::new();
        let mut assets = Vec::new();
        let mut tracks = Vec::with_capacity(self.tracks.len());
        let mut clip_counter = 0usize;
        let mut missing_seen = HashSet::new();
        let mut missing_media = Vec::new();

        for (lane, track) in self.tracks.iter().enumerate() {
            let mut clips = Vec::with_capacity(track.len());
            for (index, c) in track.iter().enumerate() {
                let exists = c.path.is_file();
                if !exists && missing_seen.insert(c.path.clone()) {
                    missing_media.push(c.path.clone());
                }
                let asset_id = if let Some(id) = asset_map.get(&c.path) {
                    id.clone()
                } else {
                    let id = format!("a{}", assets.len() + 1);
                    assets.push(AssetInfo {
                        id: id.clone(),
                        path: c.path.clone(),
                        exists,
                    });
                    asset_map.insert(c.path.clone(), id.clone());
                    id
                };
                clip_counter += 1;
                clips.push(ClipSnapshot {
                    id: format!("c{clip_counter}"),
                    track: lane + 1,
                    index,
                    asset_id,
                    path: c.path.clone(),
                    exists,
                    at: c.at,
                    end: c.end(),
                    source: c.source,
                    source_end: c.source.saturating_add(c.length),
                    length: c.length,
                    start_sec: frames_to_sec(c.at, fps),
                    end_sec: frames_to_sec(c.end(), fps),
                    duration_sec: frames_to_sec(c.length, fps),
                    gain: c.gain,
                    muted: c.muted,
                    opacity: c.opacity,
                    rect: c.rect,
                    turn: c.turn,
                    degrees: u16::from(c.turn) * 90,
                    audio_only: c.audio_only,
                    ducked: c.is_ducked(),
                    envelope_points: c.envelope.len(),
                });
            }
            tracks.push(TrackSnapshot {
                track: lane + 1,
                clips,
            });
        }

        let captions: Vec<CaptionSnapshot> = self
            .captions
            .iter()
            .enumerate()
            .map(|(index, cap)| CaptionSnapshot {
                id: format!("cap{}", index + 1),
                index,
                at: cap.at,
                end: cap.end(),
                length: cap.length,
                start_sec: frames_to_sec(cap.at, fps),
                end_sec: frames_to_sec(cap.end(), fps),
                text: cap.text.clone(),
            })
            .collect();

        ProjectSnapshot {
            revision: self.revision(),
            size: self.size,
            rate: self.rate,
            fps,
            frames: info.frames,
            duration_sec: frames_to_sec(info.frames, fps),
            track_count: self.tracks.len(),
            clip_count: clip_counter,
            caption_count: captions.len(),
            captions_visible: !self.hide_captions,
            missing_media,
            assets,
            tracks,
            captions,
        }
    }

    /// Read captions across the whole timeline or projected onto a single clip's source range.
    pub fn inspect_transcript(&self, clip_id: Option<&str>) -> Result<TranscriptSnapshot> {
        let snap = self.inspect();
        let fps = snap.fps;
        let clip_filter = if let Some(id) = clip_id {
            Some(
                snap.tracks
                    .iter()
                    .flat_map(|t| t.clips.iter())
                    .find(|c| c.id == id)
                    .with_context(|| format!("Unknown clip ID: {id}"))?,
            )
        } else {
            None
        };
        let mut cues = Vec::new();
        for cap in &snap.captions {
            if let Some(clip) = clip_filter {
                if cap.end <= clip.at || cap.at >= clip.end {
                    continue;
                }
                let overlap_start = cap.at.max(clip.at);
                let overlap_end = cap.end.min(clip.end);
                let src_start = clip.source + (overlap_start - clip.at);
                let src_end = clip.source + (overlap_end - clip.at);
                cues.push(TranscriptCue {
                    id: cap.id.clone(),
                    index: cap.index,
                    at: cap.at,
                    end: cap.end,
                    length: cap.length,
                    start_sec: cap.start_sec,
                    end_sec: cap.end_sec,
                    text: cap.text.clone(),
                    clip_source_start: Some(src_start),
                    clip_source_end: Some(src_end),
                    clip_source_start_sec: Some(frames_to_sec(src_start, fps)),
                    clip_source_end_sec: Some(frames_to_sec(src_end, fps)),
                });
            } else {
                cues.push(TranscriptCue {
                    id: cap.id.clone(),
                    index: cap.index,
                    at: cap.at,
                    end: cap.end,
                    length: cap.length,
                    start_sec: cap.start_sec,
                    end_sec: cap.end_sec,
                    text: cap.text.clone(),
                    clip_source_start: None,
                    clip_source_end: None,
                    clip_source_start_sec: None,
                    clip_source_end_sec: None,
                });
            }
        }
        Ok(TranscriptSnapshot {
            revision: snap.revision,
            captions_visible: snap.captions_visible,
            clip_id: clip_id.map(str::to_string),
            captions: cues,
        })
    }

    /// Validate `baseRevision` and apply all patch operations transactionally on a clone.
    pub fn apply_patch(&self, patch: &Patch) -> Result<PatchOutcome> {
        let base_revision = self.revision();
        ensure!(
            patch.base_revision == base_revision,
            "Revision mismatch: expected {}, found {}",
            patch.base_revision,
            base_revision
        );
        ensure!(
            !patch.operations.is_empty() && patch.operations.len() <= MAX_PATCH_OPERATIONS,
            "Expected 1 to {MAX_PATCH_OPERATIONS} patch operations"
        );

        let initial_snap = self.inspect();
        let mut draft = self.clone();
        let mut clip_ids: Vec<Vec<String>> = initial_snap
            .tracks
            .iter()
            .map(|t| t.clips.iter().map(|c| c.id.clone()).collect())
            .collect();
        let mut caption_ids: Vec<String> =
            initial_snap.captions.iter().map(|c| c.id.clone()).collect();
        let mut assets: HashMap<String, PathBuf> = initial_snap
            .assets
            .iter()
            .map(|a| (a.id.clone(), a.path.clone()))
            .collect();

        let mut used_clip_ids: HashSet<String> = clip_ids.iter().flatten().cloned().collect();
        let mut used_caption_ids: HashSet<String> = caption_ids.iter().cloned().collect();
        let mut clip_counter = used_clip_ids.len();
        let mut caption_counter = used_caption_ids.len();

        for (id, raw_path) in &patch.assets {
            validate_custom_id(id)?;
            ensure!(
                !assets.contains_key(id),
                "Duplicate asset ID in patch: {id}"
            );
            assets.insert(id.clone(), raw_path.clone());
        }

        let mut focus: Option<(usize, u32)> = None;
        let mut touched_audio = false;

        for (step, op) in patch.operations.iter().enumerate() {
            let result: Result<()> = (|| {
                match op {
                    Operation::Split {
                        clip_id,
                        at,
                        right_id,
                    } => {
                        let (lane, index) = find_clip_by_id(&clip_ids, clip_id)?;
                        let clip = &draft.tracks[lane][index];
                        ensure!(
                            *at > clip.at && *at < clip.end(),
                            "Split frame {at} must lie strictly inside clip {clip_id} ({}..{})",
                            clip.at,
                            clip.end()
                        );
                        let new_right_id = register_custom_or_auto_id(
                            right_id.as_deref(),
                            "c",
                            &mut clip_counter,
                            &mut used_clip_ids,
                        )?;
                        draft.edit(lane, *at, Edit::Split)?;
                        clip_ids[lane].insert(index + 1, new_right_id);
                        focus = Some((lane, *at));
                    }
                    Operation::Join { clip_id } => {
                        let (lane, index) = find_clip_by_id(&clip_ids, clip_id)?;
                        let at = draft.tracks[lane][index].at;
                        ensure!(
                            index + 1 < draft.tracks[lane].len(),
                            "Clip {clip_id} has no following clip to join"
                        );
                        draft.edit(lane, at, Edit::Join)?;
                        let removed_id = clip_ids[lane].remove(index + 1);
                        used_clip_ids.remove(&removed_id);
                        focus = Some((lane, at));
                    }
                    Operation::Trim {
                        clip_id,
                        skip,
                        length,
                    } => {
                        let (lane, index) = find_clip_by_id(&clip_ids, clip_id)?;
                        let at = draft.tracks[lane][index].at;
                        draft.edit(
                            lane,
                            at,
                            Edit::Trim {
                                skip: *skip,
                                length: *length,
                            },
                        )?;
                        let new_at = draft.tracks[lane][index].at;
                        focus = Some((lane, new_at));
                    }
                    Operation::SetClipRange {
                        clip_id,
                        at,
                        source,
                        length,
                    } => {
                        let (lane, index) = find_clip_by_id(&clip_ids, clip_id)?;
                        ensure!(
                            *length > 0
                                && at.checked_add(*length).is_some()
                                && source.checked_add(*length).is_some(),
                            "Invalid frame range"
                        );
                        let mut clip = draft.tracks[lane].remove(index);
                        let id = clip_ids[lane].remove(index);
                        clip.at = *at;
                        clip.source = *source;
                        clip.length = *length;
                        let dest_idx =
                            insert_clip_with_id(&mut draft, &mut clip_ids, lane, clip, id)?;
                        draft.verify_clip_media(&draft.tracks[lane][dest_idx])?;
                        draft.validate()?;
                        focus = Some((lane, *at));
                    }
                    Operation::Remove { clip_id } => {
                        let (lane, index) = find_clip_by_id(&clip_ids, clip_id)?;
                        let at = draft.tracks[lane][index].at;
                        draft.edit(lane, at, Edit::Remove)?;
                        let removed_id = clip_ids[lane].remove(index);
                        used_clip_ids.remove(&removed_id);
                        focus = Some((lane, at));
                    }
                    Operation::RippleDelete { clip_id } => {
                        let (lane, index) = find_clip_by_id(&clip_ids, clip_id)?;
                        let at = draft.tracks[lane][index].at;
                        draft.edit(lane, at, Edit::RippleDelete)?;
                        let removed_id = clip_ids[lane].remove(index);
                        used_clip_ids.remove(&removed_id);
                        focus = Some((lane, at));
                    }
                    Operation::MoveClip { clip_id, track, at } => {
                        let dest_lane = track.checked_sub(1).context("Tracks start at 1")?;
                        ensure!(dest_lane < MAX_TRACKS, "Track outside project limit");
                        let (lane, index) = find_clip_by_id(&clip_ids, clip_id)?;
                        let orig_at = draft.tracks[lane][index].at;
                        let id = clip_ids[lane].remove(index);
                        draft.edit(
                            lane,
                            orig_at,
                            Edit::Move {
                                lane: dest_lane,
                                at: *at,
                            },
                        )?;
                        let dest_idx = draft.tracks[dest_lane]
                            .iter()
                            .position(|c| c.at == *at)
                            .context("Moved clip missing")?;
                        sync_id_insert(&mut clip_ids, dest_lane, dest_idx, id);
                        focus = Some((dest_lane, *at));
                    }
                    Operation::Rotate {
                        clip_id,
                        quarter_turns,
                    } => {
                        let (lane, index) = find_clip_by_id(&clip_ids, clip_id)?;
                        let clip = &mut draft.tracks[lane][index];
                        ensure!(!clip.audio_only, "Cannot rotate an audio-only clip");
                        let at = clip.at;
                        if let Some(turns) = quarter_turns {
                            ensure!(*turns < 4, "quarterTurns must be 0..=3");
                            clip.turn = *turns;
                            draft.validate()?;
                        } else {
                            draft.edit(lane, at, Edit::Rotate)?;
                        }
                        focus = Some((lane, at));
                    }
                    Operation::SetLevels {
                        clip_id,
                        gain,
                        opacity,
                    } => {
                        let (lane, index) = find_clip_by_id(&clip_ids, clip_id)?;
                        let clip = &draft.tracks[lane][index];
                        let at = clip.at;
                        let next_gain = gain.unwrap_or(clip.gain);
                        let next_opacity = opacity.unwrap_or(clip.opacity);
                        draft.edit(
                            lane,
                            at,
                            Edit::Levels {
                                gain: next_gain,
                                opacity: next_opacity,
                            },
                        )?;
                        focus = Some((lane, at));
                    }
                    Operation::SetMute { clip_id, muted } => {
                        let (lane, index) = find_clip_by_id(&clip_ids, clip_id)?;
                        let clip = &mut draft.tracks[lane][index];
                        let at = clip.at;
                        match muted {
                            Some(m) => clip.muted = *m,
                            None => draft.edit(lane, at, Edit::ToggleMute)?,
                        }
                        focus = Some((lane, at));
                    }
                    Operation::SetRect { clip_id, rect } => {
                        let (lane, index) = find_clip_by_id(&clip_ids, clip_id)?;
                        let at = draft.tracks[lane][index].at;
                        draft.tracks[lane][index].rect = *rect;
                        draft.validate()?;
                        focus = Some((lane, at));
                    }
                    Operation::ArrangeGrid => {
                        let n = draft.tracks.len();
                        for (i, track) in draft.tracks.iter_mut().enumerate() {
                            for c in track.iter_mut().filter(|c| !c.audio_only) {
                                c.rect = Project::grid_rect(n, i);
                                c.opacity = 1.0;
                            }
                        }
                        draft.validate()?;
                    }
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
                    } => {
                        let resolved =
                            resolve_asset_path(&assets, asset_id.as_deref(), path.as_deref())?;
                        ensure!(resolved.is_file(), "Missing media: {}", resolved.display());
                        let is_audio = audio_only.unwrap_or(false);
                        let lane = match track {
                            Some(t) => t.checked_sub(1).context("Tracks start at 1")?,
                            None => draft.tracks.len(),
                        };
                        ensure!(lane < MAX_TRACKS, "Track outside project limit");
                        let at_frame = match at {
                            None => 0,
                            Some(ClipPlacement::Frame(f)) => *f,
                            Some(ClipPlacement::Keyword(kw)) if kw == "end" => draft
                                .tracks
                                .get(lane)
                                .and_then(|t| t.last())
                                .map_or(0, Clip::end),
                            Some(ClipPlacement::Keyword(other)) => {
                                bail!("Invalid clip placement '{other}', expected frame or 'end'")
                            }
                        };
                        let source_frame = source.unwrap_or(0);
                        let clip_length = match length {
                            Some(l) => *l,
                            None if !is_audio => {
                                let info = Decoder::open(&resolved)?.info();
                                info.frames
                                    .checked_sub(source_frame)
                                    .filter(|&l| l > 0)
                                    .context("Source offset exceeds video length")?
                            }
                            None => draft
                                .info()
                                .frames
                                .checked_sub(at_frame)
                                .filter(|&l| l > 0)
                                .context("Audio clip starts past end of project")?,
                        };
                        let new_id = register_custom_or_auto_id(
                            id.as_deref(),
                            "c",
                            &mut clip_counter,
                            &mut used_clip_ids,
                        )?;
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
                            envelope: Vec::new(),
                        };
                        let idx =
                            insert_clip_with_id(&mut draft, &mut clip_ids, lane, clip, new_id)?;
                        draft.validate()?;
                        draft.verify_clip_media(&draft.tracks[lane][idx])?;
                        if is_audio {
                            touched_audio = true;
                        }
                        focus = Some((lane, at_frame));
                    }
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
                    } => {
                        let resolved =
                            resolve_asset_path(&assets, asset_id.as_deref(), path.as_deref())?;
                        ensure!(resolved.is_file(), "Missing media: {}", resolved.display());
                        let at_frame = at.unwrap_or(0);
                        let source_frame = source.unwrap_or(0);
                        let fit_mode = fit.unwrap_or_default();
                        let clip_length = match (fit_mode, length) {
                            (MusicFit::Explicit, Some(l)) => *l,
                            (MusicFit::Explicit, None) => {
                                bail!("fit='explicit' requires length")
                            }
                            (MusicFit::TrimToProject, Some(l)) => {
                                let remaining = draft
                                    .info()
                                    .frames
                                    .checked_sub(at_frame)
                                    .filter(|&r| r > 0)
                                    .context("Music starts past end of project")?;
                                (*l).min(remaining)
                            }
                            (MusicFit::TrimToProject, None) => draft
                                .info()
                                .frames
                                .checked_sub(at_frame)
                                .filter(|&r| r > 0)
                                .context("Music starts past end of project")?,
                            (MusicFit::Source, Some(l)) => *l,
                            (MusicFit::Source, None) => {
                                let mut samples = 0usize;
                                let probe_limit = sample_at(
                                    draft.info().frames.saturating_add(1),
                                    draft.info(),
                                    EXPORT_RATE,
                                )
                                .max(EXPORT_RATE as usize);
                                crate::audio::input::decode(
                                    &resolved,
                                    EXPORT_RATE,
                                    probe_limit,
                                    |chunk| {
                                        samples += chunk.len();
                                        Ok(())
                                    },
                                )?;
                                let fps = draft.info().fps();
                                let total_frames = ((samples as f64 / f64::from(EXPORT_RATE)) * fps)
                                    .floor()
                                    as u32;
                                total_frames
                                    .checked_sub(source_frame)
                                    .filter(|&l| l > 0)
                                    .context("Music source has no samples at offset")?
                            }
                        };
                        let lane = match track {
                            Some(t) => t.checked_sub(1).context("Tracks start at 1")?,
                            None => find_empty_audio_lane(
                                &draft,
                                at_frame,
                                at_frame.saturating_add(clip_length),
                            )
                            .context("Maximum of 16 tracks reached")?,
                        };
                        let new_id = register_custom_or_auto_id(
                            id.as_deref(),
                            "c",
                            &mut clip_counter,
                            &mut used_clip_ids,
                        )?;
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
                            envelope: Vec::new(),
                        };
                        let idx =
                            insert_clip_with_id(&mut draft, &mut clip_ids, lane, clip, new_id)?;
                        draft.validate()?;
                        draft.verify_clip_media(&draft.tracks[lane][idx])?;
                        touched_audio = true;
                        focus = Some((lane, at_frame));
                    }
                    Operation::ReplaceAudio {
                        clip_id,
                        id,
                        asset_id,
                        path,
                        source,
                        gain,
                    } => {
                        let (lane, index) = find_clip_by_id(&clip_ids, clip_id)?;
                        let resolved =
                            resolve_asset_path(&assets, asset_id.as_deref(), path.as_deref())?;
                        ensure!(resolved.is_file(), "Missing media: {}", resolved.display());
                        let is_audio_only = draft.tracks[lane][index].audio_only;
                        if is_audio_only {
                            let clip = &mut draft.tracks[lane][index];
                            let at = clip.at;
                            clip.path = resolved;
                            if let Some(s) = source {
                                clip.source = *s;
                            }
                            if let Some(g) = gain {
                                clip.gain = *g;
                            }
                            clip.envelope.clear();
                            draft.validate()?;
                            draft.verify_clip_media(&draft.tracks[lane][index])?;
                            touched_audio = true;
                            focus = Some((lane, at));
                        } else {
                            let target_at = draft.tracks[lane][index].at;
                            let target_len = draft.tracks[lane][index].length;
                            let target_end = draft.tracks[lane][index].end();
                            let prev_gain = draft.tracks[lane][index].gain;
                            let dest_lane = draft
                                .find_detach_lane(lane, target_at, target_end)
                                .context("Maximum of 16 tracks reached")?;
                            let new_id = register_custom_or_auto_id(
                                id.as_deref(),
                                "c",
                                &mut clip_counter,
                                &mut used_clip_ids,
                            )?;
                            // Silence source mix by default to prevent audio doubling.
                            let video = &mut draft.tracks[lane][index];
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
                                envelope: Vec::new(),
                            };
                            let idx = insert_clip_with_id(
                                &mut draft,
                                &mut clip_ids,
                                dest_lane,
                                audio_clip,
                                new_id,
                            )?;
                            draft.validate()?;
                            draft.verify_clip_media(&draft.tracks[dest_lane][idx])?;
                            touched_audio = true;
                            focus = Some((dest_lane, target_at));
                        }
                    }
                    Operation::DetachAudio { clip_id, audio_id } => {
                        let (lane, index) = find_clip_by_id(&clip_ids, clip_id)?;
                        let at = draft.tracks[lane][index].at;
                        let new_id = register_custom_or_auto_id(
                            audio_id.as_deref(),
                            "c",
                            &mut clip_counter,
                            &mut used_clip_ids,
                        )?;
                        let dest_lane = draft.detach_audio_checked(lane, at)?;
                        let dest_idx = draft.tracks[dest_lane]
                            .iter()
                            .position(|c| c.at == at)
                            .context("Detached audio clip missing")?;
                        sync_id_insert(&mut clip_ids, dest_lane, dest_idx, new_id);
                        touched_audio = true;
                        focus = Some((dest_lane, at));
                    }
                    Operation::DuckMusic {
                        clip_id,
                        reduction_db,
                    } => {
                        let (lane, index) = find_clip_by_id(&clip_ids, clip_id)?;
                        let at = draft.tracks[lane][index].at;
                        let db = reduction_db.unwrap_or(DEFAULT_REDUCTION_DB);
                        draft.duck_clip(lane, at, db)?;
                        focus = Some((lane, at));
                    }
                    Operation::UnduckMusic { clip_id } => {
                        let (lane, index) = find_clip_by_id(&clip_ids, clip_id)?;
                        let at = draft.tracks[lane][index].at;
                        draft.edit(lane, at, Edit::ClearEnvelope)?;
                        focus = Some((lane, at));
                    }
                    Operation::SetEnvelopePoint { clip_id, at, gain } => {
                        let (lane, index) = find_clip_by_id(&clip_ids, clip_id)?;
                        let clip_at = draft.tracks[lane][index].at;
                        draft.edit(
                            lane,
                            clip_at,
                            Edit::SetEnvelopePoint {
                                at: *at,
                                gain: *gain,
                            },
                        )?;
                        focus = Some((lane, (*at).min(draft.tracks[lane][index].end() - 1)));
                    }
                    Operation::AddCaption {
                        id,
                        at,
                        length,
                        text,
                    } => {
                        let new_id = register_custom_or_auto_id(
                            id.as_deref(),
                            "cap",
                            &mut caption_counter,
                            &mut used_caption_ids,
                        )?;
                        let idx = draft.add_caption(*at, *length, text)?;
                        caption_ids.insert(idx, new_id);
                        focus = focus.or(Some((0, *at)));
                    }
                    Operation::EditCaption { caption_id, text } => {
                        let idx = find_caption_by_id(&caption_ids, caption_id)?;
                        draft.set_caption_text(idx, text)?;
                    }
                    Operation::RetimeCaption {
                        caption_id,
                        at,
                        length,
                    } => {
                        let idx = find_caption_by_id(&caption_ids, caption_id)?;
                        let frame = draft.captions[idx].at;
                        let dest = draft.retime_caption_at(frame, *at, *length)?;
                        let id = caption_ids.remove(idx);
                        caption_ids.insert(dest, id);
                    }
                    Operation::RemoveCaption { caption_id } => {
                        let idx = find_caption_by_id(&caption_ids, caption_id)?;
                        draft.remove_caption_index(idx)?;
                        let removed_id = caption_ids.remove(idx);
                        used_caption_ids.remove(&removed_id);
                    }
                    Operation::ClearCaptions => {
                        draft.clear_captions();
                        caption_ids.clear();
                        used_caption_ids.clear();
                    }
                    Operation::ImportSrt { asset_id, path } => {
                        let resolved =
                            resolve_asset_path(&assets, asset_id.as_deref(), path.as_deref())?;
                        draft.import_srt(&resolved)?;
                        caption_ids.clear();
                        used_caption_ids.clear();
                        caption_counter = 0;
                        for _ in 0..draft.captions.len() {
                            caption_ids.push(next_free_id(
                                "cap",
                                &mut caption_counter,
                                &mut used_caption_ids,
                            ));
                        }
                    }
                    Operation::SetCaptionsVisible { visible } => {
                        draft.hide_captions = !visible;
                    }
                    Operation::RelinkMedia {
                        target,
                        replacement_path,
                    } => {
                        draft.relink(target, replacement_path)?;
                    }
                }
                Ok(())
            })();
            result.with_context(|| {
                format!("Operation {} ({}) failed", step + 1, operation_label(op))
            })?;
        }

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
            applied: patch.operations.len(),
            focus,
            clip_aliases,
        })
    }
}

fn thumbnail_dimensions(project_size: [u32; 2], max_edge: Option<u32>) -> Result<[u32; 2]> {
    let Some(edge) = max_edge else {
        return Ok(project_size);
    };
    ensure!(
        (MIN_THUMBNAIL_EDGE..=MAX_THUMBNAIL_EDGE).contains(&edge),
        "maxEdge must be between {MIN_THUMBNAIL_EDGE} and {MAX_THUMBNAIL_EDGE}"
    );
    let [w, h] = project_size;
    let longest = w.max(h);
    if longest <= edge {
        return Ok(project_size);
    }
    let scale = f64::from(edge) / f64::from(longest);
    let tw = ((f64::from(w) * scale).round() as u32 & !1).max(2);
    let th = ((f64::from(h) * scale).round() as u32 & !1).max(2);
    Ok([tw, th])
}

/// Render a full-canvas or isolated clip thumbnail PNG to a new non-clobbering path.
pub fn render_thumbnail_png(
    project: &Project,
    req: &ThumbnailRequest,
    out_path: &Path,
) -> Result<ThumbnailArtifact> {
    let dest = ensure_new_file_with_ext(out_path, "png")?;
    let target_size = thumbnail_dimensions(project.size, req.max_edge)?;
    let (render_project, timeline_frame, isolated, clip_id_out) =
        if let Some(id) = req.clip_id.as_deref() {
            let snap = project.inspect();
            let clip_info = snap
                .tracks
                .iter()
                .flat_map(|t| t.clips.iter())
                .find(|c| c.id == id)
                .with_context(|| format!("Unknown clip ID: {id}"))?;
            ensure!(
                !clip_info.audio_only,
                "Cannot render a video thumbnail for audio-only clip {id}"
            );
            let offset = req.offset_frames.unwrap_or(clip_info.length / 2);
            ensure!(
                offset < clip_info.length,
                "offsetFrames {offset} exceeds clip {id} length {}",
                clip_info.length
            );
            let frame = clip_info.at + offset;
            let is_isolated = req.isolated.unwrap_or(true);
            if is_isolated {
                let clip = &project.tracks[clip_info.track - 1][clip_info.index];
                let single = Project {
                    version: 1,
                    size: project.size,
                    rate: project.rate,
                    tracks: vec![vec![Clip {
                        rect: [0.0, 0.0, 1.0, 1.0],
                        opacity: 1.0,
                        ..clip.clone()
                    }]],
                    captions: project.captions.clone(),
                    hide_captions: project.hide_captions,
                };
                single.check_media()?;
                (single, frame, true, Some(id.to_string()))
            } else {
                project.check_media()?;
                (project.clone(), frame, false, Some(id.to_string()))
            }
        } else {
            project.check_media()?;
            let frame = req.frame.unwrap_or(0);
            ensure!(
                frame < project.info().frames,
                "Frame {frame} outside project (0..{})",
                project.info().frames
            );
            (project.clone(), frame, false, None)
        };

    let gpu = gpu::Gpu::new(&gpu::instance(), render_project.info(), None)?;
    let target = gpu.target_size(target_size);
    let view = target.create_view(&Default::default());
    let mut comp = Compositor::new(gpu);
    comp.prepare(&render_project, timeline_frame)?;
    comp.draw(&view, target_size, true)?;
    let bytes = comp.gpu.readback(&target)?;

    let parent = dest.parent().unwrap();
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    {
        let mut encoder = png::Encoder::new(&mut temp, target_size[0], target_size[1]);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&bytes)?;
        writer.finish()?;
    }
    let file_bytes = std::fs::read(temp.path())?;
    let sha256 = sha256_hex(&file_bytes);
    temp.persist_noclobber(&dest)
        .with_context(|| format!("Cannot write thumbnail to {}", dest.display()))?;
    Ok(ThumbnailArtifact {
        path: dest,
        width: target_size[0],
        height: target_size[1],
        frame: timeline_frame,
        clip_id: clip_id_out,
        isolated,
        sha256,
    })
}

/// Export a short listening sample `[start_frame, end_frame)` as stereo 48 kHz PCM16 WAV.
pub fn render_audio_sample_wav(
    project: &Project,
    start_frame: u32,
    end_frame: u32,
    out_path: &Path,
) -> Result<AudioSampleArtifact> {
    let dest = ensure_new_file_with_ext(out_path, "wav")?;
    project.check_media()?;
    let info = project.info();
    ensure!(
        start_frame < end_frame && end_frame <= info.frames,
        "Audio sample range {start_frame}..{end_frame} outside project (0..{})",
        info.frames
    );
    let duration_sec = f64::from(end_frame - start_frame) / info.fps();
    ensure!(
        duration_sec <= MAX_AUDIO_SAMPLE_SECONDS + 1e-6,
        "Audio sample exceeds {MAX_AUDIO_SAMPLE_SECONDS:.0} s limit (got {duration_sec:.2} s)"
    );
    let mix = TimelineMix::open(project, EXPORT_RATE)?;
    let stereo_frames = mix.export_frames(project, start_frame, end_frame, &dest)?;
    Ok(AudioSampleArtifact {
        path: dest,
        sample_rate: EXPORT_RATE,
        channels: 2,
        start_frame,
        end_frame,
        duration_sec: (duration_sec * 1000.0).round() / 1000.0,
        stereo_frames,
    })
}

fn next_preview_file(dir: &Path, stem: &str, ext: &str) -> Result<PathBuf> {
    for n in 1..=9999 {
        let name = if n == 1 {
            format!("{stem}.{ext}")
        } else {
            format!("{stem}-{n}.{ext}")
        };
        let candidate = dir.join(name);
        if !candidate.try_exists()? {
            return Ok(candidate);
        }
    }
    bail!("Too many preview files in {}", dir.display())
}

/// Validate a patch against `project_path` without modifying the source project,
/// optionally writing a new preview `.rvt`, thumbnail PNGs, and a listening WAV sample.
pub fn propose_edits(
    project_path: &Path,
    patch: &Patch,
    preview_project_path: Option<&Path>,
    preview_dir: Option<&Path>,
    preview_frames: &[ThumbnailRequest],
    preview_audio: Option<&AudioPreviewRequest>,
) -> Result<ProposalSummary> {
    let source_canon = project_path.canonicalize()?;
    ensure!(
        preview_frames.len() <= MAX_PREVIEW_FRAMES,
        "At most {MAX_PREVIEW_FRAMES} preview frames are allowed per proposal"
    );
    if let Some(p) = preview_project_path {
        let dest_canon = ensure_new_file_with_ext(p, "rvt")?;
        ensure!(
            dest_canon != source_canon,
            "propose_edits cannot overwrite the active project file"
        );
    }
    let artifact_dir = if let Some(dir) = preview_dir {
        ensure!(
            dir.is_dir(),
            "Preview directory does not exist: {}",
            dir.display()
        );
        dir.canonicalize()?
    } else {
        source_canon.parent().unwrap().to_path_buf()
    };

    let project = Project::open_allowing_missing(&source_canon)?;
    let outcome = project.apply_patch(patch)?;
    let ops_summary: Vec<String> = patch.operations.iter().map(operation_label).collect();

    let saved_preview = if let Some(p) = preview_project_path {
        let dest = ensure_new_file_with_ext(p, "rvt")?;
        outcome.project.save(&dest, false)?;
        Some(dest)
    } else {
        None
    };

    let mut thumbnails = Vec::with_capacity(preview_frames.len());
    for (idx, req) in preview_frames.iter().enumerate() {
        let mut resolved_req = req.clone();
        if let Some(id) = resolved_req.clip_id.as_deref()
            && let Some(canonical) = outcome.clip_aliases.get(id)
        {
            resolved_req.clip_id = Some(canonical.clone());
        }
        let frame_hint = resolved_req.frame.unwrap_or(0);
        let stem = format!("proposal-preview-{}-{frame_hint}", idx + 1);
        let out = next_preview_file(&artifact_dir, &stem, "png")?;
        thumbnails.push(render_thumbnail_png(&outcome.project, &resolved_req, &out)?);
    }

    let audio_sample = if let Some(audio_req) = preview_audio {
        let out = match &audio_req.output_path {
            Some(p) => p.clone(),
            None => next_preview_file(
                &artifact_dir,
                &format!(
                    "proposal-audio-{}-{}",
                    audio_req.start_frame, audio_req.end_frame
                ),
                "wav",
            )?,
        };
        Some(render_audio_sample_wav(
            &outcome.project,
            audio_req.start_frame,
            audio_req.end_frame,
            &out,
        )?)
    } else {
        None
    };

    let snapshot = outcome.project.inspect();
    Ok(ProposalSummary {
        source_project: source_canon,
        base_revision: outcome.base_revision,
        proposed_revision: outcome.new_revision,
        applied: outcome.applied,
        operations_summary: ops_summary,
        preview_project_path: saved_preview,
        thumbnails,
        audio_sample,
        snapshot,
    })
}

/// Apply a revision-checked patch and write a new `.rvt` file by default.
pub fn apply_edits_to_disk(
    project_path: &Path,
    patch: &Patch,
    output_path: Option<&Path>,
    in_place: bool,
) -> Result<ApplySummary> {
    let source_canon = project_path.canonicalize()?;
    let dest = if in_place {
        source_canon.clone()
    } else if let Some(out) = output_path {
        let canon = ensure_new_file_with_ext(out, "rvt")?;
        ensure!(
            canon != source_canon,
            "Output matches source project; pass in_place=true to overwrite"
        );
        canon
    } else {
        default_patched_rvt_path(&source_canon)?
    };
    let project = Project::open_allowing_missing(&source_canon)?;
    let outcome = project.apply_patch(patch)?;
    outcome.project.save(&dest, in_place)?;
    let snapshot = outcome.project.inspect();
    Ok(ApplySummary {
        source_project: source_canon,
        output_path: canonical_target(&dest)?,
        in_place,
        base_revision: outcome.base_revision,
        new_revision: outcome.new_revision,
        applied: outcome.applied,
        snapshot,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Project {
        serde_json::from_str(
            r#"{
            "version":1,"size":[640,360],"rate":[30,1],
            "tracks":[[{"path":"a.mp4","at":0,"source":10,"length":90,
                "gain":1.0,"opacity":1.0,"rect":[0,0,1,1],"audio_only":false}]]
        }"#,
        )
        .unwrap()
    }

    #[test]
    fn revision_is_deterministic_and_normalizes_negative_zero() {
        let a = fixture();
        let mut b = fixture();
        b.tracks[0][0].rect[0] = -0.0;
        b.tracks[0][0].gain = 1.0;
        assert_eq!(a.revision(), b.revision());
        assert!(a.revision().starts_with("rev_"));
        assert_eq!(a.revision().len(), 36);

        b.tracks[0][0].gain = 0.5;
        assert_ne!(a.revision(), b.revision());
    }

    #[test]
    fn patch_tracks_stable_ids_across_split_captions_and_levels() -> Result<()> {
        let mut p = fixture();
        p.add_caption(0, 30, "Hello")?;
        let base_rev = p.revision();
        let patch = Patch {
            base_revision: base_rev.clone(),
            assets: BTreeMap::new(),
            operations: vec![
                Operation::Split {
                    clip_id: "c1".into(),
                    at: 45,
                    right_id: Some("part2".into()),
                },
                Operation::Rotate {
                    clip_id: "part2".into(),
                    quarter_turns: Some(1),
                },
                Operation::SetLevels {
                    clip_id: "c1".into(),
                    gain: Some(0.5),
                    opacity: None,
                },
                Operation::AddCaption {
                    id: Some("intro".into()),
                    at: 45,
                    length: 30,
                    text: "Second cue".into(),
                },
                Operation::EditCaption {
                    caption_id: "intro".into(),
                    text: "Updated cue".into(),
                },
                Operation::RetimeCaption {
                    caption_id: "intro".into(),
                    at: 40,
                    length: 40,
                },
            ],
        };
        // Wait: caption "cap1" spans 0..30 so retiming intro to 40..80 is valid.
        let out = p.apply_patch(&patch)?;
        assert_eq!(out.base_revision, base_rev);
        assert_ne!(out.new_revision, base_rev);
        assert_eq!(out.applied, 6);
        assert_eq!(out.project.tracks[0].len(), 2);
        assert_eq!(out.project.tracks[0][0].gain, 0.5);
        assert_eq!(out.project.tracks[0][1].turn, 1);
        assert_eq!(
            out.clip_aliases.get("part2").map(String::as_str),
            Some("c2")
        );
        assert_eq!(out.project.captions[1].at, 40);
        assert_eq!(out.project.captions[1].text, "Updated cue");

        // Original project was never mutated.
        assert_eq!(p.tracks[0].len(), 1);
        assert_eq!(p.captions.len(), 1);

        // Stale revision must be rejected.
        assert!(out.project.apply_patch(&patch).is_err());
        Ok(())
    }

    #[test]
    fn patch_rejects_invalid_ops_duplicates_and_oversized_batches() {
        let p = fixture();
        let rev = p.revision();

        let bad_split = Patch {
            base_revision: rev.clone(),
            assets: BTreeMap::new(),
            operations: vec![
                Operation::SetMute {
                    clip_id: "c1".into(),
                    muted: Some(true),
                },
                Operation::Split {
                    clip_id: "c1".into(),
                    at: 0,
                    right_id: None,
                },
            ],
        };
        let err = p.apply_patch(&bad_split).unwrap_err().to_string();
        assert!(err.contains("Operation 2"), "unexpected error: {err}");
        assert!(!p.tracks[0][0].muted);

        let dup_id = Patch {
            base_revision: rev.clone(),
            assets: BTreeMap::new(),
            operations: vec![Operation::Split {
                clip_id: "c1".into(),
                at: 30,
                right_id: Some("c1".into()),
            }],
        };
        assert!(p.apply_patch(&dup_id).is_err());

        let too_many = Patch {
            base_revision: rev,
            assets: BTreeMap::new(),
            operations: vec![
                Operation::SetCaptionsVisible { visible: true };
                MAX_PATCH_OPERATIONS + 1
            ],
        };
        assert!(p.apply_patch(&too_many).is_err());
    }

    #[test]
    fn default_patched_rvt_path_never_clobbers() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let src = dir.path().join("demo.rvt");
        std::fs::write(&src, "{}")?;
        let first = default_patched_rvt_path(&src)?;
        assert_eq!(first.file_name().unwrap(), "demo-edited.rvt");
        std::fs::write(&first, "{}")?;
        let second = default_patched_rvt_path(&src)?;
        assert_eq!(second.file_name().unwrap(), "demo-edited-2.rvt");
        Ok(())
    }

    #[test]
    fn inspect_transcript_projects_onto_clip_source_time() -> Result<()> {
        let mut p = fixture(); // clip c1: at=0, source=10, length=90
        p.add_caption(15, 30, "Line A")?;
        p.add_caption(100, 20, "Outside")?;
        let all = p.inspect_transcript(None)?;
        assert_eq!(all.captions.len(), 2);
        let projected = p.inspect_transcript(Some("c1"))?;
        assert_eq!(projected.captions.len(), 1);
        assert_eq!(projected.captions[0].clip_source_start, Some(25));
        assert_eq!(projected.captions[0].clip_source_end, Some(55));
        assert!(p.inspect_transcript(Some("missing")).is_err());
        Ok(())
    }
}
