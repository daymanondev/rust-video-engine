mod diagnostics;
mod export;
mod history;
pub use diagnostics::stages;
use history::{Change, Direction, History, Position};
mod panel;
mod replay;
use diagnostics::{Mode, Trace};
pub(crate) mod scrub;
mod trim;
mod typeface;
use crate::gpu::{self, Gpu};
use anyhow::{Context, Result, bail, ensure};
use rust_video_engine::{
    audio::output::TimelineOutput,
    timeline::{Clip, Edit, Project, video::Compositor},
};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use winit::{
    application::ApplicationHandler,
    dpi::LogicalSize,
    event::{ElementState, MouseButton, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    keyboard::{KeyCode, ModifiersState, PhysicalKey},
    window::{CursorIcon, Window, WindowId},
};

const HELP: &str = "Drag edges to trim    |    Drag center to move    |    Shift+Delete  Ripple delete    |    Space  Play";
struct Editor {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    video: Compositor,
    panel: panel::Panel,
    project: Project,
    path: PathBuf,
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
    drag: Option<(usize, u32, u32)>,
    trim: Option<trim::Trim>,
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

impl Editor {
    fn open(el: &ActiveEventLoop, path: &Path, mode: Mode) -> Result<Self> {
        let smoke = mode != Mode::Preview;
        let project = Project::open(path)?;
        mode.validate(&project)?;
        let window = Arc::new(
            el.create_window(
                Window::default_attributes()
                    .with_title("Rust Video Engine | Timeline")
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
        let mut video = timeline_video(gpu)?;
        video.measure = matches!(mode, Mode::Trace { .. });
        Ok(Self {
            mode,
            trace: Trace::default(),
            window,
            surface,
            config,
            video,
            panel,
            history: History::new(&project),
            project,
            path: path.to_owned(),
            audio: None,
            start: None,
            prepared: None,
            paused_cost: Duration::ZERO,
            replay: None,
            replaying: false,
            restored: 0,
            frame: 0,
            lane: 0,
            note: HELP.into(),
            mouse: [0.; 2],
            scrub: None,
            sample_after: Instant::now(),
            drag: None,
            trim: None,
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
    fn viewport(&self) -> [u32; 2] {
        let bar =
            (panel::height(self.project.tracks.len()) * self.window.scale_factor() as f32) as u32;
        [
            self.config.width,
            self.config.height.saturating_sub(bar).max(1),
        ]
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
            let count = if self.start.is_some() {
                self.video.prepare_playback(&self.project, frame)?
            } else {
                let project = self.trim.as_ref().map_or(&self.project, |t| &t.preview);
                self.video.prepare(project, frame)?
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
        let pos = self.trim.as_ref().map_or(
            Position {
                lane: self.lane,
                frame: self.frame,
            },
            trim::Trim::position,
        );
        if self.scrub.is_none() {
            self.prepare(pos.frame)?;
        }
        let trim_note = self.trim.as_ref().map(trim::Trim::note);
        let preview = self.scrub.as_ref().and_then(scrub::Scrub::image);
        let (video, shown, note) = match preview {
            Some((v, frame, true)) => (v, frame, "Proxy preview     |     Release for original"),
            Some((v, frame, false)) => {
                (v, frame, "Source preview     |     Release to set playhead")
            }
            None => (
                &self.video,
                pos.frame,
                trim_note.as_deref().unwrap_or(&self.note),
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
            video.draw(&view, size, false)?;
            if let Some(cache) = replay {
                cache.record(&video.gpu, &output.texture, shown);
            }
        }
        let panel = self.video.measure.then(Instant::now);
        if self.mode.panel() {
            self.panel.draw(
                &self.video.gpu,
                &view,
                self.size(),
                self.trim.as_ref().map_or(&self.project, |t| &t.preview),
                panel::Status {
                    timeline_frames: self.trim.as_ref().map(|t| t.timeline_frames),
                    lane: pos.lane,
                    frame: shown,
                    playing: self.start.is_some(),
                    history: Some(&self.history),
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
        if self.frame + 1 >= self.project.info().frames {
            self.frame = 0;
        }
        if self.audio.is_none() && (self.smoke || std::env::var("RVE_AUDIO").as_deref() != Ok("0"))
        {
            let project = self.project.clone();
            self.audio =
                TimelineOutput::with_video(&project, self.smoke, || self.prepare(self.frame))?;
        }
        ensure!(!self.smoke || self.audio.is_some(), "Smoke needs audio");
        self.prepare(self.frame)?;
        self.video.prime_start(&self.project, self.frame);
        self.start = Some((self.frame, Instant::now()));
        let t = self.present()?;
        self.start = Some((self.frame, t));
        if let Some(a) = &self.audio {
            a.play(self.frame);
        }
        let viewport = self.viewport();
        if let Some(saved) = &self.replay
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
    fn tick(&mut self, el: &ActiveEventLoop) -> Result<()> {
        el.set_control_flow(ControlFlow::Wait);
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
        let info = self.project.info();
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
        self.drag = None;
        self.lane = position.lane;
        self.frame = position.frame;
        let state = if self.history.dirty(&self.project) {
            self.window
                .set_title("Rust Video Engine | Timeline | Unsaved");
            "Unsaved changes     |     S  Save"
        } else {
            self.window.set_title("Rust Video Engine | Timeline");
            "Matches saved project"
        };
        self.note =
            format!("{action}     |     {state}     |     Cmd+Z  Undo     |     Cmd+Shift+Z  Redo");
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
    fn ripple_delete(&mut self) -> Result<()> {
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
        self.pause();
        if key == KeyE {
            self.drag = None;
            self.scrub = None;
            let job = export::Job::start(self.project.clone(), &self.path)?;
            self.note = job.status();
            self.export = Some(job);
            return Ok(());
        }
        if key == KeyS {
            self.project.save(&self.path, true)?;
            self.history.mark_saved(&self.project);
            self.window.set_title("Rust Video Engine | Timeline");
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
            Delete | Backspace => Edit::Remove,
            _ => bail!("Unsupported edit"),
        };
        self.edit(edit)
    }
    fn cursor_frame(&self) -> u32 {
        let range = (self.size()[0] - panel::LEFT - panel::RIGHT).max(1.);
        let frames = self.project.info().frames;
        ((((self.mouse[0] - panel::LEFT) / range).clamp(0., 1.) * frames as f32) as u32)
            .min(frames - 1)
    }
    fn trim_handle(&self) -> Option<(usize, usize, trim::Edge)> {
        let [w, h] = self.size();
        let [x, y] = self.mouse;
        let row = y - (h - panel::height(self.project.tracks.len()) + panel::TOOLS);
        if row < 0. || row % panel::ROW >= panel::ROW - 3. {
            return None;
        }
        let lane = (row / panel::ROW) as usize;
        trim::hit(&self.project, lane, x, w).map(|(index, edge)| (lane, index, edge))
    }

    fn take_trim(&mut self) -> Option<trim::Trim> {
        let trim = self.trim.take()?;
        self.prepared = None;
        self.window.set_cursor(CursorIcon::Default);
        self.window.request_redraw();
        Some(trim)
    }

    fn pointer(&mut self, pressed: bool) -> Result<()> {
        let [w, h] = self.size();
        let top = h - panel::height(self.project.tracks.len());
        let [x, y] = self.mouse;
        let frame = self.cursor_frame();
        if !pressed && let Some(mut trim) = self.take_trim() {
            trim.update(x);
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
            }
            return Ok(());
        }
        if pressed && let Some((lane, index, edge)) = self.trim_handle() {
            self.pause();
            self.drag = None;
            self.scrub = None;
            self.trim = Some(trim::Trim::start(&self.project, lane, index, edge, x, w)?);
            self.prepared = None;
            self.window.set_cursor(CursorIcon::EwResize);
            return Ok(());
        }
        if !pressed && self.scrub.take().is_some() {
            self.frame = frame;
            return Ok(());
        }
        if pressed
            && (top + panel::RULER..top + panel::TOOLS).contains(&y)
            && x >= panel::LEFT
            && x <= w - panel::RIGHT
        {
            self.pause();
            self.drag = None;
            self.sample_after = Instant::now() + Duration::from_millis(66);
            self.scrub = Some(scrub::Scrub::start(&self.video.gpu, &self.project, frame)?);
            return Ok(());
        }
        let lane = ((y - top - panel::TOOLS) / panel::ROW) as usize;
        if pressed {
            self.drag = None;
        }
        if !pressed {
            if y < top + panel::TOOLS
                || lane >= self.project.tracks.len()
                || x < panel::LEFT
                || x > w - panel::RIGHT
            {
                self.drag = None;
                return Ok(());
            }
            if let Some((from, at, grab)) = self.drag.take()
                && (frame != grab || lane != from)
            {
                let pos = frame.saturating_sub(grab - at);
                let dest = lane.min(self.project.tracks.len() - 1);
                self.lane = from;
                self.frame = grab;
                self.edit(Edit::Move {
                    lane: dest,
                    at: pos,
                })?;
            }
        } else if y < top {
            return self.toggle();
        } else if y < top + panel::TOOLS {
            match panel::tool_at(x, y - top, w, &self.history) {
                Some(panel::Tool::Key(key)) => self.action(key)?,
                Some(panel::Tool::RippleDelete) => self.ripple_delete()?,
                Some(panel::Tool::History(direction)) => self.restore(direction),
                None => {}
            }
        } else if lane < self.project.tracks.len() {
            self.pause();
            self.lane = lane;
            if x >= panel::LEFT {
                self.frame = frame;
                self.drag = self
                    .project
                    .active(lane, frame)
                    .map(|c| (lane, c.at, frame));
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
            Space | KeyX | KeyJ | KeyI | KeyO | KeyM | Delete | Backspace | KeyS | KeyE
        ) {
            return self.action(key);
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
        match key {
            ArrowLeft => self.frame = self.frame.saturating_sub(1),
            ArrowRight => self.frame = (self.frame + 1).min(self.project.info().frames - 1),
            Home => self.frame = 0,
            End => self.frame = self.project.info().frames - 1,
            ArrowUp => self.lane = self.lane.saturating_sub(1),
            ArrowDown => self.lane = (self.lane + 1).min(self.project.tracks.len() - 1),
            KeyG => self.change(Change::Grid)?,
            Minus | Equal | BracketLeft | BracketRight => {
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
        self.pause();
        if path.extension().is_some_and(|e| e == "rvt") {
            ensure!(
                !self.history.dirty(&self.project),
                "Save current project before switching"
            );
            let project = Project::open(path)?;
            self.replay = None;
            self.video = timeline_video(self.video.gpu.for_input(project.info()))?;
            self.history = History::new(&project);
            self.drag = None;
            self.project = project;
            self.path = path.to_owned();
            self.frame = 0;
            self.lane = 0;
            self.prepared = None;
            self.audio = None;
            self.note = HELP.into();
            return Ok(());
        }
        let clip = match Project::from_video(path) {
            Ok(mut p) => p.tracks[0].remove(0),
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
                    muted: false,
                    audio_only: true,
                }
            }
            Err(e) => return Err(e),
        };
        self.change(Change::Add(clip))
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
                if e.take_trim().is_some() {
                    return;
                }
                if let Some(job) = &e.export {
                    job.cancel();
                    e.note = job.status();
                    e.window.request_redraw();
                    return;
                }
                if e.history.dirty(&e.project) && !self.confirming {
                    e.pause();
                    e.note = "Unsaved changes     |     Press S to save or close again to discard"
                        .into();
                    self.confirming = true;
                    e.window.request_redraw();
                } else {
                    el.exit();
                }
                return;
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                e.take_trim();
                e.replaying = false;
                e.replay = None;
                e.panel.rescale(&e.video.gpu, scale_factor);
                e.window.request_redraw();
                return;
            }
            WindowEvent::Resized(size) if size.width > 0 && size.height > 0 => {
                e.take_trim();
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
                return;
            }
            WindowEvent::Focused(false) => {
                e.take_trim();
                e.modifiers = ModifiersState::empty();
                e.drag = None;
                if e.scrub.take().is_none() {
                    return;
                }
                Ok(())
            }
            _ if e.smoke || e.export.is_some() => return,
            WindowEvent::CursorMoved { position, .. } => {
                e.mouse = position.to_logical::<f32>(e.window.scale_factor()).into();
                if let Some(trim) = &mut e.trim {
                    if trim.update(e.mouse[0]) {
                        e.window.request_redraw();
                    }
                } else {
                    let over_edge =
                        e.drag.is_none() && e.scrub.is_none() && e.trim_handle().is_some();
                    e.window.set_cursor(if over_edge {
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
            WindowEvent::KeyboardInput { .. } if e.trim.is_some() => return,
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                let PhysicalKey::Code(key) = event.physical_key else {
                    return;
                };
                if event.repeat
                    && !matches!(
                        key,
                        KeyCode::ArrowLeft
                            | KeyCode::ArrowRight
                            | KeyCode::ArrowDown
                            | KeyCode::ArrowUp
                    )
                {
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
                e.take_trim();
                e.scrub = None;
                e.drop_media(&path)
            }
            _ => return,
        };
        self.confirming = false;
        if let Err(err) = result {
            e.pause();
            e.note = format!("{err}");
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
    let image_height = height - panel::height(project.tracks.len()) as u32;
    video.draw(view, [width, image_height], false)?;
    panel.draw(
        &video.gpu,
        view,
        [width as f32, height as f32],
        project,
        panel::Status {
            timeline_frames: None,
            frame,
            lane: 0,
            playing: false,
            history: None,
            note: HELP,
        },
    );
    Ok(())
}
