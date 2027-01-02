mod captions;
use captions::ModelControls;
mod cut_preview;
mod diagnostics;
mod dialogue;
use dialogue::DialogueModelUi;
mod export;
mod history;
pub use diagnostics::stages;
use history::{Change, Direction, History, Position};
mod panel;
mod proxy_cache;
mod replay;
use diagnostics::{Mode, Trace};
pub(crate) mod scrub;
mod snap;
mod transcribe;
mod trim;
mod typeface;
mod view;
mod waveform;
use crate::gpu::{self, Gpu};
use anyhow::{Context, Result, bail, ensure};
use rust_video_engine::{
    audio::output::TimelineOutput,
    timeline::{Clip, Edit, Project, ProjectFile, video::Compositor},
};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use winit::{
    application::ApplicationHandler,
    dpi::LogicalSize,
    event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    keyboard::{KeyCode, ModifiersState, PhysicalKey},
    window::{CursorIcon, Window, WindowId},
};

const HELP: &str = "R  Rotate   |   D  Detach   |   K  Duck   |   V  Keep Voice   |   C  Captions   |   Cmd +/-  Zoom";
const MOVE_THRESHOLD_PX: f32 = 3.0;
const ZOOM_STEP: f64 = 1.4;
const AUTOSAVE_DELAY: Duration = Duration::from_millis(1500);
const TITLE_SAVED: &str = "Rust Video Engine | Timeline";
const TITLE_UNSAVED: &str = "Rust Video Engine | Timeline | Unsaved";

fn missing_note(project: &Project) -> String {
    let missing = project.missing_media();
    let Some(first) = missing.first() else {
        return HELP.into();
    };
    let name = first
        .file_name()
        .map(|s| typeface::ascii_label(&s.to_string_lossy()))
        .unwrap_or_else(|| "file".into());
    if missing.len() == 1 {
        format!("Missing media: {name}    |    Drop replacement file to relink or Delete clip")
    } else {
        format!(
            "Missing media: {name} (+{} more)    |    Drop replacement file to relink or Delete clip",
            missing.len() - 1
        )
    }
}

fn without_missing(project: &Project, missing: &HashSet<PathBuf>) -> Project {
    if missing.is_empty() {
        return project.clone();
    }
    let mut online = project.clone();
    for track in &mut online.tracks {
        track.retain(|c| !missing.contains(&c.path));
    }
    online
}

struct LevelDrag {
    kind: panel::SliderKind,
    lane: usize,
    frame: u32,
    clip_index: usize,
    preview: Project,
    value: f32,
}

impl LevelDrag {
    fn start(
        project: &Project,
        lane: usize,
        frame: u32,
        kind: panel::SliderKind,
        x: f32,
        width: f32,
    ) -> Option<Self> {
        let clip_index = project
            .tracks
            .get(lane)?
            .iter()
            .position(|c| c.contains(frame))?;
        let mut preview = project.clone();
        let value = panel::slider_value(width, kind, x);
        let clip = &mut preview.tracks[lane][clip_index];
        match kind {
            panel::SliderKind::Volume => clip.gain = value,
            panel::SliderKind::Opacity => clip.opacity = value,
        }
        Some(Self {
            kind,
            lane,
            frame,
            clip_index,
            preview,
            value,
        })
    }

    fn update(&mut self, x: f32, width: f32) -> bool {
        let next = panel::slider_value(width, self.kind, x);
        let clip = &mut self.preview.tracks[self.lane][self.clip_index];
        let slot = match self.kind {
            panel::SliderKind::Volume => &mut clip.gain,
            panel::SliderKind::Opacity => &mut clip.opacity,
        };
        if (*slot - next).abs() < 1e-4 && (self.value - next).abs() < 1e-4 {
            return false;
        }
        *slot = next;
        self.value = next;
        true
    }

    fn note(&self) -> String {
        let label = match self.kind {
            panel::SliderKind::Volume => "Volume",
            panel::SliderKind::Opacity => "Opacity",
        };
        format!(
            "{label} {:.0}%    |    Release to apply    |    Esc  Cancel",
            self.value * 100.
        )
    }
}

struct MoveDrag {
    from_lane: usize,
    clip_index: usize,
    initial_at: u32,
    grab_frame: u32,
    length: u32,
    origin_x: f32,
    scale: view::Scale,
    targets: Vec<u32>,
    dest_lane: usize,
    target_at: u32,
    snapped: Option<u32>,
    moved: bool,
}

impl MoveDrag {
    fn start(
        project: &Project,
        lane: usize,
        clip_index: usize,
        origin_x: f32,
        grab_frame: u32,
        scale: view::Scale,
        playhead: u32,
    ) -> Self {
        let clip = &project.tracks[lane][clip_index];
        Self {
            from_lane: lane,
            clip_index,
            initial_at: clip.at,
            grab_frame,
            length: clip.length,
            origin_x,
            scale,
            targets: snap::targets(project, playhead, Some((lane, clip_index))),
            dest_lane: lane,
            target_at: clip.at,
            snapped: None,
            moved: false,
        }
    }

    fn update(&mut self, x: f32, dest_lane: usize, snap_enabled: bool) -> bool {
        let dx = x - self.origin_x;
        if !self.moved && dx.abs() < MOVE_THRESHOLD_PX && dest_lane == self.from_lane {
            return false;
        }
        let raw_at = f64::from(self.initial_at) + f64::from(dx) / self.scale.px_per_frame;
        let (target_at, snapped) = if snap_enabled {
            snap::snap_clip(raw_at, self.length, &self.targets, self.scale.px_per_frame)
        } else {
            (raw_at.round().max(0.0) as u32, None)
        };
        let changed = !self.moved
            || self.dest_lane != dest_lane
            || self.target_at != target_at
            || self.snapped != snapped;
        self.moved = true;
        self.dest_lane = dest_lane;
        self.target_at = target_at;
        self.snapped = snapped;
        changed
    }

    fn note(&self, valid: bool) -> String {
        let status = if !valid {
            "    |    Overlaps clip"
        } else if self.snapped.is_some() {
            "    |    Snapped"
        } else {
            ""
        };
        format!(
            "Move clip    |    Track {}  Frame {}{status}    |    Alt  Bypass snap    |    Esc  Cancel",
            self.dest_lane + 1,
            self.target_at
        )
    }
}

#[derive(Default)]
enum Drag {
    #[default]
    Idle,
    Move(MoveDrag),
    Scroll(f32),
    Level(LevelDrag),
    Trim(trim::Trim),
}

impl Drag {
    fn active(&self) -> bool {
        !matches!(self, Self::Idle)
    }
    fn trim(&self) -> Option<&trim::Trim> {
        if let Self::Trim(t) = self {
            Some(t)
        } else {
            None
        }
    }
    fn level(&self) -> Option<&LevelDrag> {
        if let Self::Level(d) = self {
            Some(d)
        } else {
            None
        }
    }
    fn moving(&self) -> Option<&MoveDrag> {
        if let Self::Move(d) = self
            && d.moved
        {
            Some(d)
        } else {
            None
        }
    }
    fn preview<'a>(&'a self, project: &'a Project) -> &'a Project {
        match self {
            Self::Trim(t) => &t.preview,
            Self::Level(d) => &d.preview,
            _ => project,
        }
    }
}

struct Editor {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    video: Compositor,
    panel: panel::Panel,
    project: Project,
    file: ProjectFile,
    audio: Option<TimelineOutput>,
    start: Option<(u32, Instant)>,
    prepared: Option<u32>,
    paused_cost: Duration,
    replay: Option<replay::Replay>,
    replaying: bool,
    restored: u32,
    frame: u32,
    lane: usize,
    note: String,
    mouse: [f32; 2],
    scrub: Option<scrub::Scrub>,
    sample_after: Instant,
    drag: Drag,
    view: view::View,
    snap_enabled: bool,
    waveforms: Option<waveform::WaveformCache>,
    proxies: Option<proxy_cache::ProxyCache>,
    autosave_due: Option<Instant>,
    missing: HashSet<PathBuf>,
    captions_open: bool,
    captions_scroll: f32,
    caption_edit: Option<captions::CaptionEdit>,
    captions_panel: captions::CaptionsPanel,
    transcribe: Option<transcribe::Job>,
    whisper_lang: captions::WhisperLang,
    whisper_model: captions::ModelPreset,
    dialogue_job: Option<dialogue::Job>,
    dialogue_preview: Option<dialogue::AbPreview>,
    dialogue_model: rust_video_engine::dialogue::DialoguePreset,
    cut_preview: Option<cut_preview::CutPreview>,
    silence_preset: cut_preview::SilencePreset,
    export: Option<export::Job>,
    history: History,
    modifiers: ModifiersState,
    smoke: bool,
    mode: Mode,
    trace: Trace,
    times: Vec<(u32, Instant)>,
}

fn timeline_video(gpu: Gpu) -> Result<Compositor> {
    let count = match std::env::var("RVE_TIMELINE_NATIVE") {
        Ok(s) => s
            .parse()
            .context("Expected a native track count from 0 to 16")?,
        Err(std::env::VarError::NotPresent) => 0,
        Err(e) => return Err(e.into()),
    };
    Compositor::with_native_lanes(gpu, count)
}

mod session;
use session::Session;

impl Editor {
    fn open(el: &ActiveEventLoop, path: &Path, mode: Mode) -> Result<Self> {
        let smoke = mode != Mode::Preview;
        let Session {
            file,
            project,
            history,
            lane,
            frame,
            note: initial_note,
            missing,
        } = Session::open(path, smoke)?;
        mode.validate(&project)?;
        let title = if history.dirty(&project) {
            TITLE_UNSAVED
        } else {
            TITLE_SAVED
        };
        let window = Arc::new(
            el.create_window(
                Window::default_attributes()
                    .with_title(title)
                    .with_inner_size(LogicalSize::new(1000., 820.))
                    .with_min_inner_size(LogicalSize::new(800., 620.)),
            )?,
        );
        let ins = gpu::instance();
        let surface = ins.create_surface(window.clone())?;
        let gpu = Gpu::new(&ins, project.info(), Some(&surface))?;
        let size = window.inner_size();
        let mut config = surface
            .get_default_config(&gpu.adapter, size.width, size.height)
            .context("Unsupported timeline surface")?;
        config.format = gpu.format;
        if surface
            .get_capabilities(&gpu.adapter)
            .usages
            .contains(replay::COPIES)
        {
            config.usage |= replay::COPIES;
        }
        config.present_mode = wgpu::PresentMode::Fifo;
        surface.configure(&gpu.device, &config);
        if smoke {
            eprintln!(
                "Window pixels={}x{} scale={}",
                size.width,
                size.height,
                window.scale_factor()
            );
        }
        let panel = panel::Panel::new(&gpu, window.scale_factor());
        let captions_panel = captions::CaptionsPanel::new(&gpu);
        let captions_open = !smoke && !project.captions.is_empty();
        let mut video = timeline_video(gpu)?;
        video.measure = matches!(mode, Mode::Trace { .. });
        let (waveforms, proxies) = if mode == Mode::Preview {
            let mut cache = waveform::WaveformCache::new()?;
            cache.sync(&project);
            let mut pcache = proxy_cache::ProxyCache::from_env()?;
            if let Some(p) = &mut pcache {
                p.sync(&project);
            }
            (Some(cache), pcache)
        } else {
            (None, None)
        };
        let mut view = view::View::fit();
        view.ensure_visible(frame, project.info().frames);
        Ok(Self {
            mode,
            trace: Trace::default(),
            window,
            surface,
            config,
            video,
            panel,
            history,
            project,
            file,
            audio: None,
            start: None,
            prepared: None,
            paused_cost: Duration::ZERO,
            replay: None,
            replaying: false,
            restored: 0,
            frame,
            lane,
            note: initial_note,
            mouse: [0.; 2],
            scrub: None,
            sample_after: Instant::now(),
            drag: Drag::Idle,
            view,
            snap_enabled: true,
            waveforms,
            proxies,
            autosave_due: None,
            missing,
            captions_open,
            captions_scroll: 0.0,
            caption_edit: None,
            captions_panel,
            transcribe: None,
            whisper_lang: captions::WhisperLang::default(),
            whisper_model: captions::ModelPreset::default(),
            dialogue_job: None,
            dialogue_preview: None,
            dialogue_model: rust_video_engine::dialogue::DialoguePreset::default(),
            cut_preview: None,
            silence_preset: cut_preview::SilencePreset::default(),
            export: None,
            modifiers: ModifiersState::empty(),
            smoke,
            times: vec![],
        })
    }
    fn size(&self) -> [f32; 2] {
        let scale = self.window.scale_factor() as f32;
        [
            self.config.width as f32 / scale,
            self.config.height as f32 / scale,
        ]
    }
    fn active_project(&self) -> &Project {
        if self.drag.active() {
            return self.drag.preview(&self.project);
        }
        if let Some(cp) = &self.cut_preview
            && cp.matches(&self.project)
        {
            if cp.preview_cut {
                return &cp.project_after;
            }
            return &self.project;
        }
        &self.project
    }
    fn scale(&self) -> view::Scale {
        self.view
            .scale(self.active_project().info().frames, self.size()[0])
    }
    fn snap_active(&self) -> bool {
        self.snap_enabled && !self.modifiers.alt_key()
    }
    fn viewport(&self) -> [u32; 2] {
        let scale = self.window.scale_factor() as f32;
        let bar = (panel::height(self.active_project().tracks.len()) * scale) as u32;
        let sidebar = if self.captions_open && !self.smoke {
            (captions::sidebar_width(self.size()[0]) * scale).round() as u32
        } else {
            0
        };
        [
            self.config.width.saturating_sub(sidebar).max(1),
            self.config.height.saturating_sub(bar).max(1),
        ]
    }

    fn preview_project(&self) -> &Project {
        self.active_project()
    }
    fn prepare(&mut self, frame: u32) -> Result<()> {
        if self.replaying
            && self
                .replay
                .as_ref()
                .is_some_and(|r| r.picture(frame).is_some())
        {
            return Ok(());
        }
        if self.prepared != Some(frame) {
            let start = Instant::now();
            let active = if self.drag.active() {
                self.drag.preview(&self.project)
            } else if let Some(cp) = &self.cut_preview
                && cp.matches(&self.project)
                && cp.preview_cut
            {
                &cp.project_after
            } else {
                &self.project
            };
            let count = if self.start.is_some() {
                if !self.smoke && !self.missing.is_empty() {
                    let online = without_missing(active, &self.missing);
                    if frame < online.info().frames {
                        self.video.prepare_playback(&online, frame)?
                    } else {
                        self.video.clear();
                        0
                    }
                } else {
                    self.video.prepare_playback(active, frame)?
                }
            } else if !self.smoke && !self.missing.is_empty() {
                let online = without_missing(active, &self.missing);
                if frame < online.info().frames {
                    self.video.prepare(&online, frame)?
                } else {
                    self.video.clear();
                    0
                }
            } else {
                self.video.prepare(active, frame)?
            };
            self.paused_cost = if self.start.is_none() {
                start.elapsed()
            } else {
                Duration::ZERO
            };
            if self.video.measure {
                self.trace.prepare(start, self.video.stats, count);
            }
            if self.smoke {
                ensure!(count == self.project.tracks.len(), "Missing visible lane");
            }
            self.prepared = Some(frame);
        }
        Ok(())
    }
    fn present(&mut self) -> Result<Instant> {
        let pos = self.drag.trim().map_or(
            Position {
                lane: self.lane,
                frame: self.frame,
            },
            trim::Trim::position,
        );
        if self.scrub.is_none() {
            self.prepare(pos.frame)?;
        }
        let trim_note = self.drag.trim().map(trim::Trim::note);
        let level_note = self.drag.level().map(LevelDrag::note);
        let move_ghost = self.drag.moving().map(|d| {
            let valid = snap::move_valid(
                &self.project,
                d.from_lane,
                d.clip_index,
                d.dest_lane,
                d.target_at,
                d.length,
            );
            (
                panel::MoveGhost {
                    lane: d.dest_lane,
                    at: d.target_at,
                    length: d.length,
                    valid,
                },
                d.note(valid),
                d.snapped,
            )
        });
        let move_note = move_ghost.as_ref().map(|(_, n, _)| n.as_str());
        let snap_guide = self
            .drag
            .trim()
            .and_then(|t| t.snapped)
            .or_else(|| move_ghost.as_ref().and_then(|(_, _, s)| *s));
        let preview = self.scrub.as_ref().and_then(scrub::Scrub::image);
        let (video, shown, note) = match preview {
            Some((v, frame, true)) => (v, frame, "Proxy preview     |     Release for original"),
            Some((v, frame, false)) => {
                (v, frame, "Source preview     |     Release to set playhead")
            }
            None => (
                &self.video,
                pos.frame,
                trim_note
                    .as_deref()
                    .or(level_note.as_deref())
                    .or(move_note)
                    .unwrap_or(&self.note),
            ),
        };
        let acquire = self.video.measure.then(Instant::now);
        let output = match self.surface.get_current_texture() {
            Ok(frame) => frame,
            Err(wgpu::SurfaceError::Outdated | wgpu::SurfaceError::Lost) => {
                self.surface.configure(&self.video.gpu.device, &self.config);
                self.surface.get_current_texture()?
            }
            Err(e) => return Err(e.into()),
        };
        let view = output.texture.create_view(&Default::default());
        let draw = self.video.measure.then(Instant::now);
        let size = self.viewport();
        let cut_ui = self.cut_ui_state();
        let hide_captions = self.active_project().hide_captions;
        let live_caption_storage = self.caption_edit.as_ref().and_then(|ed| {
            if hide_captions {
                return None;
            }
            let (at, len) = ed.range;
            if shown >= at && shown < at.saturating_add(len) {
                let (display, _) = ed.display_text();
                Some(display)
            } else {
                None
            }
        });
        let caption_override = live_caption_storage
            .as_deref()
            .map(|text| (!text.trim().is_empty()).then_some(text));
        let replay = self
            .replay
            .as_mut()
            .filter(|_| self.replaying && self.scrub.is_none());
        if replay
            .as_ref()
            .is_some_and(|r| r.restore(&video.gpu, &output.texture, shown))
        {
            self.restored += 1;
        } else {
            video.draw_with_caption(&view, size, false, caption_override)?;
            if let Some(cache) = replay {
                cache.record(&video.gpu, &output.texture, shown);
            }
        }
        let panel = self.video.measure.then(Instant::now);
        let win_size = self.size();
        let scale_factor = self.window.scale_factor();
        if self.captions_open && self.mode.panel() && !self.smoke {
            let [win_w, win_h] = win_size;
            let sw = captions::sidebar_width(win_w);
            let active_proj = if self.drag.active() {
                self.drag.preview(&self.project)
            } else if let Some(cp) = &self.cut_preview
                && cp.matches(&self.project)
                && cp.preview_cut
            {
                &cp.project_after
            } else {
                &self.project
            };
            let sh = (win_h - panel::height(active_proj.tracks.len())).max(1.0);
            let max_sc = captions::max_scroll(active_proj, self.caption_edit.as_ref(), sw, sh);
            self.captions_scroll = self.captions_scroll.clamp(0.0, max_sc);
            let px_x = size[0] as f32;
            let px_w = self.config.width.saturating_sub(size[0]) as f32;
            let px_h = size[1] as f32;
            self.captions_panel.draw(
                &self.video.gpu,
                &view,
                [px_x, 0.0, px_w, px_h],
                [sw, sh],
                scale_factor,
                self.captions_scroll,
                shown,
                active_proj,
                self.caption_edit.as_ref(),
                captions::WhisperUiState {
                    lang: self.whisper_lang,
                    model: self.whisper_model,
                    active_progress: self.transcribe.as_ref().map(transcribe::Job::ui_progress),
                },
                cut_ui,
            );
        }
        if self.mode.panel() {
            let active_cp = self
                .cut_preview
                .as_ref()
                .filter(|cp| cp.matches(&self.project));
            let active_proj = if self.drag.active() {
                self.drag.preview(&self.project)
            } else if let Some(cp) = active_cp
                && cp.preview_cut
            {
                &cp.project_after
            } else {
                &self.project
            };
            let job_label = self.dialogue_job.as_ref().map(dialogue::Job::button_label);
            let dialogue_ui = if let Some(label) = job_label.as_deref() {
                Some(panel::DialogueUi {
                    label,
                    active: false,
                    running: true,
                    interactive: true,
                })
            } else if self
                .dialogue_preview
                .as_ref()
                .is_some_and(|ab| ab.matches_clip(&self.project, pos.lane, shown))
            {
                Some(panel::DialogueUi {
                    label: "Apply Voice",
                    active: true,
                    running: false,
                    interactive: true,
                })
            } else {
                None
            };
            let cut_overlay = active_cp.map(|cp| panel::CutOverlay {
                preview_cut: cp.preview_cut,
                ranges: &cp.ranges,
                seams: &cp.seams,
            });
            self.panel.draw(
                &self.video.gpu,
                &view,
                win_size,
                active_proj,
                panel::Status {
                    scale_override: self
                        .drag
                        .trim()
                        .map(|t| t.scale)
                        .or_else(|| self.drag.moving().map(|d| d.scale)),
                    view: self.view,
                    lane: pos.lane,
                    frame: shown,
                    playing: self.start.is_some(),
                    history: Some(&self.history),
                    snap_enabled: self.snap_enabled,
                    captions_open: self.captions_open,
                    snap_guide,
                    move_ghost: move_ghost.as_ref().map(|(g, _, _)| *g),
                    waveforms: self.waveforms.as_ref().map(panel::Waveforms::Cache),
                    missing: (!self.missing.is_empty()).then_some(&self.missing),
                    dialogue: dialogue_ui,
                    cut_preview: cut_overlay,
                    note,
                },
            );
        }
        let present = self.video.measure.then(Instant::now);
        self.window.pre_present_notify();
        output.present();
        let now = Instant::now();
        if let (Some(a), Some(b), Some(c), Some(d)) = (acquire, draw, panel, present) {
            self.trace.present(a, b, c, d, now);
        }
        Ok(now)
    }

    fn pause(&mut self) {
        self.replaying = false;
        if self.start.is_some() && matches!(self.mode, Mode::Resume { .. } | Mode::Soak(_)) {
            eprintln!("Rendered replay frames={}", self.restored);
        }
        self.restored = 0;
        self.start = None;
        if let Some(audio) = &self.audio {
            audio.pause();
        }
    }
    fn toggle(&mut self) -> Result<()> {
        if self.start.is_some() {
            self.pause();
            self.window.request_redraw();
            return Ok(());
        }
        self.sync_dialogue_preview_selection();
        if let Some(cp) = &self.cut_preview {
            if cp.matches(&self.project) {
                let (ws, we) = cp.active_window();
                if self.frame < ws || self.frame >= we {
                    self.frame = ws;
                    self.prepared = None;
                }
            } else {
                self.cut_preview = None;
                self.audio = None;
                self.prepared = None;
            }
        }
        if let Some(ab) = &self.dialogue_preview
            && ab.matches_clip(&self.project, self.lane, self.frame)
            && (self.frame < ab.start_frame || self.frame >= ab.end_frame)
        {
            self.frame = ab.start_frame;
        }
        let active_total = self.active_project().info().frames;
        if self.frame + 1 >= active_total {
            self.frame = 0;
        }
        if self.audio.is_none() && (self.smoke || std::env::var("RVE_AUDIO").as_deref() != Ok("0"))
        {
            let active_project = if let Some(cp) = &self.cut_preview
                && cp.matches(&self.project)
            {
                if cp.preview_cut {
                    &cp.project_after
                } else {
                    &self.project
                }
            } else {
                self.dialogue_preview
                    .as_ref()
                    .filter(|ab| ab.mode_b && ab.matches_clip(&self.project, self.lane, self.frame))
                    .map_or(&self.project, |ab| &ab.project_b)
            };
            if !self.smoke && !self.missing.is_empty() {
                let online = without_missing(active_project, &self.missing);
                if online
                    .tracks
                    .iter()
                    .flatten()
                    .any(|c| !c.muted && c.gain > 0.)
                    && online.info().frames > 0
                {
                    self.audio =
                        TimelineOutput::with_video(&online, false, || self.prepare(self.frame))?;
                }
            } else {
                let project = active_project.clone();
                self.audio =
                    TimelineOutput::with_video(&project, self.smoke, || self.prepare(self.frame))?;
            }
        }
        ensure!(!self.smoke || self.audio.is_some(), "Smoke needs audio");
        self.prepare(self.frame)?;
        let active_clone = self.active_project().clone();
        self.video.prime_start(&active_clone, self.frame);
        self.start = Some((self.frame, Instant::now()));
        let t = self.present()?;
        self.start = Some((self.frame, t));
        if let Some(a) = &self.audio {
            a.play(self.frame);
        }
        let viewport = self.viewport();
        if self.cut_preview.is_some() {
            self.replaying = false;
        } else if let Some(saved) = &self.replay
            && saved.matches(&self.project, viewport, self.frame)
        {
            self.replaying = true;
            if saved.last() > self.frame {
                self.video.catch_up(&self.project, saved.last())?;
            }
        } else if self.paused_cost >= Duration::from_secs_f64(1. / self.project.info().fps()) {
            self.replay = self
                .config
                .usage
                .contains(replay::COPIES)
                .then(|| replay::Replay::new(&self.project, self.frame, viewport))
                .flatten()
                .filter(|_| self.video.use_rendered_replay());
            self.replaying = self.replay.is_some();
            if !self.replaying {
                self.video.remember_start(&self.project, self.frame);
            }
        }
        self.paused_cost = Duration::ZERO;
        if self.smoke {
            self.times.push((self.frame, t));
            self.trace.start(t);
        }
        Ok(())
    }
    fn flush_autosave(&mut self) -> Result<()> {
        if self.mode == Mode::Preview && self.autosave_due.is_some() {
            self.file
                .autosave(self.history.saved(), &self.project, self.lane, self.frame)?;
            self.autosave_due = None;
        }
        Ok(())
    }

    fn discard_autosave(&mut self) {
        self.autosave_due = None;
        if self.mode == Mode::Preview
            && let Err(err) = self.file.discard()
        {
            eprintln!("Preserving recovery file: {err}");
        }
    }

    fn recheck_missing(&mut self) {
        if self.smoke || self.missing.is_empty() {
            return;
        }
        let current: HashSet<PathBuf> = self.project.missing_media().into_iter().collect();
        let restored: Vec<PathBuf> = self
            .missing
            .iter()
            .filter(|p| !current.contains(*p))
            .cloned()
            .collect();
        if restored.is_empty() {
            return;
        }
        if self.project.check_present_media().is_err() {
            return;
        }
        self.missing = current;
        self.prepared = None;
        self.audio = None;
        for p in &restored {
            if let Some(wf) = &mut self.waveforms {
                wf.retry(p);
            }
            if let Some(pc) = &mut self.proxies {
                pc.retry(p);
            }
        }
        if let Some(wf) = &mut self.waveforms {
            wf.sync(&self.project);
        }
        if let Some(pc) = &mut self.proxies {
            pc.sync(&self.project);
        }
        self.note = if self.missing.is_empty() {
            format!("Restored missing media     |     {HELP}")
        } else {
            missing_note(&self.project)
        };
        self.window.request_redraw();
    }

    fn tick(&mut self, el: &ActiveEventLoop) -> Result<()> {
        let mut wake_by: Option<Instant> = None;
        let mut schedule = |at: Instant| {
            wake_by = Some(wake_by.map_or(at, |prev| prev.min(at)));
        };
        if let Some(wf) = &mut self.waveforms {
            if wf.poll() {
                self.window.request_redraw();
            }
            if wf.has_pending() {
                schedule(Instant::now() + Duration::from_millis(33));
            }
        }
        if let Some(pc) = &mut self.proxies {
            let _ = pc.poll();
            if pc.has_pending() {
                schedule(Instant::now() + Duration::from_millis(120));
            }
        }
        let dragging = self.drag.active() || self.scrub.is_some();
        if let Some(due) = self.autosave_due
            && !dragging
        {
            if Instant::now() >= due {
                if let Err(err) = self.flush_autosave() {
                    self.note = format!("Autosave failed: {err}");
                    let retry = Instant::now() + Duration::from_secs(5);
                    self.autosave_due = Some(retry);
                    schedule(retry);
                    self.window.request_redraw();
                }
            } else {
                schedule(due);
            }
        }
        if let Some(job) = &self.dialogue_job {
            let status = job.status();
            let finished = job.finished();
            if finished {
                let job = self.dialogue_job.take().unwrap();
                let model = job.model;
                match job.finish(&self.project) {
                    Ok(dialogue::Completion::Canceled) => {
                        self.note = "Canceled dialogue isolation".into();
                    }
                    Ok(dialogue::Completion::Stale) => {
                        self.note =
                            "Project changed during dialogue isolation     |     Press V to retry"
                                .into();
                    }
                    Ok(dialogue::Completion::Ready { kind, report }) => match kind {
                        dialogue::Kind::Preview10s {
                            lane, clip_index, ..
                        } => {
                            let still_selected = self.lane == lane
                                && self
                                    .project
                                    .tracks
                                    .get(lane)
                                    .and_then(|t| t.get(clip_index))
                                    .is_some_and(|c| c.contains(self.frame));
                            if !still_selected {
                                self.dialogue_preview = None;
                                self.note = "Preview cached for previous clip     |     Press V to preview selected clip".into();
                            } else {
                                match dialogue::AbPreview::from_report(
                                    &self.project,
                                    lane,
                                    clip_index,
                                    model,
                                    report,
                                ) {
                                    Ok(ab) => {
                                        self.frame = ab.start_frame;
                                        self.view
                                            .ensure_visible(self.frame, self.project.info().frames);
                                        self.prepared = None;
                                        self.audio = None;
                                        self.note = ab.status();
                                        self.dialogue_preview = Some(ab);
                                        if !self.smoke && self.toggle().is_err() {
                                            self.pause();
                                        }
                                    }
                                    Err(err) => {
                                        self.note = typeface::ascii_label(&err.to_string());
                                    }
                                }
                            }
                        }
                        dialogue::Kind::FullClip { lane, frame, .. } => {
                            let before = Position {
                                lane: self.lane,
                                frame: self.frame,
                            };
                            self.dialogue_preview = None;
                            match self.history.record_dialogue(
                                &mut self.project,
                                before,
                                lane,
                                frame,
                                report.wav_path,
                            ) {
                                Ok(Some(next)) => {
                                    self.changed(next, "Isolated dialogue (muted original video)");
                                }
                                Ok(None) => {
                                    self.note = "Dialogue already matches".into();
                                }
                                Err(err) => {
                                    self.note = typeface::ascii_label(&err.to_string());
                                }
                            }
                        }
                    },
                    Err(err) => {
                        self.note = typeface::ascii_label(&err.to_string());
                    }
                }
                self.window.request_redraw();
            } else {
                schedule(Instant::now() + Duration::from_millis(100));
                if self.note != status {
                    self.note = status;
                    self.window.request_redraw();
                }
            }
        }
        if let Some(job) = &self.transcribe {
            let status = job.status();
            let finished = job.finished();
            if finished {
                let job = self.transcribe.take().unwrap();
                let pos = job.cursor;
                match job.finish(&self.project, self.caption_edit.as_ref()) {
                    Ok(transcribe::Completion::Canceled) => {
                        self.note = "Canceled automatic captions".into()
                    }
                    Ok(transcribe::Completion::Stale) => {
                        self.note =
                            "Editing changed during transcription     |     Click Auto to retry"
                                .into()
                    }
                    Ok(transcribe::Completion::Ready(report)) => {
                        if report.captions.is_empty() {
                            self.note = "No speech detected in active clips".into();
                        } else {
                            let count = report.captions.len();
                            let lang = if report.detected_language.is_empty() {
                                self.whisper_lang.code().to_uppercase()
                            } else {
                                report.detected_language.to_uppercase()
                            };
                            if let Some(next) = self.history.record_transcription(
                                &mut self.project,
                                pos,
                                report.captions,
                            )? {
                                self.captions_open = true;
                                self.captions_scroll = 0.0;
                                self.changed(
                                    next,
                                    &format!("Generated {count} caption(s) ({lang})"),
                                );
                            } else {
                                self.note = format!("Captions already match ({lang})");
                            }
                        }
                    }
                    Err(err) => {
                        self.note = typeface::ascii_label(&err.to_string());
                    }
                }
                self.window.request_redraw();
            } else {
                schedule(Instant::now() + Duration::from_millis(100));
                if self.note != status {
                    self.note = status;
                    self.window.request_redraw();
                }
            }
        }
        match wake_by {
            Some(at) => el.set_control_flow(ControlFlow::WaitUntil(at)),
            None => el.set_control_flow(ControlFlow::Wait),
        }
        if let Some(job) = &self.export {
            let note = if job.finished() {
                self.export.take().unwrap().finish()
            } else {
                el.set_control_flow(ControlFlow::WaitUntil(
                    Instant::now() + Duration::from_millis(100),
                ));
                job.status()
            };
            if self.note != note {
                self.note = note;
                self.window.request_redraw();
            }
            return Ok(());
        }
        let cursor = if self.scrub.is_some() {
            self.cursor_frame()
        } else {
            0
        };
        if let Some(scrub) = &mut self.scrub {
            // Coalesce high-frequency pointer input so one render can complete
            // between updates even on a 120 Hz display.
            if cursor != scrub.target && Instant::now() >= self.sample_after {
                scrub.seek(cursor)?;
                self.sample_after = Instant::now() + Duration::from_millis(33);
            }
            match scrub.poll() {
                Ok(true) => {
                    self.window.request_redraw();
                    if cursor != scrub.target {
                        el.set_control_flow(ControlFlow::WaitUntil(self.sample_after));
                    }
                }
                Ok(false) if scrub.image().is_none() => el.set_control_flow(
                    ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(2)),
                ),
                Ok(false) if cursor != scrub.target => {
                    el.set_control_flow(ControlFlow::WaitUntil(self.sample_after))
                }
                Ok(false) => (),
                Err(err) => {
                    self.note = format!("Preview unavailable: {err}");
                    self.frame = scrub.target;
                    self.scrub = None;
                    self.window.request_redraw();
                }
            }
            return Ok(());
        }
        let Some((first, epoch)) = self.start else {
            return Ok(());
        };
        let info = self.active_project().info();
        if let Some(cp) = &self.cut_preview
            && cp.matches(&self.project)
        {
            let (ws, we) = cp.active_window();
            if self.frame >= ws && self.frame + 1 >= we {
                self.frame = ws;
                self.view.ensure_visible(self.frame, info.frames);
                self.prepared = None;
                let now = self.present()?;
                self.start = Some((self.frame, now));
                if let Some(a) = &self.audio {
                    a.play(self.frame);
                }
                el.set_control_flow(ControlFlow::Poll);
                return Ok(());
            }
        }
        if let Some(ab) = &self.dialogue_preview
            && ab.matches_clip(&self.project, self.lane, self.frame)
            && self.frame + 1 >= ab.end_frame
        {
            self.frame = ab.start_frame;
            self.view.ensure_visible(self.frame, info.frames);
            self.prepared = None;
            let now = self.present()?;
            self.start = Some((self.frame, now));
            if let Some(a) = &self.audio {
                a.play(self.frame);
            }
            el.set_control_flow(ControlFlow::Poll);
            return Ok(());
        }
        if self.frame + 1 >= info.frames {
            ensure!(!self.smoke, "Playback ended before 150 intervals");
            let end = self.audio.as_ref().and_then(|a| a.origin()).map_or_else(
                || epoch + Duration::from_secs_f64(f64::from(info.frames - first) / info.fps()),
                |origin| origin + Duration::from_secs_f64(f64::from(info.frames) / info.fps()),
            );
            if Instant::now() < end {
                el.set_control_flow(ControlFlow::WaitUntil(end));
                return Ok(());
            }
            self.pause();
            self.window.request_redraw();
            return Ok(());
        }
        let mut next = self.frame + 1;
        if let Some(a) = &self.audio {
            ensure!(!a.failed(), "Audio device failed");
            if let Some(origin) = a.origin() {
                let elapsed = Instant::now()
                    .saturating_duration_since(origin)
                    .as_secs_f64();
                next = crate::player::next_picture(self.frame, elapsed, info.fps())
                    .min(info.frames - 1);
            } else if epoch.elapsed() > Duration::from_secs(1) {
                bail!("No audio clock");
            }
        }
        self.prepare(next)?;
        let seconds = |f: u32| Duration::from_secs_f64(f64::from(f) / info.fps());
        let due = match self.audio.as_ref() {
            Some(a) => a
                .origin()
                .map(|origin| origin + seconds(next))
                .unwrap_or_else(|| Instant::now() + Duration::from_millis(2)),
            None => epoch + seconds(next - first),
        };
        if Instant::now() < due {
            el.set_control_flow(ControlFlow::WaitUntil(due));
            return Ok(());
        }
        self.frame = next;
        self.view
            .ensure_visible(self.frame, self.active_project().info().frames);
        let now = self.present()?;
        if self.smoke {
            if self.video.measure {
                let (prev, at) = *self.times.last().unwrap();
                self.trace.record(self.frame, prev, now, at, due);
            }
            self.times.push((self.frame, now));
            if let Mode::Trace { through, .. } = self.mode
                && self.frame >= through
            {
                self.pause();
                self.trace.print();
                el.exit();
                return Ok(());
            }
            if let Mode::Resume { delay_ms, trials } = self.mode
                && self.times.len() == 16
            {
                self.resume_trial(el, delay_ms, trials)?;
                return Ok(());
            }
            if let Mode::Soak(cycles) = self.mode
                && self.times.len() == 91
            {
                self.cycle(el, cycles)?;
                return Ok(());
            }
            if self.mode == Mode::Smoke && self.times.len() == 151 {
                self.pause();
                println!("step,frame,gap_ms,skipped");
                for (i, pair) in self.times.windows(2).enumerate() {
                    println!(
                        "{},{},{:.6},{}",
                        i + 1,
                        pair[1].0,
                        (pair[1].1 - pair[0].1).as_secs_f64() * 1000.,
                        pair[1].0 - pair[0].0 - 1
                    );
                }
                el.exit();
                return Ok(());
            }
        }
        el.set_control_flow(ControlFlow::Poll);
        Ok(())
    }

    fn changed(&mut self, position: Position, action: &str) {
        self.pause();
        self.audio = None;
        self.prepared = None;
        self.replay = None;
        self.scrub = None;
        self.drag = Drag::Idle;
        self.caption_edit = None;
        self.dialogue_preview = None;
        self.cut_preview = None;
        self.window.set_ime_allowed(false);
        self.lane = position.lane;
        self.frame = position.frame;
        let total = self.project.info().frames;
        self.view.clamp(total);
        self.view.ensure_visible(self.frame, total);
        self.missing = self.project.missing_media().into_iter().collect();
        if let Some(wf) = &mut self.waveforms {
            wf.sync(&self.project);
        }
        if let Some(pc) = &mut self.proxies {
            pc.sync(&self.project);
        }
        let dirty = self.history.dirty(&self.project);
        if self.mode == Mode::Preview {
            if dirty {
                self.autosave_due = Some(Instant::now() + AUTOSAVE_DELAY);
            } else {
                self.autosave_due = None;
                self.discard_autosave();
            }
        }
        let state = if dirty {
            self.window.set_title(TITLE_UNSAVED);
            "Unsaved changes     |     S  Save"
        } else {
            self.window.set_title(TITLE_SAVED);
            "Matches saved project"
        };
        self.note = if self.missing.is_empty() {
            format!("{action}     |     {state}     |     Cmd+Z  Undo     |     Cmd+Shift+Z  Redo")
        } else {
            format!(
                "{action}     |     {state}     |     {} missing file(s)",
                self.missing.len()
            )
        };
    }
    fn change(&mut self, change: Change) -> Result<()> {
        let position = Position {
            lane: self.lane,
            frame: self.frame,
        };
        if let Some(next) = self.history.apply(&mut self.project, position, change)? {
            self.changed(next, "Edited");
        }
        Ok(())
    }
    fn edit(&mut self, op: Edit) -> Result<()> {
        self.change(Change::Clip(op))
    }
    fn restore(&mut self, direction: Direction) {
        self.dismiss_cut_preview();
        if let Some(position) = self.history.restore(&mut self.project, direction) {
            self.changed(
                position,
                match direction {
                    Direction::Undo => "Undone",
                    Direction::Redo => "Redone",
                },
            );
        } else {
            self.note = match direction {
                Direction::Undo => "Nothing to undo",
                Direction::Redo => "Nothing to redo",
            }
            .into();
        }
    }
    fn detach_audio(&mut self) -> Result<()> {
        self.dismiss_cut_preview();
        self.pause();
        let before = Position {
            lane: self.lane,
            frame: self.frame,
        };
        if let Some(next) = self
            .history
            .apply(&mut self.project, before, Change::DetachAudio)?
        {
            self.changed(next, "Detached audio");
        }
        Ok(())
    }
    fn trigger_dialogue(&mut self, force_full: bool) -> Result<()> {
        self.dismiss_cut_preview();
        if self.modifiers.alt_key() && !force_full {
            self.dialogue_model = self.dialogue_model.next();
            self.dialogue_preview = None;
            self.audio = None;
            self.note = format!(
                "Dialogue model: {}     |     V  Keep Voice (10s preview)",
                self.dialogue_model.label()
            );
            self.window.request_redraw();
            return Ok(());
        }
        if let Some(job) = &self.dialogue_job {
            job.cancel();
            self.note = job.status();
            self.window.request_redraw();
            return Ok(());
        }
        self.pause();
        if let Some(ab) = self.dialogue_preview.as_ref()
            && ab.matches_clip(&self.project, self.lane, self.frame)
            && !force_full
        {
            let kind = dialogue::Kind::FullClip {
                lane: ab.lane,
                clip_index: ab.clip_index,
                frame: ab.start_frame,
            };
            let job = dialogue::Job::start(self.project.clone(), kind, ab.model)?;
            self.note = job.status();
            self.dialogue_job = Some(job);
            self.window.request_redraw();
            return Ok(());
        }
        if self.dialogue_preview.is_some() {
            self.dialogue_preview = None;
            self.audio = None;
        }
        ensure!(
            self.project.can_isolate_dialogue(self.lane, self.frame),
            "Select an active clip with audio to isolate dialogue"
        );
        let clip_index = self.project.tracks[self.lane]
            .iter()
            .position(|c| c.contains(self.frame))
            .context("No clip at playhead")?;
        let clip = &self.project.tracks[self.lane][clip_index];
        let kind = if force_full {
            dialogue::Kind::FullClip {
                lane: self.lane,
                clip_index,
                frame: self.frame,
            }
        } else {
            let (start_frame, end_frame) = rust_video_engine::dialogue::preview_window(
                clip,
                self.frame,
                rust_video_engine::dialogue::DEFAULT_PREVIEW_SECONDS,
                self.project.info().fps(),
            );
            dialogue::Kind::Preview10s {
                lane: self.lane,
                clip_index,
                start_frame,
                end_frame,
            }
        };
        let job = dialogue::Job::start(self.project.clone(), kind, self.dialogue_model)?;
        self.note = job.status();
        self.dialogue_job = Some(job);
        self.window.request_redraw();
        Ok(())
    }

    fn dismiss_dialogue_preview(&mut self) {
        if self.dialogue_preview.take().is_some() {
            self.audio = None;
            if self.note.contains("Preview [") {
                self.note = HELP.into();
            }
            self.window.request_redraw();
        }
    }

    fn sync_dialogue_preview_selection(&mut self) {
        let keep = self
            .dialogue_preview
            .as_ref()
            .is_some_and(|ab| ab.matches_clip(&self.project, self.lane, self.frame));
        if !keep {
            self.dismiss_dialogue_preview();
        }
    }

    fn toggle_dialogue_ab(&mut self) -> Result<()> {
        let Some(ab) = self.dialogue_preview.as_mut() else {
            return Ok(());
        };
        if !ab.matches_clip(&self.project, self.lane, self.frame) {
            self.dismiss_dialogue_preview();
            return Ok(());
        }
        let was_playing = self.start.is_some();
        ab.mode_b = !ab.mode_b;
        let status = ab.status();
        self.note = status;
        self.audio = None;
        if was_playing {
            self.pause();
            let _ = self.toggle();
        }
        self.window.request_redraw();
        Ok(())
    }

    fn cut_ui_state(&self) -> captions::CutUiState {
        let active_cp = self
            .cut_preview
            .as_ref()
            .filter(|cp| cp.matches(&self.project));
        captions::CutUiState {
            silence_preset: self.silence_preset,
            preview_active: active_cp.is_some(),
            preview_cut_mode: active_cp.is_some_and(|cp| cp.preview_cut),
            preview_cue_index: active_cp.and_then(cut_preview::CutPreview::cue_index),
            removed_tenths_sec: active_cp
                .map_or(0, |cp| (cp.removed_sec * 10.0).round().max(0.0) as u32),
        }
    }

    fn dismiss_cut_preview(&mut self) {
        if let Some(cp) = self.cut_preview.take() {
            self.pause();
            self.audio = None;
            self.prepared = None;
            self.frame = cp
                .before_pos
                .frame
                .min(self.project.info().frames.saturating_sub(1));
            self.view
                .ensure_visible(self.frame, self.project.info().frames);
            if self.note.contains("Cut ") || self.note.contains("Pause") {
                self.note = HELP.into();
            }
            self.window.request_redraw();
        }
    }

    fn start_caption_cut_preview(&mut self, index: usize) -> Result<()> {
        self.pause();
        self.commit_caption_edit()?;
        self.dialogue_preview = None;
        let before = Position {
            lane: self.lane,
            frame: self.frame,
        };
        let cp = cut_preview::CutPreview::for_caption(&self.project, index, before)?;
        self.frame = cp.window_cut.0;
        self.view
            .ensure_visible(self.frame, cp.project_after.info().frames);
        self.audio = None;
        self.prepared = None;
        self.replay = None;
        self.note = cp.status();
        self.cut_preview = Some(cp);
        if !self.smoke && self.toggle().is_err() {
            self.pause();
        }
        self.window.request_redraw();
        Ok(())
    }

    fn start_silence_cut_preview(&mut self) -> Result<()> {
        self.pause();
        self.commit_caption_edit()?;
        self.dialogue_preview = None;
        let before = Position {
            lane: self.lane,
            frame: self.frame,
        };
        let Some(cp) =
            cut_preview::CutPreview::for_silence(&self.project, self.silence_preset, before)?
        else {
            self.cut_preview = None;
            self.audio = None;
            self.prepared = None;
            self.note = format!(
                "No silent pauses found (>= {:.1}s)",
                self.silence_preset.min_silence_sec()
            );
            self.window.request_redraw();
            return Ok(());
        };
        self.frame = cp.window_cut.0;
        self.view
            .ensure_visible(self.frame, cp.project_after.info().frames);
        self.audio = None;
        self.prepared = None;
        self.replay = None;
        self.note = cp.status();
        self.cut_preview = Some(cp);
        if !self.smoke && self.toggle().is_err() {
            self.pause();
        }
        self.window.request_redraw();
        Ok(())
    }

    fn toggle_cut_preview_mode(&mut self) {
        let Some(matches) = self
            .cut_preview
            .as_ref()
            .map(|cp| cp.matches(&self.project))
        else {
            return;
        };
        if !matches {
            self.dismiss_cut_preview();
            return;
        }
        let was_playing = self.start.is_some();
        self.pause();
        let (target_frame, total, status) = {
            let cp = self.cut_preview.as_mut().unwrap();
            cp.preview_cut = !cp.preview_cut;
            let total = if cp.preview_cut {
                cp.project_after.info().frames
            } else {
                self.project.info().frames
            };
            (cp.active_window().0, total, cp.status())
        };
        self.frame = target_frame.min(total.saturating_sub(1));
        self.view.ensure_visible(self.frame, total);
        self.note = status;
        self.audio = None;
        self.prepared = None;
        if was_playing {
            let _ = self.toggle();
        }
        self.window.request_redraw();
    }

    fn commit_cut_preview(&mut self) -> Result<()> {
        let Some(cp) = self.cut_preview.take() else {
            return Ok(());
        };
        self.pause();
        if !cp.matches(&self.project) {
            self.audio = None;
            self.prepared = None;
            self.note = "Project changed during cut preview".into();
            self.window.request_redraw();
            return Ok(());
        }
        let label = cp.commit_label();
        if let Some(next) = self.history.record(
            &mut self.project,
            cp.before_pos,
            cp.after_pos,
            cp.project_after,
        ) {
            self.changed(next, &label);
        }
        Ok(())
    }

    fn toggle_duck(&mut self, force_refresh: bool) -> Result<()> {
        self.dismiss_cut_preview();
        self.pause();
        let clip = self
            .project
            .active(self.lane, self.frame)
            .context("No clip at playhead")?;
        let before = Position {
            lane: self.lane,
            frame: self.frame,
        };
        if clip.is_ducked() && !force_refresh {
            if let Some(next) =
                self.history
                    .apply(&mut self.project, before, Change::Clip(Edit::ClearEnvelope))?
            {
                self.changed(next, "Cleared ducking");
            }
        } else if let Some(next) = self.history.apply(
            &mut self.project,
            before,
            Change::Duck {
                reduction_db: rust_video_engine::audio::duck::DEFAULT_REDUCTION_DB,
            },
        )? {
            self.changed(next, "Ducked music (-10 dB during speech)");
        }
        Ok(())
    }
    fn ripple_delete(&mut self) -> Result<()> {
        self.dismiss_cut_preview();
        self.pause();
        ensure!(
            self.project.tracks.iter().flatten().nth(1).is_some(),
            "Keep at least one clip in the project"
        );
        self.edit(Edit::RippleDelete)
    }
    fn action(&mut self, key: KeyCode) -> Result<()> {
        use KeyCode::*;
        if key == Space {
            return self.toggle();
        }
        self.dismiss_cut_preview();
        self.pause();
        if key == KeyE {
            ensure!(self.missing.is_empty(), "{}", missing_note(&self.project));
            self.transcribe = None;
            self.dialogue_job = None;
            self.dialogue_preview = None;
            self.drag = Drag::Idle;
            self.scrub = None;
            let job = export::Job::start(
                self.project.clone(),
                &mut self.file,
                self.history.saved(),
                Position {
                    lane: self.lane,
                    frame: self.frame,
                },
            )?;
            self.autosave_due = None;
            self.note = job.status();
            self.export = Some(job);
            return Ok(());
        }
        if key == KeyS {
            let mut to_save = self.project.clone();
            let mut wavs = rust_video_engine::dialogue::PublishedWavs::default();
            let rewrites = wavs.materialize_project_dialogue(&mut to_save, self.file.path())?;
            self.file.save(&to_save)?;
            wavs.commit();
            if !rewrites.is_empty() {
                self.project = to_save;
                self.history.rewrite_clip_paths(&rewrites);
                self.audio = None;
                if let Some(wf) = &mut self.waveforms {
                    wf.sync(&self.project);
                }
            }
            self.autosave_due = None;
            self.history.mark_saved(&self.project);
            self.window.set_title(TITLE_SAVED);
            self.note = "Saved     |     Space  Play / pause     |     X  Split     |     J  Join     |     G  Grid".into();
            return Ok(());
        }
        let clip = self
            .project
            .active(self.lane, self.frame)
            .context("No clip at playhead")?;
        let skip = self.frame - clip.at;
        let edit = match key {
            KeyX => Edit::Split,
            KeyJ => Edit::Join,
            KeyI => Edit::Trim {
                skip,
                length: clip.length - skip,
            },
            KeyO => Edit::Trim {
                skip: 0,
                length: skip + 1,
            },
            KeyM => Edit::ToggleMute,
            KeyR => Edit::Rotate,
            Delete | Backspace => Edit::Remove,
            _ => bail!("Unsupported edit"),
        };
        self.edit(edit)
    }
    fn cursor_frame(&self) -> u32 {
        self.scale().frame_at(self.mouse[0])
    }
    fn trim_handle(&self) -> Option<(usize, usize, trim::Edge)> {
        if self.cut_preview.is_some() {
            return None;
        }
        let [_, h] = self.size();
        let [x, y] = self.mouse;
        let row_h = panel::row_height(self.project.tracks.len());
        let row = y - (h - panel::height(self.project.tracks.len()) + panel::TOOLS);
        if row < 0. || row % row_h >= row_h - 3. {
            return None;
        }
        let lane = (row / row_h) as usize;
        trim::hit(&self.project, lane, x, self.scale()).map(|(index, edge)| (lane, index, edge))
    }

    fn take_drag(&mut self) -> Drag {
        let drag = std::mem::take(&mut self.drag);
        if matches!(
            drag,
            Drag::Trim(_)
                | Drag::Level(LevelDrag {
                    kind: panel::SliderKind::Opacity,
                    ..
                })
        ) {
            self.prepared = None;
        }
        if drag.active() {
            self.window.set_cursor(CursorIcon::Default);
            self.window.request_redraw();
        }
        drag
    }

    fn cancel_drags(&mut self) -> bool {
        self.take_drag().active()
    }

    fn zoom_with_action(&mut self, action: view::ZoomAction) {
        let total = self.active_project().info().frames;
        let width = self.size()[0];
        let changed = match action {
            view::ZoomAction::In => self.view.zoom_on_frame(ZOOM_STEP, self.frame, width, total),
            view::ZoomAction::Out => {
                self.view
                    .zoom_on_frame(1.0 / ZOOM_STEP, self.frame, width, total)
            }
            view::ZoomAction::Fit => {
                let was = self.view.is_zoomed(total);
                self.view.reset();
                was
            }
        };
        if changed {
            self.note = if self.view.is_zoomed(total) {
                format!(
                    "Zoom {}     |     Cmd+0  Fit     |     Swipe or drag scrollbar to pan",
                    self.view.label(total)
                )
            } else {
                "Zoom 1.0x (fit timeline)".into()
            };
            self.window.request_redraw();
        }
    }

    fn zoom_pointer(&mut self, factor: f64) {
        let [width, height] = self.size();
        let total = self.active_project().info().frames;
        let top = height - panel::height(self.project.tracks.len());
        let over_timeline = self.mouse[1] >= top + panel::RULER
            && self.mouse[0] >= panel::LEFT
            && self.mouse[0] <= width - panel::RIGHT;
        let changed = if over_timeline {
            self.view.zoom_at(factor, self.mouse[0], width, total)
        } else {
            self.view.zoom_on_frame(factor, self.frame, width, total)
        };
        if changed {
            self.window.request_redraw();
        }
    }

    fn toggle_snap(&mut self) {
        self.snap_enabled = !self.snap_enabled;
        let snap = self.snap_active();
        if let Drag::Trim(trim) = &mut self.drag {
            trim.update(self.mouse[0], snap);
        }
        if let Drag::Move(drag) = &mut self.drag
            && drag.moved
        {
            drag.update(self.mouse[0], drag.dest_lane, snap);
        }
        self.note = if self.snap_enabled {
            "Snap on     |     Hold Alt to bypass while dragging"
        } else {
            "Snap off     |     Press N or click Snap to enable"
        }
        .into();
        self.window.request_redraw();
    }

    fn cancel_caption_edit(&mut self) -> bool {
        if self.caption_edit.take().is_none() {
            return false;
        }
        self.window.set_ime_allowed(false);
        self.prepared = None;
        self.note = "Canceled caption edit".into();
        self.window.request_redraw();
        true
    }

    fn commit_caption_edit(&mut self) -> Result<bool> {
        let Some(ed) = self.caption_edit.take() else {
            return Ok(false);
        };
        self.window.set_ime_allowed(false);
        let text = rust_video_engine::timeline::srt::normalize_text(&ed.draft);
        let pos = Position {
            lane: self.lane,
            frame: self.frame,
        };
        if let Some(idx) = ed.index {
            if idx >= self.project.captions.len() {
                return Ok(false);
            }
            let mut draft = self.project.clone();
            let action = if text.is_empty() {
                draft.remove_caption_index(idx)?;
                "Deleted caption"
            } else {
                draft.set_caption_text(idx, &text)?;
                "Edited caption"
            };
            if let Some(next) = self.history.record(&mut self.project, pos, pos, draft) {
                self.changed(next, action);
                return Ok(true);
            }
        } else if !text.is_empty() {
            let mut draft = self.project.clone();
            draft.add_caption(ed.range.0, ed.range.1, &text)?;
            let after = Position {
                lane: self.lane,
                frame: ed.range.0.min(draft.info().frames.saturating_sub(1)),
            };
            if let Some(next) = self.history.record(&mut self.project, pos, after, draft) {
                self.changed(next, "Added caption");
                return Ok(true);
            }
        }
        self.prepared = None;
        Ok(false)
    }

    fn toggle_captions_sidebar(&mut self) -> Result<()> {
        if self.captions_open {
            self.commit_caption_edit()?;
            self.captions_open = false;
            self.note = "Captions hidden     |     C  Show captions sidebar".into();
        } else {
            self.captions_open = true;
            self.note =
                "Captions     |     Click a cue to edit     |     B  Toggle burn-in     |     Drop .srt to import"
                    .into();
        }
        self.replay = None;
        self.window.request_redraw();
        Ok(())
    }

    fn toggle_burn_captions(&mut self) -> Result<()> {
        self.dismiss_cut_preview();
        self.pause();
        self.commit_caption_edit()?;
        let mut draft = self.project.clone();
        draft.hide_captions = !draft.hide_captions;
        let pos = Position {
            lane: self.lane,
            frame: self.frame,
        };
        let label = if draft.hide_captions {
            "Caption burn-in off"
        } else {
            "Caption burn-in on"
        };
        if let Some(next) = self.history.record(&mut self.project, pos, pos, draft) {
            self.changed(next, label);
        }
        Ok(())
    }

    fn begin_add_caption(&mut self) -> Result<()> {
        self.dismiss_cut_preview();
        self.pause();
        self.commit_caption_edit()?;
        self.captions_open = true;
        self.replay = None;
        if let Some((idx, cue)) = self.project.active_caption(self.frame) {
            self.frame = cue.at;
            self.caption_edit = Some(captions::CaptionEdit::existing(idx, cue));
            self.window.set_ime_allowed(true);
            self.note = "Editing caption     |     Enter  Apply     |     Shift+Enter  New line     |     Esc  Cancel".into();
            return Ok(());
        }
        let Some((at, len)) = self.project.next_caption_slot(self.frame) else {
            anyhow::bail!("No room to add a caption at playhead");
        };
        self.caption_edit = Some(captions::CaptionEdit::new_cue(at, len));
        self.window.set_ime_allowed(true);
        self.note =
            "New caption     |     Enter  Apply     |     Shift+Enter  New line     |     Esc  Cancel"
                .into();
        Ok(())
    }

    fn export_project_srt(&mut self) -> Result<()> {
        self.dismiss_cut_preview();
        self.commit_caption_edit()?;
        ensure!(!self.project.captions.is_empty(), "No captions to export");
        let dest = captions::srt_destination(self.file.path())?;
        self.project.export_srt(&dest, false)?;
        let name = dest
            .file_name()
            .map(|s| typeface::ascii_label(&s.to_string_lossy()))
            .unwrap_or_else(|| "captions.srt".into());
        self.note = format!("Saved captions to project folder     |     {name}");
        Ok(())
    }

    fn delete_caption_index(&mut self, index: usize) -> Result<()> {
        self.dismiss_cut_preview();
        self.pause();
        self.caption_edit = None;
        self.window.set_ime_allowed(false);
        let mut draft = self.project.clone();
        draft.remove_caption_index(index)?;
        let pos = Position {
            lane: self.lane,
            frame: self.frame,
        };
        if let Some(next) = self.history.record(&mut self.project, pos, pos, draft) {
            self.changed(next, "Deleted caption");
        }
        Ok(())
    }

    fn start_transcribe(&mut self) -> Result<()> {
        self.dismiss_cut_preview();
        self.pause();
        self.commit_caption_edit()?;
        self.captions_open = true;
        if let Some(job) = &self.transcribe {
            self.note = job.status();
            self.window.request_redraw();
            return Ok(());
        }
        let cursor = Position {
            lane: self.lane,
            frame: self.frame,
        };
        let job = transcribe::Job::start(
            self.project.clone(),
            cursor,
            self.whisper_lang,
            self.whisper_model,
        )?;
        self.note = job.status();
        self.transcribe = Some(job);
        self.replay = None;
        self.window.request_redraw();
        Ok(())
    }

    fn sidebar_click(&mut self, sx: f32, sy: f32) -> Result<()> {
        let [win_w, win_h] = self.size();
        let active_proj = self.active_project();
        let sw = captions::sidebar_width(win_w);
        let sh = (win_h - panel::height(active_proj.tracks.len())).max(1.0);
        let whisper_ui = captions::WhisperUiState {
            lang: self.whisper_lang,
            model: self.whisper_model,
            active_progress: self.transcribe.as_ref().map(transcribe::Job::ui_progress),
        };
        let cut_ui = self.cut_ui_state();
        let hit = captions::hit_test(
            [sx, sy],
            [sw, sh],
            self.captions_scroll,
            self.frame,
            active_proj,
            self.caption_edit.as_ref(),
            whisper_ui,
            cut_ui,
        );
        match hit {
            captions::SidebarHit::Close => self.toggle_captions_sidebar()?,
            captions::SidebarHit::Add => self.begin_add_caption()?,
            captions::SidebarHit::ToggleBurn => self.toggle_burn_captions()?,
            captions::SidebarHit::ExportSrt => self.export_project_srt()?,
            captions::SidebarHit::AutoTranscribe => self.start_transcribe()?,
            captions::SidebarHit::CycleLanguage => {
                self.whisper_lang = self.whisper_lang.next();
                self.note = format!("Auto-captions language: {}", self.whisper_lang.pill_label());
                self.window.request_redraw();
            }
            captions::SidebarHit::CycleModel => {
                self.whisper_model = self.whisper_model.next();
                self.note = format!("Auto-captions model: {}", self.whisper_model.pill_label());
                self.window.request_redraw();
            }
            captions::SidebarHit::CancelTranscribe => {
                if let Some(job) = &self.transcribe {
                    job.cancel();
                    self.note = job.status();
                    self.window.request_redraw();
                }
            }
            captions::SidebarHit::PreviewSilence => self.start_silence_cut_preview()?,
            captions::SidebarHit::CycleSilence => {
                self.silence_preset = self.silence_preset.next();
                if matches!(
                    self.cut_preview.as_ref().map(|cp| cp.kind),
                    Some(cut_preview::CutKind::Silence { .. })
                ) {
                    self.start_silence_cut_preview()?;
                } else {
                    self.note = format!("Silence threshold: {}", self.silence_preset.pill_label());
                    self.window.request_redraw();
                }
            }
            captions::SidebarHit::ApplyCutPreview => self.commit_cut_preview()?,
            captions::SidebarHit::ToggleCutMode => self.toggle_cut_preview_mode(),
            captions::SidebarHit::CancelCutPreview => self.dismiss_cut_preview(),
            captions::SidebarHit::CutCue(idx) => self.start_caption_cut_preview(idx)?,
            captions::SidebarHit::DeleteCue(idx) => self.delete_caption_index(idx)?,
            captions::SidebarHit::Cue(at) => {
                if self.cut_preview.is_some() {
                    self.pause();
                    let total = self.active_project().info().frames;
                    self.frame = at.min(total.saturating_sub(1));
                    self.view.ensure_visible(self.frame, total);
                    self.prepared = None;
                    self.window.request_redraw();
                    return Ok(());
                }
                let Some((idx, _)) = self.project.active_caption(at) else {
                    return Ok(());
                };
                if self.caption_edit.as_ref().and_then(|e| e.index) == Some(idx) {
                    return Ok(());
                }
                self.pause();
                self.commit_caption_edit()?;
                if let Some((idx, cue)) = self.project.active_caption(at) {
                    let target_frame = cue.at.min(self.project.info().frames.saturating_sub(1));
                    let edit = captions::CaptionEdit::existing(idx, cue);
                    self.frame = target_frame;
                    self.sync_dialogue_preview_selection();
                    self.view
                        .ensure_visible(self.frame, self.project.info().frames);
                    self.prepared = None;
                    self.caption_edit = Some(edit);
                    self.window.set_ime_allowed(true);
                    self.note = "Editing caption     |     Enter  Apply     |     Shift+Enter  New line     |     Esc  Cancel".into();
                }
            }
            captions::SidebarHit::Body => {
                self.commit_caption_edit()?;
            }
        }
        Ok(())
    }

    fn release_drag(&mut self, x: f32, w: f32) -> Result<()> {
        match self.take_drag() {
            Drag::Idle | Drag::Scroll(_) => (),
            Drag::Level(mut drag) => {
                drag.update(x, w);
                let pos = Position {
                    lane: drag.lane,
                    frame: drag.frame,
                };
                let action = match drag.kind {
                    panel::SliderKind::Volume => "Volume adjusted",
                    panel::SliderKind::Opacity => "Opacity adjusted",
                };
                if let Some(next) = self
                    .history
                    .record(&mut self.project, pos, pos, drag.preview)
                {
                    self.changed(next, action);
                }
            }
            Drag::Trim(mut trim) => {
                trim.update(x, self.snap_active());
                let before = Position {
                    lane: self.lane,
                    frame: self.frame,
                };
                let after = trim.position();
                if let Some(position) =
                    self.history
                        .record(&mut self.project, before, after, trim.preview)
                {
                    self.changed(position, "Trimmed");
                } else {
                    self.lane = after.lane;
                    self.frame = after.frame;
                    self.sync_dialogue_preview_selection();
                    self.view
                        .ensure_visible(self.frame, self.project.info().frames);
                }
            }
            Drag::Move(drag) => {
                if !drag.moved {
                    self.lane = drag.from_lane;
                    self.frame = drag.grab_frame;
                    self.sync_dialogue_preview_selection();
                    self.view
                        .ensure_visible(self.frame, self.project.info().frames);
                    return Ok(());
                }
                if drag.dest_lane != drag.from_lane || drag.target_at != drag.initial_at {
                    self.change(Change::Move {
                        from: Position {
                            lane: drag.from_lane,
                            frame: drag.initial_at,
                        },
                        to: Position {
                            lane: drag.dest_lane,
                            frame: drag.target_at,
                        },
                    })?;
                }
            }
        }
        Ok(())
    }
    fn pointer(&mut self, pressed: bool) -> Result<()> {
        let [w, h] = self.size();
        let active_tracks = self.active_project().tracks.len();
        let active_frames = self.active_project().info().frames;
        let top = h - panel::height(active_tracks);
        let bar_y = panel::scrollbar_y(h, active_tracks);
        let [x, y] = self.mouse;
        let frame = self.cursor_frame();
        if pressed && self.captions_open && !self.smoke && y < top {
            let sw = captions::sidebar_width(w);
            if x >= w - sw {
                return self.sidebar_click(x - (w - sw), y);
            }
        }
        if pressed && self.caption_edit.is_some() {
            self.commit_caption_edit()?;
        }
        if !pressed {
            if self.scrub.take().is_some() {
                self.frame = frame;
                self.sync_dialogue_preview_selection();
                return Ok(());
            }
            return self.release_drag(x, w);
        }
        if self.panel.over_captions_pill(x, y, [w, h], active_frames) {
            self.toggle_captions_sidebar()?;
            return Ok(());
        }
        if self.panel.over_snap_pill(x, y, [w, h], active_frames) {
            self.toggle_snap();
            return Ok(());
        }
        if panel::over_zoom_reset(x, y, h, active_tracks) {
            self.zoom_with_action(view::ZoomAction::Fit);
            return Ok(());
        }
        if panel::over_scrollbar(x, y, w, h, active_tracks) {
            let total = active_frames;
            if self.view.is_zoomed(total) {
                let (thumb_left, thumb_w) = self.view.scrollbar_thumb(total, w);
                let offset = if (thumb_left..=thumb_left + thumb_w).contains(&x) {
                    x - thumb_left
                } else {
                    let start = self.view.start_from_thumb_left(x - thumb_w * 0.5, total, w);
                    self.view.set_start(start, total);
                    thumb_w * 0.5
                };
                self.drag = Drag::Scroll(offset);
                self.window.set_cursor(CursorIcon::Grabbing);
            }
            return Ok(());
        }
        if let Some((lane, index, edge)) = self.trim_handle() {
            self.pause();
            self.scrub = None;
            self.drag = Drag::Trim(trim::Trim::start(
                &self.project,
                lane,
                index,
                edge,
                x,
                self.scale(),
                self.frame,
            )?);
            self.prepared = None;
            self.window.set_cursor(CursorIcon::EwResize);
            return Ok(());
        }
        if (top + panel::RULER..top + panel::TOOLS).contains(&y)
            && x >= panel::LEFT
            && x <= w - panel::RIGHT
        {
            self.pause();
            self.sample_after = Instant::now() + Duration::from_millis(66);
            let scrub_project = without_missing(self.active_project(), &self.missing);
            if frame >= scrub_project.info().frames {
                self.frame = frame;
                return Ok(());
            }
            let cached = self
                .proxies
                .as_ref()
                .map_or_else(HashMap::new, proxy_cache::ProxyCache::ready_map);
            self.scrub = Some(scrub::Scrub::start_with_proxies(
                &self.video.gpu,
                &scrub_project,
                frame,
                cached,
            )?);
            return Ok(());
        }
        if y < top {
            return self.toggle();
        } else if y < top + panel::RULER {
            if y < top + 35. {
                match panel::tool_at(x, y - top, w, &self.history) {
                    Some(panel::Tool::Key(key)) => self.action(key)?,
                    Some(panel::Tool::RippleDelete) => self.ripple_delete()?,
                    Some(panel::Tool::History(direction)) => self.restore(direction),
                    None => {}
                }
            } else {
                if self.cut_preview.is_some() {
                    self.dismiss_cut_preview();
                }
                if let Some(hit) = panel::inspector_at(
                    x,
                    y - top,
                    w,
                    self.preview_project(),
                    self.lane,
                    self.frame,
                    self.dialogue_job.is_some()
                        || self.dialogue_preview.as_ref().is_some_and(|ab| {
                            ab.matches_clip(&self.project, self.lane, self.frame)
                        }),
                ) {
                    self.pause();
                    match hit {
                        panel::InspectorHit::Rotate => self.edit(Edit::Rotate)?,
                        panel::InspectorHit::DetachAudio => self.detach_audio()?,
                        panel::InspectorHit::Duck => {
                            self.toggle_duck(self.modifiers.shift_key())?
                        }
                        panel::InspectorHit::Dialogue => {
                            self.trigger_dialogue(self.modifiers.shift_key())?
                        }
                        panel::InspectorHit::Slider(kind) => {
                            if let Some(drag) =
                                LevelDrag::start(&self.project, self.lane, self.frame, kind, x, w)
                            {
                                if kind == panel::SliderKind::Opacity {
                                    self.prepared = None;
                                }
                                self.drag = Drag::Level(drag);
                                self.window.set_cursor(CursorIcon::EwResize);
                            }
                        }
                    }
                }
            }
        } else if y < bar_y {
            let row_h = panel::row_height(self.active_project().tracks.len());
            let lane = ((y - top - panel::TOOLS) / row_h) as usize;
            if lane < self.active_project().tracks.len() {
                self.pause();
                if self.cut_preview.is_some() {
                    self.lane = lane.min(self.project.tracks.len().saturating_sub(1));
                    self.frame = frame.min(self.active_project().info().frames.saturating_sub(1));
                    self.prepared = None;
                    return Ok(());
                }
                if x >= panel::LEFT && x <= w - panel::RIGHT {
                    if let Some(index) = self.project.tracks[lane]
                        .iter()
                        .position(|c| c.contains(frame))
                    {
                        self.drag = Drag::Move(MoveDrag::start(
                            &self.project,
                            lane,
                            index,
                            x,
                            frame,
                            self.scale(),
                            self.frame,
                        ));
                    } else {
                        self.lane = lane;
                        self.frame = frame;
                        self.sync_dialogue_preview_selection();
                    }
                } else {
                    self.lane = lane;
                    self.sync_dialogue_preview_selection();
                }
            }
        }
        Ok(())
    }
    fn key(&mut self, key: KeyCode) -> Result<()> {
        use KeyCode::*;
        if matches!(key, Delete | Backspace) && self.modifiers.shift_key() {
            return self.ripple_delete();
        }
        if matches!(
            key,
            Space | KeyX | KeyJ | KeyI | KeyO | KeyM | KeyR | Delete | Backspace | KeyS | KeyE
        ) {
            return self.action(key);
        }
        if key == KeyD
            && !self.modifiers.super_key()
            && !self.modifiers.control_key()
            && !self.modifiers.alt_key()
        {
            return self.detach_audio();
        }
        if key == KeyK && !self.modifiers.super_key() && !self.modifiers.control_key() {
            return self.toggle_duck(self.modifiers.shift_key());
        }
        if key == KeyV && !self.modifiers.super_key() && !self.modifiers.control_key() {
            return self.trigger_dialogue(self.modifiers.shift_key());
        }
        if key == KeyA
            && self.cut_preview.is_some()
            && !self.modifiers.super_key()
            && !self.modifiers.control_key()
            && !self.modifiers.alt_key()
        {
            self.toggle_cut_preview_mode();
            return Ok(());
        }
        if matches!(key, Enter | NumpadEnter) && self.cut_preview.is_some() {
            return self.commit_cut_preview();
        }
        if key == KeyU && !self.modifiers.super_key() && !self.modifiers.control_key() {
            if self.cut_preview.is_some() {
                return self.commit_cut_preview();
            }
            let (idx, _) = self
                .project
                .active_caption(self.frame)
                .context("No caption at playhead to cut")?;
            if self.modifiers.shift_key() {
                self.pause();
                let before = Position {
                    lane: self.lane,
                    frame: self.frame,
                };
                let mut draft = self.project.clone();
                let report = draft.cut_caption_index(idx, false)?;
                let after = Position {
                    lane: self.lane,
                    frame: report.ranges[0]
                        .mapped_frame
                        .min(draft.info().frames.saturating_sub(1)),
                };
                if let Some(next) = self.history.record(&mut self.project, before, after, draft) {
                    self.changed(
                        next,
                        &format!(
                            "Cut caption #{} (-{:.1}s)",
                            idx + 1,
                            report.duration_removed_sec
                        ),
                    );
                }
                return Ok(());
            }
            return self.start_caption_cut_preview(idx);
        }
        if key == KeyL && !self.modifiers.super_key() && !self.modifiers.control_key() {
            if self.modifiers.alt_key() {
                self.silence_preset = self.silence_preset.next();
                if matches!(
                    self.cut_preview.as_ref().map(|cp| cp.kind),
                    Some(cut_preview::CutKind::Silence { .. })
                ) {
                    return self.start_silence_cut_preview();
                }
                self.note = format!("Silence threshold: {}", self.silence_preset.pill_label());
                self.window.request_redraw();
                return Ok(());
            }
            if matches!(
                self.cut_preview.as_ref().map(|cp| cp.kind),
                Some(cut_preview::CutKind::Silence { .. })
            ) {
                return self.commit_cut_preview();
            }
            if self.modifiers.shift_key() {
                self.pause();
                let opts = rust_video_engine::timeline::cuts::SilenceOptions {
                    min_silence_sec: self.silence_preset.min_silence_sec(),
                    ..Default::default()
                };
                let before = Position {
                    lane: self.lane,
                    frame: self.frame,
                };
                let mut draft = self.project.clone();
                let report = draft.strip_silence(&opts)?;
                if report.ranges.is_empty() {
                    self.note = format!(
                        "No silent pauses found (>= {:.1}s)",
                        self.silence_preset.min_silence_sec()
                    );
                    self.window.request_redraw();
                    return Ok(());
                }
                let after = Position {
                    lane: self.lane,
                    frame: report.ranges[0]
                        .mapped_frame
                        .min(draft.info().frames.saturating_sub(1)),
                };
                if let Some(next) = self.history.record(&mut self.project, before, after, draft) {
                    self.changed(
                        next,
                        &format!(
                            "Stripped {} silent pause(s) (-{:.1}s)",
                            report.ranges.len(),
                            report.duration_removed_sec
                        ),
                    );
                }
                return Ok(());
            }
            return self.start_silence_cut_preview();
        }
        if key == KeyA
            && self.dialogue_preview.is_some()
            && !self.modifiers.super_key()
            && !self.modifiers.control_key()
            && !self.modifiers.alt_key()
        {
            return self.toggle_dialogue_ab();
        }
        if matches!(key, Minus | Equal)
            && self.modifiers.alt_key()
            && !self.modifiers.super_key()
            && !self.modifiers.control_key()
        {
            self.dismiss_cut_preview();
            self.pause();
            let delta = if key == Minus { -0.05 } else { 0.05 };
            let before = Position {
                lane: self.lane,
                frame: self.frame,
            };
            if let Some(next) = self.history.apply(
                &mut self.project,
                before,
                Change::Clip(Edit::NudgeEnvelopePoint {
                    at: self.frame,
                    delta,
                }),
            )? {
                self.changed(next, "Adjusted gain envelope");
            }
            return Ok(());
        }
        if key == KeyT
            && !self.modifiers.super_key()
            && !self.modifiers.control_key()
            && !self.modifiers.alt_key()
        {
            return self.start_transcribe();
        }
        if key == KeyC
            && !self.modifiers.super_key()
            && !self.modifiers.control_key()
            && !self.modifiers.alt_key()
        {
            return self.toggle_captions_sidebar();
        }
        if key == KeyB
            && !self.modifiers.super_key()
            && !self.modifiers.control_key()
            && !self.modifiers.alt_key()
        {
            return self.toggle_burn_captions();
        }
        if matches!(
            key,
            SuperLeft
                | SuperRight
                | ControlLeft
                | ControlRight
                | ShiftLeft
                | ShiftRight
                | AltLeft
                | AltRight
        ) {
            return Ok(());
        }
        self.pause();
        let total = self.active_project().info().frames;
        match key {
            ArrowLeft => {
                self.frame = self.frame.saturating_sub(1);
                self.sync_dialogue_preview_selection();
                self.view.ensure_visible(self.frame, total);
            }
            ArrowRight => {
                self.frame = (self.frame + 1).min(total - 1);
                self.sync_dialogue_preview_selection();
                self.view.ensure_visible(self.frame, total);
            }
            Home => {
                self.frame = 0;
                self.sync_dialogue_preview_selection();
                self.view.ensure_visible(self.frame, total);
            }
            End => {
                self.frame = total - 1;
                self.sync_dialogue_preview_selection();
                self.view.ensure_visible(self.frame, total);
            }
            ArrowUp => {
                self.lane = self.lane.saturating_sub(1);
                self.sync_dialogue_preview_selection();
            }
            ArrowDown => {
                self.lane = (self.lane + 1).min(self.project.tracks.len() - 1);
                self.sync_dialogue_preview_selection();
            }
            KeyG => {
                self.dismiss_cut_preview();
                self.change(Change::Grid)?;
            }
            Minus | Equal | BracketLeft | BracketRight => {
                self.dismiss_cut_preview();
                let c = self
                    .project
                    .active(self.lane, self.frame)
                    .context("No clip at playhead")?;
                let mut gain = c.gain;
                let mut opacity = c.opacity;
                match key {
                    Minus => gain -= 0.05,
                    Equal => gain += 0.05,
                    BracketLeft => opacity -= 0.05,
                    _ => opacity += 0.05,
                }
                self.edit(Edit::Levels {
                    gain: gain.clamp(0., 1.),
                    opacity: opacity.clamp(0., 1.),
                })?;
            }
            _ => {}
        }
        Ok(())
    }
    fn drop_media(&mut self, path: &Path) -> Result<()> {
        self.dismiss_cut_preview();
        self.pause();
        if path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("json"))
        {
            self.commit_caption_edit()?;
            let patch = rust_video_engine::timeline::agent::Patch::load_file(path)?;
            let ops = patch.operations.len();
            let had_captions = self.project.captions.clone();
            let pos = Position {
                lane: self.lane,
                frame: self.frame,
            };
            if let Some(next) =
                self.history
                    .apply(&mut self.project, pos, Change::Patch(Box::new(patch)))?
            {
                if !self.smoke
                    && !self.project.captions.is_empty()
                    && self.project.captions != had_captions
                {
                    self.captions_open = true;
                    self.captions_scroll = 0.0;
                }
                self.changed(
                    next,
                    &format!(
                        "Applied agent patch ({ops} op{})",
                        if ops == 1 { "" } else { "s" }
                    ),
                );
            }
            return Ok(());
        }
        if path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("srt"))
        {
            self.commit_caption_edit()?;
            let mut draft = self.project.clone();
            let count = draft.import_srt(path)?;
            let pos = Position {
                lane: self.lane,
                frame: self.frame,
            };
            self.captions_open = true;
            self.captions_scroll = 0.0;
            if let Some(next) = self.history.record(&mut self.project, pos, pos, draft) {
                self.changed(next, &format!("Imported {count} caption(s)"));
            } else {
                self.replay = None;
                self.note = format!("Imported {count} caption(s)");
            }
            return Ok(());
        }
        if path.extension().is_some_and(|e| e == "rvt") {
            ensure!(
                !self.history.dirty(&self.project),
                "Save current project before switching"
            );
            let Session {
                file,
                project,
                history,
                lane,
                frame,
                note,
                missing,
            } = Session::open(path, false)?;
            self.replay = None;
            self.video = timeline_video(self.video.gpu.for_input(project.info()))?;
            let dirty = history.dirty(&project);
            self.history = history;
            self.drag = Drag::Idle;
            self.view.reset();
            self.view.ensure_visible(frame, project.info().frames);
            self.project = project;
            self.missing = missing;
            self.captions_open = !self.smoke && !self.project.captions.is_empty();
            self.captions_scroll = 0.0;
            self.caption_edit = None;
            self.transcribe = None;
            self.dialogue_job = None;
            self.dialogue_preview = None;
            self.cut_preview = None;
            self.window.set_ime_allowed(false);
            self.autosave_due = None;
            if let Some(wf) = &mut self.waveforms {
                wf.reset(&self.project);
            }
            if let Some(pc) = &mut self.proxies {
                pc.reset(&self.project);
            }
            self.file = file;
            self.frame = frame;
            self.lane = lane;
            self.prepared = None;
            self.audio = None;
            self.window
                .set_title(if dirty { TITLE_UNSAVED } else { TITLE_SAVED });
            self.note = note;
            return Ok(());
        }
        if !self.missing.is_empty() {
            let dropped_name = path.file_name().map(|s| s.to_string_lossy().to_lowercase());
            let target = self
                .missing
                .iter()
                .find(|m| {
                    dropped_name.as_deref()
                        == m.file_name()
                            .map(|s| s.to_string_lossy().to_lowercase())
                            .as_deref()
                })
                .cloned()
                .or_else(|| (self.missing.len() == 1).then(|| self.missing.iter().next().unwrap().clone()))
                .context(
                    "Multiple files missing | Drop a file with matching filename or run timeline relink",
                )?;
            let mut draft = self.project.clone();
            draft.relink_path(&target, path)?;
            let pos = Position {
                lane: self.lane,
                frame: self.frame,
            };
            if let Some(next) = self.history.record(&mut self.project, pos, pos, draft) {
                self.changed(next, "Relinked media");
            }
            return Ok(());
        }
        let clip = match Project::from_video(path) {
            Ok(mut p) => {
                let mut clip = p.tracks[0].remove(0);
                clip.length = rust_video_engine::timeline::media_frames_at_rate(
                    rust_video_engine::decode::Decoder::open(&clip.path)?.info(),
                    self.project.rate,
                );
                clip
            }
            Err(_)
                if path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                    matches!(
                        e.to_ascii_lowercase().as_str(),
                        "wav" | "mp3" | "m4a" | "flac" | "aac"
                    )
                }) =>
            {
                Clip {
                    path: path.canonicalize()?,
                    at: 0,
                    source: 0,
                    length: self.project.info().frames - self.frame,
                    gain: 0.2,
                    opacity: 0.,
                    rect: [0., 0., 1., 1.],
                    turn: 0,
                    muted: false,
                    audio_only: true,
                    dialogue: false,
                    envelope: Vec::new(),
                }
            }
            Err(e) => return Err(e),
        };
        let is_audio_drop = clip.audio_only;
        self.change(Change::Add(clip))?;
        if is_audio_drop && self.project.can_duck(self.lane, self.frame) {
            self.note =
                "Added music track     |     Press K or click Duck for speech ducking     |     S  Save"
                    .into();
        }
        Ok(())
    }
}

struct App {
    path: PathBuf,
    editor: Option<Editor>,
    failure: Option<anyhow::Error>,
    mode: Mode,
    confirming: bool,
}
impl App {
    fn fail(&mut self, el: &ActiveEventLoop, error: anyhow::Error) {
        self.failure = Some(error);
        el.exit();
    }
}
impl ApplicationHandler for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.editor.is_some() {
            return;
        }
        match Editor::open(el, &self.path, self.mode) {
            Ok(mut e) => {
                if e.smoke {
                    if let Err(error) = e.toggle() {
                        return self.fail(el, error);
                    }
                } else {
                    e.window.request_redraw();
                }
                self.editor = Some(e);
            }
            Err(error) => self.fail(el, error),
        }
    }
    fn window_event(&mut self, el: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        let Some(e) = &mut self.editor else { return };
        let result = match event {
            WindowEvent::CloseRequested
            | WindowEvent::KeyboardInput {
                event:
                    winit::event::KeyEvent {
                        physical_key: PhysicalKey::Code(KeyCode::Escape),
                        state: ElementState::Pressed,
                        repeat: false,
                        ..
                    },
                ..
            } => {
                if e.cancel_drags() {
                    return;
                }
                if e.cancel_caption_edit() {
                    return;
                }
                if let Some(job) = &e.export {
                    job.cancel();
                    e.note = job.status();
                    e.window.request_redraw();
                    return;
                }
                if let Some(job) = &e.dialogue_job
                    && matches!(event, WindowEvent::KeyboardInput { .. })
                {
                    job.cancel();
                    e.note = job.status();
                    e.window.request_redraw();
                    return;
                }
                if e.cut_preview.is_some() && matches!(event, WindowEvent::KeyboardInput { .. }) {
                    e.dismiss_cut_preview();
                    return;
                }
                e.cut_preview = None;
                if e.dialogue_preview.is_some()
                    && matches!(event, WindowEvent::KeyboardInput { .. })
                {
                    e.pause();
                    e.dialogue_preview = None;
                    e.audio = None;
                    e.note = HELP.into();
                    e.window.request_redraw();
                    return;
                }
                e.dialogue_job = None;
                e.dialogue_preview = None;
                if let Some(job) = &e.transcribe
                    && matches!(event, WindowEvent::KeyboardInput { .. })
                {
                    job.cancel();
                    e.note = job.status();
                    e.window.request_redraw();
                    return;
                }
                e.transcribe = None;
                if e.history.dirty(&e.project) && !self.confirming {
                    e.pause();
                    e.note = match e.flush_autosave() {
                        Ok(()) => {
                            "Unsaved changes     |     Press S to save or close again to discard"
                                .into()
                        }
                        Err(err) => format!("Autosave failed: {err} | Close again to discard"),
                    };
                    self.confirming = true;
                    e.window.request_redraw();
                } else {
                    e.discard_autosave();
                    el.exit();
                }
                return;
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                e.cancel_drags();
                e.replaying = false;
                e.replay = None;
                e.panel.rescale(&e.video.gpu, scale_factor);
                e.window.request_redraw();
                return;
            }
            WindowEvent::Resized(size) if size.width > 0 && size.height > 0 => {
                e.cancel_drags();
                e.replaying = false;
                e.replay = None;
                e.config.width = size.width;
                e.config.height = size.height;
                e.surface.configure(&e.video.gpu.device, &e.config);
                e.window.request_redraw();
                return;
            }
            WindowEvent::RedrawRequested if e.start.is_none() && !e.smoke => {
                if e.scrub.as_ref().is_some_and(|s| s.image().is_none()) {
                    return;
                }
                if let Err(err) = e.present() {
                    self.fail(el, err);
                }
                return;
            }
            WindowEvent::ModifiersChanged(modifiers) => {
                e.modifiers = modifiers.state();
                let snap = e.snap_active();
                let mut redraw = false;
                if let Drag::Trim(trim) = &mut e.drag {
                    redraw |= trim.update(e.mouse[0], snap);
                }
                if let Drag::Move(drag) = &mut e.drag
                    && drag.moved
                {
                    redraw |= drag.update(e.mouse[0], drag.dest_lane, snap);
                }
                if redraw {
                    e.window.request_redraw();
                }
                return;
            }
            WindowEvent::Focused(true) => {
                e.recheck_missing();
                return;
            }
            WindowEvent::Focused(false) => {
                e.cancel_drags();
                e.modifiers = ModifiersState::empty();
                if e.scrub.take().is_none() {
                    return;
                }
                Ok(())
            }
            _ if e.smoke || e.export.is_some() => return,
            WindowEvent::PinchGesture { delta, .. } => {
                if !e.drag.active() && e.scrub.is_none() && delta.is_finite() && delta != 0.0 {
                    let factor = (delta * 1.5).exp().clamp(0.5, 2.0);
                    e.zoom_pointer(factor);
                }
                return;
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let [win_w, win_h] = e.size();
                let top = win_h - panel::height(e.active_project().tracks.len());
                if e.captions_open
                    && !e.smoke
                    && e.mouse[1] < top
                    && e.mouse[0] >= win_w - captions::sidebar_width(win_w)
                {
                    let scale_factor = e.window.scale_factor() as f32;
                    let dy = match delta {
                        MouseScrollDelta::LineDelta(_, y) => y * 28.0,
                        MouseScrollDelta::PixelDelta(pos) => pos.y as f32 / scale_factor,
                    };
                    if dy != 0.0 {
                        let sw = captions::sidebar_width(win_w);
                        let max_sc = captions::max_scroll(
                            e.active_project(),
                            e.caption_edit.as_ref(),
                            sw,
                            top.max(1.0),
                        );
                        e.captions_scroll = (e.captions_scroll - dy).clamp(0.0, max_sc);
                        e.window.request_redraw();
                    }
                    return;
                }
                if !e.drag.active() && e.scrub.is_none() {
                    let scale_factor = e.window.scale_factor() as f32;
                    let (dx, dy) = match delta {
                        MouseScrollDelta::LineDelta(x, y) => (x * 36.0, y * 36.0),
                        MouseScrollDelta::PixelDelta(pos) => {
                            (pos.x as f32 / scale_factor, pos.y as f32 / scale_factor)
                        }
                    };
                    if e.modifiers.super_key() || e.modifiers.control_key() {
                        if dy != 0.0 {
                            let factor = (f64::from(dy) / 120.0).exp().clamp(0.5, 2.0);
                            e.zoom_pointer(factor);
                        }
                    } else {
                        let scroll_px = if e.modifiers.shift_key() && dy != 0.0 {
                            -dy
                        } else if dx != 0.0 {
                            -dx
                        } else {
                            0.0
                        };
                        if scroll_px != 0.0
                            && e.view.scroll_pixels(
                                scroll_px,
                                e.size()[0],
                                e.active_project().info().frames,
                            )
                        {
                            e.window.request_redraw();
                        }
                    }
                }
                return;
            }
            WindowEvent::CursorMoved { position, .. } => {
                e.mouse = position.to_logical::<f32>(e.window.scale_factor()).into();
                let snap = e.snap_active();
                if let Drag::Scroll(grab_offset) = e.drag {
                    let [w, _] = e.size();
                    let total = e.active_project().info().frames;
                    let start = e
                        .view
                        .start_from_thumb_left(e.mouse[0] - grab_offset, total, w);
                    if e.view.set_start(start, total) {
                        e.window.request_redraw();
                    }
                } else if matches!(e.drag, Drag::Level(_)) {
                    let width = e.size()[0];
                    let x = e.mouse[0];
                    if let Drag::Level(drag) = &mut e.drag
                        && drag.update(x, width)
                    {
                        if drag.kind == panel::SliderKind::Opacity {
                            e.prepared = None;
                        }
                        e.window.request_redraw();
                    }
                } else if let Drag::Trim(trim) = &mut e.drag {
                    if trim.update(e.mouse[0], snap) {
                        e.window.request_redraw();
                    }
                } else if matches!(e.drag, Drag::Move(_)) {
                    let h = e.size()[1];
                    let top = h - panel::height(e.project.tracks.len()) + panel::TOOLS;
                    let max_lane = e.project.tracks.len().saturating_sub(1);
                    let row_h = panel::row_height(e.project.tracks.len());
                    let dest_lane = if e.mouse[1] < top {
                        0
                    } else {
                        (((e.mouse[1] - top) / row_h) as usize).min(max_lane)
                    };
                    if let Drag::Move(drag) = &mut e.drag
                        && drag.update(e.mouse[0], dest_lane, snap)
                    {
                        e.window.set_cursor(CursorIcon::Grabbing);
                        e.window.request_redraw();
                    }
                } else {
                    let [w, h] = e.size();
                    let top = h - panel::height(e.project.tracks.len());
                    let over_slider = e.scrub.is_none()
                        && matches!(
                            panel::inspector_at(
                                e.mouse[0],
                                e.mouse[1] - top,
                                w,
                                e.preview_project(),
                                e.lane,
                                e.frame,
                                e.dialogue_job.is_some()
                                    || e.dialogue_preview.as_ref().is_some_and(
                                        |ab| ab.matches_clip(&e.project, e.lane, e.frame)
                                    ),
                            ),
                            Some(panel::InspectorHit::Slider(_))
                        );
                    let over_edge = e.scrub.is_none() && e.trim_handle().is_some();
                    e.window.set_cursor(if over_edge || over_slider {
                        CursorIcon::EwResize
                    } else {
                        CursorIcon::Default
                    });
                }
                return;
            }
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Left,
                ..
            } => e.pointer(state == ElementState::Pressed),
            WindowEvent::Ime(ime) if e.caption_edit.is_some() => {
                if let Some(ed) = &mut e.caption_edit
                    && ed.handle_ime(ime)
                {
                    e.window.request_redraw();
                }
                return;
            }
            WindowEvent::KeyboardInput { .. }
                if matches!(e.drag, Drag::Trim(_) | Drag::Level(_)) =>
            {
                return;
            }
            WindowEvent::KeyboardInput { event, .. }
                if e.caption_edit.is_some() && event.state == ElementState::Pressed =>
            {
                let outcome = e
                    .caption_edit
                    .as_mut()
                    .map_or(captions::EditOutcome::Noop, |ed| {
                        ed.handle_key(&event, e.modifiers)
                    });
                match outcome {
                    captions::EditOutcome::Continue => {
                        e.window.request_redraw();
                        return;
                    }
                    captions::EditOutcome::Noop => return,
                    captions::EditOutcome::Cancel => {
                        e.cancel_caption_edit();
                        return;
                    }
                    captions::EditOutcome::Commit => e.commit_caption_edit().map(|_| ()),
                }
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                let PhysicalKey::Code(key) = event.physical_key else {
                    return;
                };
                if key == KeyCode::Escape && e.cancel_drags() {
                    return;
                }
                if e.drag.active() {
                    return;
                }
                let zoom = view::shortcut(key, e.modifiers);
                if event.repeat
                    && !matches!(
                        key,
                        KeyCode::ArrowLeft
                            | KeyCode::ArrowRight
                            | KeyCode::ArrowDown
                            | KeyCode::ArrowUp
                    )
                    && !matches!(zoom, Some(view::ZoomAction::In | view::ZoomAction::Out))
                {
                    return;
                }
                if let Some(action) = zoom {
                    e.zoom_with_action(action);
                    return;
                }
                if key == KeyCode::KeyN
                    && !e.modifiers.super_key()
                    && !e.modifiers.control_key()
                    && !e.modifiers.alt_key()
                {
                    e.toggle_snap();
                    return;
                }
                e.scrub = None;
                if let Some(direction) = history::shortcut(key, e.modifiers) {
                    e.restore(direction);
                    Ok(())
                } else {
                    e.key(key)
                }
            }
            WindowEvent::DroppedFile(path) => {
                e.cancel_drags();
                e.scrub = None;
                e.drop_media(&path)
            }
            _ => return,
        };
        self.confirming = false;
        if let Err(err) = result {
            e.pause();
            e.note = typeface::ascii_label(&err.to_string());
        }
        e.window.request_redraw();
    }
    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        if let Some(e) = &mut self.editor
            && let Err(err) = e.tick(el)
        {
            self.fail(el, err);
        }
    }
}

pub fn run(path: &Path, smoke: bool) -> Result<()> {
    launch(path, if smoke { Mode::Smoke } else { Mode::Preview })
}
pub fn trace(path: &Path, with_panel: bool, through: u32) -> Result<()> {
    launch(
        path,
        Mode::Trace {
            with_panel,
            through,
        },
    )
}
pub fn resume(path: &Path, delay_ms: u64, trials: usize) -> Result<()> {
    launch(path, Mode::Resume { delay_ms, trials })
}
pub fn soak(path: &Path, cycles: usize) -> Result<()> {
    launch(path, Mode::Soak(cycles))
}
fn launch(path: &Path, mode: Mode) -> Result<()> {
    let mut app = App {
        path: path.canonicalize()?,
        editor: None,
        failure: None,
        mode,
        confirming: false,
    };
    EventLoop::new()?.run_app(&mut app)?;
    if let Some(err) = app.failure {
        return Err(err);
    }
    ensure!(
        app.editor.is_some_and(|e| e.complete()),
        "Incomplete timeline smoke run"
    );
    Ok(())
}

pub fn poster(
    video: &Compositor,
    view: &wgpu::TextureView,
    [width, height]: [u32; 2],
    project: &Project,
    frame: u32,
) -> Result<()> {
    let panel = panel::Panel::new(&video.gpu, 1.);
    let waveforms = rust_video_engine::audio::waveform::Waveform::from_project(project);
    let image_height = height - panel::height(project.tracks.len()) as u32;
    video.draw(view, [width, image_height], false)?;
    panel.draw(
        &video.gpu,
        view,
        [width as f32, height as f32],
        project,
        panel::Status {
            scale_override: None,
            view: view::View::fit(),
            frame,
            lane: 0,
            playing: false,
            history: None,
            snap_enabled: true,
            captions_open: false,
            snap_guide: None,
            move_ghost: None,
            waveforms: Some(panel::Waveforms::Map(&waveforms)),
            missing: None,
            dialogue: None,
            cut_preview: None,
            note: HELP,
        },
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_video_engine::{
        audio::{EXPORT_RATE, timeline::TimelineMix},
        decode::Decoder,
        timeline::mp4,
    };

    #[test]
    #[ignore = "requires VIDEO_SAMPLE with at least 1000 frames, Metal and FFmpeg"]
    fn p72_zoom_scroll_move_trim_snap_and_mp4_round_trip() -> Result<()> {
        let source = PathBuf::from(std::env::var_os("VIDEO_SAMPLE").unwrap());
        let mut p = Project::demo(&source, 1, 90, false)?;
        let seg = p.tracks[0][0].clone();
        p.add(
            0,
            Clip {
                at: 90,
                source: 270,
                length: 90,
                ..seg.clone()
            },
        )?;
        p.add(
            0,
            Clip {
                at: 180,
                source: 600,
                length: 90,
                ..seg.clone()
            },
        )?;
        p.add(
            1,
            Clip {
                at: 45,
                source: 900,
                length: 60,
                gain: 0.0,
                opacity: 0.5,
                rect: [0.55, 0.05, 0.4, 0.4],
                ..seg
            },
        )?;
        let original = p.clone();
        let mut history = History::new(&p);

        // 1. Zoom in 3x around pointer and exercise horizontal scrolling + scrollbar mapping.
        let width = 1000.0;
        let total = p.info().frames;
        assert_eq!(total, 270);
        let mut view = view::View::fit();
        assert!(view.zoom_at(3.0, 400.0, width, total));
        assert!(view.is_zoomed(total));
        assert!(view.scroll_pixels(200.0, width, total));
        let (thumb_left, thumb_w) = view.scrollbar_thumb(total, width);
        let shifted = thumb_left + 120.0;
        let start = view.start_from_thumb_left(shifted, total, width);
        assert!(view.set_start(start, total));
        let (round_left, _) = view.scrollbar_thumb(total, width);
        assert!((round_left - shifted).abs() < 0.01);
        assert!((view.scrollbar_thumb(total, width).1 - thumb_w).abs() < 0.01);

        // 2. Move Track 2 overlay clip near frame 90 seam on Track 1 -> snaps to exact frame 90.
        view.reset();
        let fit_scale = view.scale(total, width);
        let mut drag = MoveDrag::start(&p, 1, 0, fit_scale.x_of(75.0), 75, fit_scale, 0);
        assert!(drag.update(fit_scale.x_of(75.0 + 44.0), 1, true));
        assert_eq!(drag.target_at, 90);
        assert_eq!(drag.snapped, Some(90));
        assert!(snap::move_valid(&p, 1, 0, 1, 90, 60));
        assert!(!snap::move_valid(&p, 1, 0, 0, 90, 60));

        let before_move = Position { lane: 1, frame: 75 };
        let after_move = history
            .apply(
                &mut p,
                before_move,
                Change::Clip(Edit::Move { lane: 1, at: 90 }),
            )?
            .unwrap();
        assert_eq!(p.tracks[1][0].at, 90);
        let after_move_project = p.clone();

        // 3. Zoomed trim on Track 1 clip 3 end edge with playhead at frame 240.
        let mut zoom = view::View::fit();
        zoom.zoom_on_frame(2.5, 240, width, total);
        let zoom_scale = zoom.scale(total, width);
        let origin_x = zoom_scale.x_of(270.0) - 2.0;
        let near_240 = origin_x - (29.5 * zoom_scale.px_per_frame) as f32;
        let mut trim = trim::Trim::start(&p, 0, 2, trim::Edge::End, origin_x, zoom_scale, 240)?;
        assert!(trim.update(near_240, true));
        assert_eq!(trim.preview.tracks[0][2].end(), 240);
        assert_eq!(trim.snapped, Some(240));
        // Alt bypass moves off 240 without snapping.
        assert!(trim.update(near_240, false));
        assert_eq!(trim.snapped, None);
        assert_eq!(trim.preview.tracks[0][2].end(), 241);
        // Cancel by dropping without recording leaves project unchanged.
        drop(trim);
        assert_eq!(p, after_move_project);

        // Commit the snapped trim (270 -> 240 frames = 8.0s).
        let mut committed =
            trim::Trim::start(&p, 0, 2, trim::Edge::End, origin_x, zoom_scale, 240)?;
        assert!(committed.update(near_240, true));
        assert_eq!(committed.preview.info().frames, 240);
        let after_trim = history
            .record(&mut p, after_move, committed.position(), committed.preview)
            .unwrap();
        assert_eq!(after_trim.frame, 239);
        assert_eq!(p.info().frames, 240);
        let edited = p.clone();

        // 4. Undo and redo restore both edits in one step each.
        assert_eq!(history.restore(&mut p, Direction::Undo), Some(after_move));
        assert_eq!(p, after_move_project);
        assert_eq!(history.restore(&mut p, Direction::Undo), Some(before_move));
        assert_eq!(p, original);
        assert_eq!(history.restore(&mut p, Direction::Redo), Some(after_move));
        assert_eq!(history.restore(&mut p, Direction::Redo), Some(after_trim));
        assert_eq!(p, edited);

        // 5. Render zoomed panel with MoveGhost and snap guide at both 1000x820 and 800x620.
        let gpu = gpu::Gpu::new(&gpu::instance(), p.info(), None)?;
        let panel = panel::Panel::new(&gpu, 1.);
        for [w, h] in [[1000u32, 820u32], [800u32, 620u32]] {
            let target = gpu.target_size([w, h]);
            panel.draw(
                &gpu,
                &target.create_view(&Default::default()),
                [w as f32, h as f32],
                &p,
                panel::Status {
                    scale_override: Some(zoom_scale),
                    view: zoom,
                    frame: 240,
                    lane: 0,
                    playing: false,
                    history: Some(&history),
                    snap_enabled: true,
                    captions_open: false,
                    snap_guide: Some(240),
                    move_ghost: Some(panel::MoveGhost {
                        lane: 1,
                        at: 90,
                        length: 60,
                        valid: true,
                    }),
                    waveforms: None,
                    missing: None,
                    dialogue: None,
                    cut_preview: None,
                    note: HELP,
                },
            );
            let _ = gpu.readback(&target)?;
        }

        // 6. Export MP4 and confirm video info and non-empty 48 kHz stereo audio.
        let dir = tempfile::tempdir()?;
        let movie = dir.path().join("p72.mp4");
        mp4::export(&p, &movie, |_| Ok(()))?;
        let out_info = Decoder::open(&movie)?.info();
        assert_eq!(out_info, p.info());
        assert_eq!(out_info.frames, 240);
        let decoded = Project::from_video(&movie)?;
        let mix = TimelineMix::open(&decoded, EXPORT_RATE)?;
        let mut block = [0.0f32; 4096];
        mix.render(EXPORT_RATE as usize, &mut block);
        assert!(block.iter().any(|&s| s.abs() > 0.001));
        Ok(())
    }

    #[test]
    fn move_drag_snaps_to_parked_playhead_and_plain_click_seeks_to_grab_frame() {
        let p: Project = serde_json::from_str(
            r#"{
            "version":1,"size":[640,360],"rate":[30,1],
            "tracks":[[
                {"path":"a.mp4","at":45,"source":0,"length":40,
                 "gain":1.0,"opacity":1.0,"rect":[0,0,1,1],"audio_only":false},
                {"path":"a.mp4","at":200,"source":0,"length":40,
                 "gain":1.0,"opacity":1.0,"rect":[0,0,1,1],"audio_only":false}
            ]]
        }"#,
        )
        .unwrap();
        let scale = view::View::fit().scale(p.info().frames, 1000.0);
        // Playhead is parked at 120; user clicks clip at frame 75 (origin_x).
        let mut drag = MoveDrag::start(&p, 0, 0, scale.x_of(75.0), 75, scale, 120);
        assert_eq!(drag.grab_frame, 75);
        assert!(drag.targets.contains(&120));
        assert!(!drag.targets.contains(&75));
        assert!(!drag.moved);
        // Dragging right by +74 frames puts raw leading edge at 119 -> snaps to parked playhead 120.
        assert!(drag.update(scale.x_of(75.0 + 74.0), 0, true));
        assert_eq!(drag.target_at, 120);
        assert_eq!(drag.snapped, Some(120));
    }

    fn write_alternating_wav(path: &Path, seconds: usize) -> Result<()> {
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
            // Even seconds are loud tone bursts (0.85); odd seconds are pure silence.
            let sec = i / rate as usize;
            let s = if sec.is_multiple_of(2) {
                (i as f32 * 0.057).sin() * 0.85
            } else {
                0.0
            };
            let v = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
            data.extend_from_slice(&v.to_le_bytes());
            data.extend_from_slice(&v.to_le_bytes());
        }
        std::fs::write(path, data)?;
        Ok(())
    }

    #[test]
    #[ignore = "requires VIDEO_SAMPLE with at least 300 frames, Metal and FFmpeg"]
    fn p73_waveforms_follow_zoom_trim_mute_gain_and_poster() -> Result<()> {
        use rust_video_engine::audio::waveform::Waveform;

        let dir = tempfile::tempdir()?;
        let source = PathBuf::from(std::env::var_os("VIDEO_SAMPLE").unwrap());
        let wav = dir.path().join("bed.wav");
        write_alternating_wav(&wav, 6)?;

        let mut p = Project::demo(&source, 1, 90, false)?;
        let seg = p.tracks[0][0].clone();
        p.add(
            0,
            Clip {
                at: 90,
                source: 180,
                length: 90,
                ..seg.clone()
            },
        )?;
        p.add(
            1,
            Clip {
                path: wav.clone(),
                at: 0,
                source: 0,
                length: 180, // 6 s @ 30 fps
                gain: 0.8,
                opacity: 0.0,
                rect: [0., 0., 1., 1.],
                turn: 0,
                muted: false,
                audio_only: true,
                dialogue: false,
                envelope: Vec::new(),
            },
        )?;

        // Decode waveforms and confirm burst/silence alignment at 48 kHz.
        let map = Waveform::from_project(&p);
        let wf = map.get(&wav).expect("expected wav waveform");
        assert_eq!(wf.total_samples(), 6 * EXPORT_RATE as usize);
        let burst = wf.peak_in_range(0, EXPORT_RATE as usize);
        // Step past the single 256-sample boundary block at 48,000 samples.
        let gap = wf.peak_in_range(EXPORT_RATE as usize + 512, 2 * EXPORT_RATE as usize - 512);
        assert!((burst - 0.85).abs() < 0.01, "expected ~0.85, got {burst}");
        assert_eq!(gap, 0.0);

        // Trim the audio clip's start forward by 30 frames (1 s): the visible start
        // now begins on the silent odd second (source frames 30..60).
        p.edit(
            1,
            0,
            Edit::Trim {
                skip: 30,
                length: 150,
            },
        )?;
        assert_eq!(p.tracks[1][0].source, 30);

        // Render poster with waveforms at 1000x820 and verify bright teal bars appear
        // on loud even seconds (frames 60..90 -> source 60..90) and not on silent second (30..60).
        let gpu = gpu::Gpu::new(&gpu::instance(), p.info(), None)?;
        let target = gpu.target_size([1000, 820]);
        let view_tex = target.create_view(&Default::default());
        let mut comp = Compositor::new(gpu);
        comp.prepare(&p, 0)?;
        poster(&comp, &view_tex, [1000, 820], &p, 0)?;
        let pixels = comp.gpu.readback(&target)?;
        let scale = view::View::fit().scale(p.info().frames, 1000.0);
        let top = 820usize - panel::height(2) as usize + panel::TOOLS as usize;
        let sample_y = top + panel::row_height(2) as usize + 22;
        let loud_x = scale.x_of(75.0).round() as usize;
        let silent_x = scale.x_of(45.0).round() as usize;
        let px = |x: usize, y: usize| -> [u8; 3] {
            let i = (y * 1000 + x) * 4;
            [pixels[i], pixels[i + 1], pixels[i + 2]]
        };
        let loud_px = px(loud_x, sample_y);
        let silent_px = px(silent_x, sample_y);
        assert!(
            loud_px[1] > silent_px[1] + 50,
            "expected loud bar {loud_px:?} brighter than silent trough {silent_px:?}"
        );

        // Verify zoomed + muted + reduced gain rendering stays clean and within bounds.
        let panel = panel::Panel::new(&comp.gpu, 1.);
        let mut zoomed = view::View::fit();
        zoomed.zoom_on_frame(2.5, 90, 1000.0, p.info().frames);
        let mut muted_p = p.clone();
        muted_p.edit(1, 30, Edit::ToggleMute)?;
        let ztarget = comp.gpu.target_size([1000, 820]);
        panel.draw(
            &comp.gpu,
            &ztarget.create_view(&Default::default()),
            [1000., 820.],
            &muted_p,
            panel::Status {
                scale_override: None,
                view: zoomed,
                frame: 90,
                lane: 1,
                playing: false,
                history: None,
                snap_enabled: true,
                captions_open: false,
                snap_guide: None,
                move_ghost: None,
                waveforms: Some(panel::Waveforms::Map(&map)),
                missing: None,
                dialogue: None,
                cut_preview: None,
                note: HELP,
            },
        );
        let zpx = comp.gpu.readback(&ztarget)?;
        let gutter = (sample_y * 1000 + 55) * 4;
        assert_eq!(&zpx[gutter..gutter + 3], &[18, 23, 32]);

        // Export MP4 and confirm video + audio match project duration and rate.
        let movie = dir.path().join("p73.mp4");
        mp4::export(&p, &movie, |_| Ok(()))?;
        let out_info = Decoder::open(&movie)?.info();
        assert_eq!(out_info, p.info());
        assert_eq!(out_info.frames, 180);
        let decoded = Project::from_video(&movie)?;
        let mix = TimelineMix::open(&decoded, EXPORT_RATE)?;
        let mut block = [0.0f32; 4096];
        mix.render(EXPORT_RATE as usize * 2, &mut block);
        assert!(block.iter().any(|&s| s.abs() > 0.01));
        Ok(())
    }

    #[test]
    #[ignore = "requires VIDEO_SAMPLE with at least 300 frames, Metal and FFmpeg"]
    fn p74_rotate_detach_sliders_and_mp4_round_trip() -> Result<()> {
        let source = PathBuf::from(std::env::var_os("VIDEO_SAMPLE").unwrap());
        let mut p = Project::demo(&source, 1, 90, false)?;
        let seg = p.tracks[0][0].clone();
        p.add(
            1,
            Clip {
                at: 30,
                source: 150,
                length: 60,
                gain: 0.0,
                opacity: 0.9,
                rect: [0.55, 0.05, 0.4, 0.4],
                turn: 0,
                ..seg
            },
        )?;
        let original = p.clone();
        let mut history = History::new(&p);

        // 1. Rotate track 0 clip 90 degrees clockwise (1 undo step).
        let pos0 = Position { lane: 0, frame: 10 };
        let after_rot = history
            .apply(&mut p, pos0, Change::Clip(Edit::Rotate))?
            .unwrap();
        assert_eq!(p.tracks[0][0].turn, 1);

        // 2. Detach audio skips video lane 1 and creates audio-only lane 2 (1 undo step).
        let after_detach = history
            .apply(&mut p, after_rot, Change::DetachAudio)?
            .unwrap();
        assert_eq!(after_detach.lane, 2);
        assert_eq!(p.tracks[0][0].gain, 0.0);
        assert!(p.tracks[2][0].audio_only);
        assert_eq!(p.tracks[2][0].gain, 1.0);

        // 3. Volume slider drag across multiple positions produces 1 undo step; cancel produces 0.
        let width = 1000.0;
        let mut vol = LevelDrag::start(&p, 2, 10, panel::SliderKind::Volume, 500.0, width).unwrap();
        vol.update(700.0, width);
        vol.update(540.0, width);
        let expected_vol = vol.value;
        drop(LevelDrag::start(
            &p,
            2,
            10,
            panel::SliderKind::Volume,
            300.0,
            width,
        ));
        let after_vol = history
            .record(&mut p, after_detach, after_detach, vol.preview)
            .unwrap();
        assert_eq!(p.tracks[2][0].gain, expected_vol);

        // 4. Opacity slider drag on overlay track 1 produces 1 undo step.
        let overlay_pos = Position { lane: 1, frame: 45 };
        let mut op = LevelDrag::start(&p, 1, 45, panel::SliderKind::Opacity, 800.0, width).unwrap();
        op.update(750.0, width);
        let expected_op = op.value;
        let after_op = history
            .record(&mut p, overlay_pos, overlay_pos, op.preview)
            .unwrap();
        assert_eq!(p.tracks[1][0].opacity, expected_op);
        let final_state = p.clone();

        // 5. Undo and redo restore every single step cleanly.
        assert_eq!(history.restore(&mut p, Direction::Undo), Some(overlay_pos));
        assert_eq!(p.tracks[1][0].opacity, 0.9);
        assert_eq!(history.restore(&mut p, Direction::Undo), Some(after_detach));
        assert_eq!(p.tracks[2][0].gain, 1.0);
        assert_eq!(history.restore(&mut p, Direction::Undo), Some(after_rot));
        assert_eq!(p.tracks.len(), 2);
        assert_eq!(p.tracks[0][0].gain, 1.0);
        assert_eq!(history.restore(&mut p, Direction::Undo), Some(pos0));
        assert_eq!(p, original);
        for _ in 0..4 {
            assert!(history.restore(&mut p, Direction::Redo).is_some());
        }
        assert_eq!(after_vol, after_detach);
        assert_eq!(after_op, overlay_pos);
        assert_eq!(p, final_state);

        // 6. Render poster and export MP4, confirming rotated video + detached audio.
        let gpu = gpu::Gpu::new(&gpu::instance(), p.info(), None)?;
        let target = gpu.target_size([1000, 820]);
        let mut comp = Compositor::new(gpu);
        comp.prepare(&p, 45)?;
        poster(
            &comp,
            &target.create_view(&Default::default()),
            [1000, 820],
            &p,
            45,
        )?;
        let _ = comp.gpu.readback(&target)?;

        let dir = tempfile::tempdir()?;
        let movie = dir.path().join("p74.mp4");
        mp4::export(&p, &movie, |_| Ok(()))?;
        assert_eq!(Decoder::open(&movie)?.info(), p.info());
        let decoded = Project::from_video(&movie)?;
        let mix = TimelineMix::open(&decoded, EXPORT_RATE)?;
        let mut block = [0.0f32; 4096];
        mix.render(EXPORT_RATE as usize, &mut block);
        assert!(block.iter().any(|&s| s.abs() > 0.005));
        Ok(())
    }

    #[test]
    #[ignore = "requires VIDEO_SAMPLE with at least 90 frames, Metal and FFmpeg"]
    fn p75_unicode_autosave_relink_and_auto_proxy_round_trip() -> Result<()> {
        use std::sync::atomic::AtomicBool;

        let source = PathBuf::from(std::env::var_os("VIDEO_SAMPLE").unwrap());
        let dir = tempfile::tempdir()?;
        let unicode_dir = dir.path().join("Test project 🐝 P75");
        let proxy_dir = dir.path().join("Proxy cache 🐝");
        std::fs::create_dir_all(&unicode_dir)?;
        let clip_copy = unicode_dir.join("Source 🐝.mp4");
        std::fs::copy(&source, &clip_copy)?;
        let rvt = unicode_dir.join("Test cut 🐝.rvt");

        // 1. Save a Unicode project and verify background autosave + crash recovery + undo to saved.
        let saved = Project::demo(&clip_copy, 1, 60, false)?;
        saved.save(&rvt, false)?;
        let mut edited = saved.clone();
        edited.edit(0, 10, Edit::Rotate)?;
        Project::write_autosave(&rvt, &saved, &edited, 0, 10)?;
        assert!(Project::autosave_path(&rvt).is_file());

        let rec = Project::load_autosave(&rvt, &saved)?.expect("expected autosave recovery");
        assert_eq!(rec.project, edited);
        let mut active = saved.clone();
        let mut history = History::new(&saved);
        history.record(
            &mut active,
            Position { lane: 0, frame: 0 },
            Position {
                lane: rec.lane,
                frame: rec.frame,
            },
            rec.project,
        );
        assert!(history.dirty(&active));
        assert_eq!(
            history.restore(&mut active, Direction::Undo),
            Some(Position { lane: 0, frame: 0 })
        );
        assert!(!history.dirty(&active));
        assert_eq!(active, saved);
        history.restore(&mut active, Direction::Redo);
        let mut file = ProjectFile::new(&rvt, &saved)?;
        file.recovery(&saved)?;
        file.save(&active)?;
        assert!(!Project::autosave_path(&rvt).exists());

        // 2. Build an isolated cached proxy, verify scrub uses it, and confirm no sibling proxy is left.
        let mut pc = proxy_cache::ProxyCache::new(proxy_dir.clone(), 64 << 20)?;
        pc.sync(&active);
        let deadline = Instant::now() + Duration::from_secs(30);
        while pc.has_pending() && Instant::now() < deadline {
            pc.poll();
            std::thread::sleep(Duration::from_millis(50));
        }
        pc.poll();
        let ready = pc.ready_map();
        let proxy_file = ready
            .get(&clip_copy.canonicalize()?)
            .expect("expected generated proxy in isolated cache");
        assert!(proxy_file.starts_with(&proxy_dir));
        assert!(
            !unicode_dir.join("Source 🐝.mp4.proxy.mp4").exists(),
            "auto-proxy must not write sibling files into source folder"
        );
        let gpu = gpu::Gpu::new(&gpu::instance(), active.info(), None)?;
        let mut scrub = scrub::Scrub::start_with_proxies(&gpu, &active, 20, ready)?;
        let scrub_deadline = Instant::now() + Duration::from_secs(15);
        while !scrub.poll()? {
            ensure!(Instant::now() < scrub_deadline, "scrub timeout");
            std::thread::sleep(Duration::from_millis(2));
        }
        let (_, shown, using_proxy) = scrub.image().expect("expected scrub frame");
        assert_eq!(shown, 20);
        assert!(using_proxy, "expected scrub to use cached proxy");
        drop(scrub);

        // 3. Move source file to trigger missing-media detection, inspect, then relink cleanly.
        let moved_dir = unicode_dir.join("New folder 🐝");
        std::fs::create_dir_all(&moved_dir)?;
        let moved_clip = moved_dir.join("Moved source 🐝.mp4");
        std::fs::rename(&clip_copy, &moved_clip)?;
        assert!(Project::open(&rvt).is_err());
        let mut offline = Project::open_allowing_missing(&rvt)?;
        assert_eq!(offline.missing_media().len(), 1);
        assert_eq!(offline.relink("--all-missing", &moved_clip)?, 1);
        assert!(!offline.has_missing_media());
        offline.save(&rvt, true)?;
        assert_eq!(Project::open(&rvt)?, offline);

        // 4. Export full-res rotated MP4 directly to a Unicode path (never proxy resolution).
        let out_mp4 = unicode_dir.join("Test export 🐝.mp4");
        mp4::export(&offline, &out_mp4, |_| Ok(()))?;
        assert_eq!(Decoder::open(&out_mp4)?.info(), offline.info());

        // 5. Ensure clear_cache_in cleans up the isolated cache directory.
        let cancel = AtomicBool::new(false);
        assert!(
            rust_video_engine::proxy::ensure_cached(
                &moved_clip,
                Decoder::open(&moved_clip)?.info(),
                &proxy_dir,
                &cancel
            )?
            .is_some()
        );
        assert!(rust_video_engine::proxy::clear_cache_in(&proxy_dir)? >= 1);
        Ok(())
    }

    #[test]
    #[ignore = "requires VIDEO_SAMPLE with at least 90 frames, Metal and FFmpeg"]
    fn p76_captions_srt_unicode_burn_in_and_mp4_round_trip() -> Result<()> {
        let source = PathBuf::from(std::env::var_os("VIDEO_SAMPLE").unwrap());
        let dir = tempfile::tempdir()?;
        let srt_in = dir.path().join("unicode.srt");
        std::fs::write(
            &srt_in,
            "\u{FEFF}1\r\n00:00:00,000 --> 00:00:01,500\r\nHello! Test glyphs ắ ệ ư.\r\n\r\n2\r\n00:00:01,500 --> 00:00:03,000\r\nGlyphs 日 あ 🐝\r\n",
        )?;

        let mut p = Project::demo(&source, 1, 90, false)?;
        assert_eq!(p.import_srt(&srt_in)?, 2);
        assert_eq!(p.captions[0].at, 0);
        assert_eq!(p.captions[0].length, 45);
        assert_eq!(p.captions[1].at, 45);
        assert_eq!(p.captions[1].length, 45);

        // Save/reopen preserves UTF-8 captions and SRT export round-trips cleanly.
        let rvt = dir.path().join("captions.rvt");
        p.save(&rvt, false)?;
        assert_eq!(Project::open(&rvt)?, p);
        let srt_out = dir.path().join("out.srt");
        assert_eq!(p.export_srt(&srt_out, false)?, 2);
        let mut reloaded = Project::open(&rvt)?;
        reloaded.import_srt(&srt_out)?;
        assert_eq!(reloaded.captions, p.captions);

        // Compare compositor output with captions enabled vs hidden on frame 10.
        let gpu = gpu::Gpu::new(&gpu::instance(), p.info(), None)?;
        let target = gpu.target_size(p.size);
        let view_tex = target.create_view(&Default::default());
        let mut comp = Compositor::new(gpu);
        comp.prepare(&p, 10)?;
        comp.draw(&view_tex, p.size, true)?;
        let burned = comp.gpu.readback(&target)?;

        let mut hidden = p.clone();
        hidden.hide_captions = true;
        comp.prepare(&hidden, 10)?;
        comp.draw(&view_tex, p.size, true)?;
        let clean = comp.gpu.readback(&target)?;

        // Bottom caption band must differ strongly; top region must stay byte-identical.
        let w = p.size[0] as usize;
        let h = p.size[1] as usize;
        let top_bytes = w * (h / 4) * 4;
        assert_eq!(&burned[..top_bytes], &clean[..top_bytes]);
        let bot_start = w * (h * 3 / 4) * 4;
        let changed = burned[bot_start..]
            .chunks_exact(4)
            .zip(clean[bot_start..].chunks_exact(4))
            .filter(|(a, b)| a[0].abs_diff(b[0]) > 20 || a[1].abs_diff(b[1]) > 20)
            .count();
        assert!(
            changed > 500,
            "expected visible burned-in subtitle pixels, got {changed}"
        );

        // Export MP4 with burned-in captions and verify decoded frame differs from clean export.
        let mp4_burned = dir.path().join("burned.mp4");
        let mp4_clean = dir.path().join("clean.mp4");
        mp4::export(&p, &mp4_burned, |_| Ok(()))?;
        mp4::export(&hidden, &mp4_clean, |_| Ok(()))?;
        let mut d_burned = Decoder::open(&mp4_burned)?;
        let mut d_clean = Decoder::open(&mp4_clean)?;
        let fb = d_burned.read(10)?;
        let fc = d_clean.read(10)?;
        let mut y_diff = 0usize;
        for row in (h * 3 / 4)..h {
            let a = &fb.planes[0];
            let b = &fc.planes[0];
            for col in 0..w {
                let va = a.bytes[row * a.stride as usize + col];
                let vb = b.bytes[row * b.stride as usize + col];
                if va.abs_diff(vb) > 25 {
                    y_diff += 1;
                }
            }
        }
        assert!(
            y_diff > 500,
            "expected burned-in subtitle in MP4 output, got {y_diff}"
        );
        Ok(())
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

    fn rms_range(mix: &TimelineMix, start_frame: u32, end_frame: u32, project: &Project) -> f32 {
        let info = project.info();
        let s0 = rust_video_engine::audio::sample_at(start_frame, info, mix.rate);
        let s1 = rust_video_engine::audio::sample_at(end_frame, info, mix.rate);
        let mut buf = vec![0.0f32; (s1 - s0) * 2];
        mix.render(s0, &mut buf);
        let sum_sq: f64 = buf.iter().map(|&v| f64::from(v) * f64::from(v)).sum();
        (sum_sq / buf.len() as f64).sqrt() as f32
    }

    #[test]
    #[ignore = "requires VIDEO_SAMPLE with at least 300 frames, Metal and FFmpeg"]
    fn p77_music_ducking_envelope_preview_wav_and_mp4_parity() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let source = PathBuf::from(std::env::var_os("VIDEO_SAMPLE").unwrap());
        let music = dir.path().canonicalize()?.join("music.wav");
        write_sine_wav(&music, 6, 440.0, 0.8)?;

        // Track 1: two dialogue video clips with a 2-second silent gap in between.
        let mut p = Project::demo(&source, 1, 45, false)?;
        p.tracks[0][0].at = 30;
        let second = Clip {
            at: 135,
            source: 180,
            length: 35,
            ..p.tracks[0][0].clone()
        };
        p.add(0, second)?;
        // Track 2: continuous background music bed (0..180 @ 50% base gain).
        p.add(
            1,
            Clip {
                path: music.clone(),
                at: 0,
                source: 0,
                length: 180,
                gain: 0.5,
                opacity: 0.0,
                rect: [0., 0., 1., 1.],
                turn: 0,
                muted: false,
                audio_only: true,
                dialogue: false,
                envelope: Vec::new(),
            },
        )?;
        let unducked = p.clone();
        let mut history = History::new(&p);
        let pos = Position { lane: 1, frame: 10 };
        history
            .apply(&mut p, pos, Change::Duck { reduction_db: 10.0 })?
            .expect("expected ducking edit");
        assert!(p.tracks[1][0].is_ducked());
        assert!((p.tracks[1][0].envelope_at_frame(10) - 1.0).abs() < 1e-3);
        assert!((p.tracks[1][0].envelope_at_frame(105) - 1.0).abs() < 1e-3);
        let duck_mid = p.tracks[1][0].envelope_at_frame(50);
        assert!(
            (duck_mid - 0.3162).abs() < 0.01,
            "expected ~0.3162 gain during speech, got {duck_mid}"
        );

        // Undo and redo restore cleanly in a single step.
        assert_eq!(history.restore(&mut p, Direction::Undo), Some(pos));
        assert_eq!(p, unducked);
        assert_eq!(history.restore(&mut p, Direction::Redo), Some(pos));
        assert!(p.tracks[1][0].is_ducked());

        // Probe music-only attenuation directly through TimelineMix.
        let mut probe = p.clone();
        for c in &mut probe.tracks[0] {
            c.muted = true;
        }
        let mix = TimelineMix::open(&probe, EXPORT_RATE)?;
        let gap_start = rms_range(&mix, 0, 20, &probe);
        let gap_mid = rms_range(&mix, 98, 115, &probe);
        let ducked_rms = rms_range(&mix, 40, 68, &probe);
        let ratio = ducked_rms / gap_start;
        assert!(
            (ratio - 0.3162).abs() < 0.015,
            "expected ~0.3162 ratio, got {ratio} (ducked={ducked_rms}, gap={gap_start})"
        );
        assert!(
            (gap_mid / gap_start - 1.0).abs() < 0.015,
            "expected full recovery in silent gap, got mid={gap_mid} start={gap_start}"
        );

        // Save/reopen preserves envelope, renders poster, and exports WAV & MP4.
        let rvt = dir.path().join("ducked.rvt");
        p.save(&rvt, false)?;
        assert_eq!(Project::open(&rvt)?, p);

        let gpu = gpu::Gpu::new(&gpu::instance(), p.info(), None)?;
        let target = gpu.target_size([1000, 820]);
        let mut comp = Compositor::new(gpu);
        comp.prepare(&p, 50)?;
        poster(
            &comp,
            &target.create_view(&Default::default()),
            [1000, 820],
            &p,
            50,
        )?;
        let _ = comp.gpu.readback(&target)?;

        let wav_out = dir.path().join("ducked.wav");
        TimelineMix::open(&p, EXPORT_RATE)?.export(&wav_out)?;
        assert!(wav_out.is_file());

        let mp4_out = dir.path().join("ducked.mp4");
        mp4::export(&p, &mp4_out, |_| Ok(()))?;
        assert_eq!(Decoder::open(&mp4_out)?.info(), p.info());
        Ok(())
    }
}
