use crate::{
    controls::{self, Controls},
    decode::{Decoder, Info},
    gpu::{self, Gpu},
};
use anyhow::{Context, Result, bail};
use rust_video_engine::cache::{CachedDecoder, EDIT_DISK_BYTES, PROXY_BYTES, SOURCE_BYTES};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};
use winit::{
    application::ApplicationHandler,
    dpi::LogicalSize,
    event::{ElementState, MouseButton, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy},
    keyboard::{KeyCode, PhysicalKey},
    window::{Window, WindowId},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Request {
    index: u32,
    proxy: bool,
    edit: bool,
}
use rust_video_engine::audio::output::Output;
use rust_video_engine::surface::{NativeRenderer, PixelBuffer};
type Completed = (Request, Option<PixelBuffer>);
type Ready = Result<Completed>;

// A queued frame owns the upload slot until presented or superseded. Do
// not wait for its deadline after a pause or a new seek.
fn defer_playback(r: Request, current: u32, playing: bool, pending: bool) -> bool {
    playing && !pending && !r.edit && !r.proxy && current.checked_add(1) == Some(r.index)
}

// Recover small presentation stalls by submitting overdue frames in order.
// Bound the recovery interval so sustained overload cannot grow an A/V backlog.
pub(crate) fn next_picture(current: u32, seconds: f64, fps: f64) -> u32 {
    let next = current.saturating_add(1);
    let audio = seconds * fps;
    let lag = audio - f64::from(current);
    if lag >= 3. || lag / fps >= 0.1 {
        next.max(audio.floor() as u32)
    } else {
        next
    }
}

fn next_deadline(now: Instant, due: Instant, period: Duration, reset: bool) -> Instant {
    if reset || now.saturating_duration_since(due) >= period {
        now + period
    } else {
        due + period
    }
}
// Use the same monotonic clock for setup, first submission and the
// initial PCM playback estimate. Diagnostics print once after frame one.
struct Startup {
    launch: Instant,
    audio_setup: Duration,
    first: Option<Instant>,
}
impl Startup {
    fn record(&mut self, at: Instant, audio: &Output) -> bool {
        if self.first.is_none() {
            self.first = Some(at);
            return false;
        }
        let Some(origin) = audio.deadline(0) else {
            return false;
        };
        let ms = |d: Duration| d.as_secs_f64() * 1000.;
        eprintln!(
            "Startup audio_setup_ms={:.3} first_video_ms={:.3} first_audio_ms={:.3}",
            ms(self.audio_setup),
            ms(self.first.unwrap().duration_since(self.launch)),
            ms(origin.saturating_duration_since(self.launch))
        );
        true
    }
}

struct App {
    launch: Instant,
    path: PathBuf,
    bed: Option<PathBuf>,
    sync: bool,
    events: EventLoopProxy<Ready>,
    player: Option<Player>,
    failure: Option<anyhow::Error>,
    smoke: bool,
    trace: bool,
}
struct Player {
    startup: Option<Startup>,
    audio: Option<Output>,
    audio_started: Option<Instant>,
    sync: Option<SyncCheck>,
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    gpu: Gpu,
    controls: Controls,
    tx: mpsc::Sender<Request>,
    proxy_gpu: Option<Gpu>,
    native: Option<NativeRenderer>,
    showing_proxy: bool,
    info: Info,
    playing: bool,
    due: Instant,
    frame: u32,
    turn: u32,
    busy: bool,
    staged: Option<Completed>,
    trace: Option<Vec<[f64; 4]>>,
    sent_at: Instant,
    ready_at: Instant,
    prepare_early: bool,
    pending: Option<Request>,
    mouse: [f64; 2],
    dragging: bool,
    gain_drag: Option<bool>,
    started: Option<Instant>,
    times: Vec<f64>,
    loaded: bool,
}
impl Player {
    fn open(path: &Path, el: &ActiveEventLoop, events: EventLoopProxy<Ready>) -> Result<Self> {
        let info = Decoder::open(path)?.info();
        let window = Arc::new(
            el.create_window(
                Window::default_attributes()
                    .with_title("Rust Video Engine")
                    .with_inner_size(LogicalSize::new(452., 780.))
                    .with_min_inner_size(LogicalSize::new(320., 240.)),
            )?,
        );
        let ins = gpu::instance();
        let surface = ins.create_surface(window.clone())?;
        let gpu = Gpu::new(&ins, info, Some(&surface))?;
        let size = window.inner_size();
        let mut config = surface
            .get_default_config(&gpu.adapter, size.width, size.height)
            .context("Incompatible window")?;
        config.format = gpu.format;
        config.present_mode = wgpu::PresentMode::Fifo;
        surface.configure(&gpu.device, &config);
        let controls = Controls::new(&gpu.device, gpu.format);
        let proxy = rust_video_engine::proxy::probe(path, info).unwrap_or_else(|e| {
            eprintln!("Ignoring proxy: {e}");
            None
        });
        let direct = std::env::var("RVE_NATIVE").as_deref() == Ok("1");
        let native = direct.then(|| NativeRenderer::new(&gpu)).transpose()?;
        let proxy_gpu = proxy.as_ref().map(|(_, info)| gpu.for_input(*info));
        let proxy_upload = proxy_gpu.as_ref().map(|g| g.upload.clone());
        let (tx, rx) = mpsc::channel::<Request>();
        let path = path.to_owned();
        let upload = gpu.upload.clone();
        // At most one decode is in flight. The next target is coalesced in
        // the UI, so a slow keyframe seek cannot queue hundreds of stale jobs.
        std::thread::spawn(move || {
            let run = || -> Result<()> {
                let mut hardware = direct
                    .then(|| Decoder::open_with(&path, crate::decode::Backend::VideoToolbox))
                    .transpose()?;
                let mut decoder = if direct {
                    None
                } else {
                    let (source, prepared) = rust_video_engine::exact::open_source(&path)?;
                    let cache = CachedDecoder::new(source, SOURCE_BYTES);
                    let adaptive = !prepared
                        && crate::decode::Backend::from_env()? == crate::decode::Backend::Software
                        && std::env::var("RVE_ADAPTIVE").as_deref() != Ok("0");
                    Some(if adaptive {
                        cache.with_edit_cache(EDIT_DISK_BYTES)
                    } else {
                        cache
                    })
                };
                let mut preview = proxy
                    .and_then(|(p, _)| {
                        Decoder::open_with(&p, crate::decode::Backend::Software).ok()
                    })
                    .map(|d| CachedDecoder::new(d, PROXY_BYTES))
                    .zip(proxy_upload);
                let mut source_active = true;
                loop {
                    let mut request = if let Some(decoder) = decoder
                        .as_mut()
                        .filter(|d| source_active && d.has_prefetch())
                    {
                        match rx.recv_timeout(Duration::from_millis(3)) {
                            Ok(r) => r,
                            Err(mpsc::RecvTimeoutError::Disconnected) => break,
                            Err(mpsc::RecvTimeoutError::Timeout) => {
                                if let Err(e) = decoder.prefetch_one() {
                                    eprintln!("Prefetch stopped: {e}");
                                }
                                continue;
                            }
                        }
                    } else if let Ok(r) = rx.recv() {
                        r
                    } else {
                        break;
                    };
                    source_active = !request.proxy;
                    if request.proxy
                        && let Some((d, u)) = preview.as_mut()
                    {
                        match d.read(request.index) {
                            Ok(f) => {
                                u.write(&f);
                                if events.send_event(Ok((request, None))).is_err() {
                                    break;
                                }
                                continue;
                            }
                            Err(e) => {
                                eprintln!("Proxy disabled: {e}");
                                preview = None;
                            }
                        }
                    }
                    request.proxy = false;
                    let buffer = if let Some(hw) = hardware.as_mut() {
                        Some(hw.read_surface(request.index)?)
                    } else {
                        let reader = decoder.as_mut().context("No source decoder")?;
                        let frame = if request.edit {
                            reader.read_edit(request.index)?
                        } else {
                            reader.read(request.index)?
                        };
                        upload.write(&frame);
                        None
                    };
                    if events.send_event(Ok((request, buffer))).is_err() {
                        break;
                    }
                }
                Ok(())
            };
            if let Err(e) = run() {
                let _ = events.send_event(Err(e));
            }
        });
        Ok(Self {
            startup: None,
            audio: None,
            audio_started: None,
            sync: None,
            window,
            surface,
            config,
            gpu,
            controls,
            tx,
            proxy_gpu,
            native,
            showing_proxy: false,
            info,
            playing: true,
            due: Instant::now(),
            frame: 0,
            turn: 0,
            busy: false,
            staged: None,
            trace: None,
            sent_at: Instant::now(),
            ready_at: Instant::now(),
            prepare_early: std::env::var("RVE_EARLY_FRAME").as_deref() != Ok("0"),
            pending: None,
            mouse: [0.; 2],
            dragging: false,
            gain_drag: None,
            started: None,
            times: vec![],
            loaded: false,
        })
    }
    fn request(&mut self, index: u32) {
        let i = Request {
            index: index.min(self.info.frames - 1),
            proxy: self.dragging && self.proxy_gpu.is_some(),
            edit: !self.playing && !self.dragging,
        };
        if self.audio_started.is_none()
            && !i.proxy
            && let Some(a) = &self.audio
        {
            a.prepare(i.index);
        }
        if self.busy {
            self.pending = Some(i);
            return;
        }
        if self.trace.is_some() {
            self.sent_at = Instant::now();
        }
        self.busy = self.tx.send(i).is_ok();
    }
    fn resize(&mut self, w: u32, h: u32) {
        if w == 0 || h == 0 {
            return;
        }
        self.config.width = w;
        self.config.height = h;
        self.surface.configure(&self.gpu.device, &self.config);
        self.window.request_redraw();
    }
    fn present(&mut self) -> Result<Option<Instant>> {
        if self.busy || !self.loaded {
            return Ok(None);
        }
        let scale = self.window.scale_factor() as f32;
        let bar = (controls::HEIGHT * scale) as u32;
        let (w, h) = (self.config.width, self.config.height);
        if h <= bar || w == 0 {
            return Ok(None);
        }
        let output = match self.surface.get_current_texture() {
            Ok(out) => out,
            Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                self.resize(w, h);
                return Ok(None);
            }
            Err(wgpu::SurfaceError::Timeout) => {
                self.window.request_redraw();
                return Ok(None);
            }
            Err(e) => bail!("Surface error: {e}"),
        };
        let view = output.texture.create_view(&Default::default());
        let display = if self.showing_proxy {
            self.proxy_gpu.as_ref().context("No proxy renderer")?
        } else {
            &self.gpu
        };
        let video = if let Some(native) = self.native.as_ref().filter(|_| !self.showing_proxy) {
            native.draw(&view, [w, h - bar], self.turn)?;
            None
        } else {
            Some((display, self.turn))
        };
        let levels = self.audio.as_ref().map_or([0.; 4], |a| {
            [
                f32::from(a.volume) / 100.,
                f32::from(a.background) / 100.,
                a.muted as u8 as f32,
                if a.bed { 2. } else { 1. },
            ]
        });
        self.controls.draw(
            &self.gpu.device,
            &self.gpu.upload.queue,
            &view,
            [w, h],
            [
                w as f32 / scale,
                scale,
                self.frame as f32 / (self.info.frames - 1).max(1) as f32,
                self.playing as u8 as f32,
                levels[0],
                levels[1],
                levels[2],
                levels[3],
            ],
            video,
        );
        self.window.pre_present_notify();
        output.present();
        let submitted = Instant::now();
        if !self.playing || self.frame.is_multiple_of(10) {
            let secs = (self.frame as f64 / self.info.fps()) as u32;
            let sound = self.audio.as_ref().map_or_else(String::new, |a| {
                let mut text = format!(" · Audio {}%", a.volume);
                if a.bed {
                    text.push_str(&format!(" · Bed {}%", a.background));
                }
                if a.muted {
                    text.push_str(" · Muted");
                }
                text
            });
            self.window.set_title(&format!(
                "Rust Video Engine{}   ·   {:02}:{:02}   ·   #{}   ·   {}°{sound}",
                if self.showing_proxy { " · Proxy" } else { "" },
                secs / 60,
                secs % 60,
                self.frame,
                self.turn * 90
            ));
        }
        Ok(Some(submitted))
    }
    fn set_audio(&mut self, audio: Option<Output>) {
        if let Some(a) = &audio {
            self.controls.set_peaks(&self.gpu.upload.queue, &a.peaks);
        }
        self.audio = audio;
        self.gain_drag = None;
        self.audio_started = None;
    }
    fn replace_bed(&mut self, path: &Path, bed: Option<&Path>) {
        if self.playing {
            self.toggle();
        }
        match Output::open(path, bed, self.info, false) {
            Ok(mut next) => {
                if self.audio.as_ref().is_some_and(|a| a.muted)
                    && let Some(a) = &mut next
                {
                    a.mute();
                }
                self.set_audio(next);
                self.window.request_redraw();
            }
            Err(e) => {
                eprintln!("Cannot load background track: {e}");
                self.window.set_title("Cannot load background track");
            }
        }
    }
    fn pause_audio(&mut self) {
        if let Some(audio) = &self.audio {
            audio.pause();
        }
        self.audio_started = None;
    }
    fn toggle(&mut self) {
        self.playing = !self.playing;
        if !self.playing {
            self.pause_audio();
        } else if !self.busy
            && self.loaded
            && !self.showing_proxy
            && self.frame + 1 < self.info.frames
            && let Some(a) = &self.audio
        {
            a.play(self.frame);
            self.audio_started = Some(Instant::now());
        }
        // A prepared upload may already have replaced the displayed pixels.
        // Restore the visible position when pausing during that upload.
        if !self.playing && self.busy {
            self.request(self.frame);
        }
        if self.playing && self.frame + 1 >= self.info.frames {
            self.request(0);
        }
        self.due = Instant::now() + Duration::from_secs_f64(1. / self.info.fps());
        self.window.request_redraw();
    }
    fn scrub(&mut self) {
        let width = self.config.width as f64 / self.window.scale_factor();
        let pos = ((self.mouse[0] - 52.) / (width - 104.).max(1.)).clamp(0., 1.);
        self.playing = false;
        self.pause_audio();
        self.request((pos * (self.info.frames - 1) as f64).round() as u32);
    }
    fn drag_gain(&mut self, bed: bool) {
        if let Some(a) = &mut self.audio {
            let width = self.config.width as f64 / self.window.scale_factor();
            let target = controls::slider(width, self.mouse[0], a.bed, bed);
            let current = if bed { a.background } else { a.volume };
            a.adjust(bed, target as i8 - current as i8);
            self.window.request_redraw();
        }
    }
    fn rotate(&mut self) {
        self.turn = (self.turn + 1) % 4;
        self.window.request_redraw();
    }
    fn event(&mut self, el: &ActiveEventLoop, event: WindowEvent) -> Result<()> {
        match event {
            WindowEvent::CloseRequested => el.exit(),
            WindowEvent::Resized(size) => self.resize(size.width, size.height),
            WindowEvent::RedrawRequested => {
                self.present()?;
            }
            WindowEvent::KeyboardInput { event, .. } if event.state.is_pressed() => {
                if let PhysicalKey::Code(code) = event.physical_key {
                    match code {
                        KeyCode::Escape => el.exit(),
                        KeyCode::Space if !event.repeat => self.toggle(),
                        KeyCode::KeyR if !event.repeat => self.rotate(),
                        KeyCode::KeyM
                        | KeyCode::ArrowUp
                        | KeyCode::ArrowDown
                        | KeyCode::BracketLeft
                        | KeyCode::BracketRight => {
                            if let Some(a) = &mut self.audio {
                                match code {
                                    KeyCode::KeyM if !event.repeat => a.mute(),
                                    KeyCode::ArrowUp => a.adjust(false, 5),
                                    KeyCode::ArrowDown => a.adjust(false, -5),
                                    KeyCode::BracketLeft if a.bed => a.adjust(true, -5),
                                    KeyCode::BracketRight if a.bed => a.adjust(true, 5),
                                    _ => {}
                                }
                                self.window.request_redraw();
                            }
                        }
                        KeyCode::ArrowRight | KeyCode::ArrowLeft | KeyCode::Home | KeyCode::End => {
                            self.playing = false;
                            self.pause_audio();
                            let index = match code {
                                KeyCode::ArrowRight => self.frame + 1,
                                KeyCode::ArrowLeft => self.frame.saturating_sub(1),
                                KeyCode::Home => 0,
                                _ => self.info.frames - 1,
                            };
                            self.request(index);
                        }
                        _ => {}
                    }
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                let p = position.to_logical::<f64>(self.window.scale_factor());
                self.mouse = [p.x, p.y];
                if let Some(bed) = self.gain_drag {
                    self.drag_gain(bed);
                }
                if self.dragging {
                    self.scrub();
                }
            }
            WindowEvent::MouseInput {
                button: MouseButton::Left,
                state,
                ..
            } => {
                let scale = self.window.scale_factor();
                if state == ElementState::Released {
                    self.gain_drag = None;
                    if self.dragging {
                        self.dragging = false;
                        self.scrub();
                    }
                } else if self.mouse[1] >= self.config.height as f64 / scale - 32. {
                    if let Some(a) = &mut self.audio {
                        if self.mouse[0] < 44. {
                            a.mute();
                            self.window.request_redraw();
                        } else {
                            let bed =
                                a.bed && self.mouse[0] >= self.config.width as f64 / scale / 2.;
                            self.gain_drag = Some(bed);
                            self.drag_gain(bed);
                        }
                    }
                } else if self.mouse[1]
                    < self.config.height as f64 / scale - f64::from(controls::HEIGHT)
                    || self.mouse[0] < 44.
                {
                    self.toggle();
                } else if self.mouse[0] > self.config.width as f64 / scale - 44. {
                    self.rotate();
                } else {
                    self.dragging = true;
                    self.scrub();
                }
            }
            _ => {}
        }
        Ok(())
    }
    fn ready(
        &mut self,
        el: &ActiveEventLoop,
        (request, buffer): (Request, Option<PixelBuffer>),
        smoke: bool,
    ) -> Result<()> {
        if self.prepare_early
            && self.loaded
            && defer_playback(request, self.frame, self.playing, self.pending.is_some())
            && Instant::now() < self.due
        {
            self.staged = Some((request, buffer));
            return Ok(());
        }
        self.busy = false;
        let frame = request.index;
        let pending = self.pending.take().filter(|next| *next != request);
        // While dragging, present completed proxy frames even if a newer
        // pointer position arrived. Never show a stale source on release.
        if let Some(next) = pending
            && !(self.dragging && request.proxy)
        {
            self.request(next.index);
            return Ok(());
        }
        if let Some(buffer) = buffer {
            self.native
                .as_mut()
                .context("No native renderer")?
                .bind(buffer)?;
        }
        self.showing_proxy = request.proxy;
        let period = Duration::from_secs_f64(1. / self.info.fps());
        let now = Instant::now();
        let deadline = self.due;
        self.due = next_deadline(
            now,
            self.due,
            period,
            !self.loaded
                || request.edit
                || request.proxy
                || (self.audio.is_some() && self.audio_started.is_none()),
        );
        self.frame = frame;
        self.loaded = true;
        if self.frame == self.info.frames - 1 {
            self.playing = false;
        }
        let submitted = self.present()?;
        let shown = submitted.is_some();
        if shown
            && self.playing
            && !self.showing_proxy
            && !self.dragging
            && self.audio_started.is_none()
            && let Some(a) = &self.audio
        {
            a.play(frame);
            self.audio_started = Some(Instant::now());
        }
        if let (Some(at), Some(start), Some(a)) =
            (submitted, self.startup.as_mut(), self.audio.as_ref())
            && start.record(at, a)
        {
            self.startup = None;
        }
        if let (Some(at), Some(sync)) = (submitted, self.sync.as_mut()) {
            let result = sync.record(
                at,
                self.audio.as_ref().context("Missing audio")?,
                self.info,
                frame,
            )?;
            match result {
                Advance::Seek(idx) => {
                    self.pause_audio();
                    self.request(idx);
                }
                Advance::Done => {
                    self.playing = false;
                    self.pause_audio();
                    el.exit();
                }
                Advance::Continue => {}
            }
            return Ok(());
        }
        if shown && smoke {
            let start = *self.started.get_or_insert_with(Instant::now);
            self.times.push(start.elapsed().as_secs_f64());
            if let Some(trace) = self.trace.as_mut() {
                let n = self.times.len() - 1;
                anyhow::ensure!(
                    frame as usize == n,
                    "Expected consecutive presentation {n}, got {frame}"
                );
                if n > 0 {
                    trace.push([
                        (self.times[n] - self.times[n - 1]) * 1000.,
                        self.ready_at.duration_since(self.sent_at).as_secs_f64() * 1000.,
                        now.saturating_duration_since(deadline).as_secs_f64() * 1000.,
                        now.elapsed().as_secs_f64() * 1000.,
                    ]);
                }
                if n == 900 {
                    println!("frame,gap_ms,request_to_ready_ms,late_start_ms,present_ms");
                    for (i, [gap, ready, late, submit]) in trace.iter().enumerate() {
                        println!("{},{gap:.6},{ready:.6},{late:.6},{submit:.6}", i + 1);
                    }
                    el.exit();
                } else if n == 60 || n == 120 {
                    self.rotate();
                }
                return Ok(());
            }
            match self.times.len() {
                60 => self.rotate(),
                120 => self.rotate(),
                151 => {
                    let elapsed = self.times[150] - self.times[0];
                    let mut gaps: Vec<_> = self
                        .times
                        .windows(2)
                        .map(|t| 1000. * (t[1] - t[0]))
                        .collect();
                    gaps.sort_by(f64::total_cmp);
                    println!(
                        "present calls=151 elapsed={elapsed:.4}s fps={:.3} gaps_p95={:.3}ms gaps_max={:.3}ms gaps_over_50ms={}",
                        150. / elapsed,
                        gaps[142],
                        gaps[149],
                        gaps.iter().filter(|&&g| g > 50.).count()
                    );
                    self.playing = false;
                    self.pause_audio();
                    self.dragging = self.proxy_gpu.is_some();
                    self.request(1985);
                }
                152 => {
                    anyhow::ensure!(frame == 1985.min(self.info.frames - 1), "Smoke seek failed");
                    if self.dragging {
                        anyhow::ensure!(self.showing_proxy, "Expected proxy");
                        println!("proxy {frame} presented");
                        self.dragging = false;
                        self.request(frame);
                        return Ok(());
                    }
                    println!("seek to {frame} presented");
                    el.exit();
                }
                153 => {
                    anyhow::ensure!(
                        !self.showing_proxy && frame == 1985.min(self.info.frames - 1),
                        "Expected exact source"
                    );
                    println!("source {frame} restored");
                    el.exit();
                }
                _ => {}
            }
        }
        if let Some(next) = pending {
            self.request(next.index);
        }
        Ok(())
    }
}
impl ApplicationHandler<Ready> for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.player.is_some() {
            return;
        }
        match Player::open(&self.path, el, self.events.clone()) {
            Ok(mut p) => {
                if self.trace {
                    p.trace = Some(Vec::with_capacity(900));
                }
                // Let the video worker prepare frame zero while Core Audio opens.
                p.request(0);
                if !self.trace && (self.sync || std::env::var("RVE_AUDIO").as_deref() != Ok("0")) {
                    let loading = Instant::now();
                    match Output::open(
                        &self.path,
                        self.bed.as_deref(),
                        p.info,
                        self.smoke || self.sync,
                    ) {
                        Ok(audio) => {
                            p.set_audio(audio);
                            if self.smoke || self.sync {
                                p.startup = Some(Startup {
                                    launch: self.launch,
                                    audio_setup: loading.elapsed(),
                                    first: None,
                                });
                            }
                        }
                        Err(e) if self.bed.is_none() && !self.sync => {
                            eprintln!("Audio disabled: {e}")
                        }
                        Err(e) => {
                            self.failure = Some(e);
                            el.exit();
                            return;
                        }
                    }
                }
                if self.sync {
                    if p.audio.is_none() || p.info.frames < 3200 {
                        self.failure = Some(anyhow::anyhow!(
                            "Sync test requires reference video and audio output"
                        ));
                        el.exit();
                        return;
                    }
                    p.sync = Some(SyncCheck::new());
                }
                self.player = Some(p);
            }
            Err(e) => {
                self.failure = Some(e);
                el.exit();
            }
        }
    }
    fn user_event(&mut self, el: &ActiveEventLoop, result: Ready) {
        if let Some(p) = self.player.as_mut()
            && let Err(e) = result.and_then(|i| {
                if self.trace {
                    p.ready_at = Instant::now();
                }
                // Refresh the deadline from the device's last buffer boundary. Do
                // this only once per completion so a staged frame cannot chase jitter.
                if p.playing
                    && p.audio_started.is_some()
                    && !i.0.edit
                    && !i.0.proxy
                    && let Some(due) = p.audio.as_ref().and_then(|a| a.deadline(i.0.index))
                {
                    p.due = due;
                }
                p.ready(el, i, self.smoke)
            })
        {
            self.failure = Some(e);
            el.exit();
        }
    }
    fn window_event(&mut self, el: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        if !self.smoke
            && !self.sync
            && !self.trace
            && std::env::var("RVE_AUDIO").as_deref() != Ok("0")
            && let Some(p) = self.player.as_mut()
        {
            match &event {
                WindowEvent::DroppedFile(bed) => {
                    p.replace_bed(&self.path, Some(bed));
                    return;
                }
                WindowEvent::KeyboardInput { event, .. }
                    if event.physical_key == PhysicalKey::Code(KeyCode::Backspace)
                        && event.state.is_pressed()
                        && !event.repeat
                        && p.audio.as_ref().is_some_and(|a| a.bed) =>
                {
                    p.replace_bed(&self.path, None);
                    return;
                }
                _ => {}
            }
        }
        if let Some(p) = self.player.as_mut()
            && let Err(e) = p.event(el, event)
        {
            self.failure = Some(e);
            el.exit();
        }
    }
    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        el.set_control_flow(ControlFlow::Wait);
        let Some(p) = self.player.as_mut() else {
            return;
        };
        if let Some(a) = &mut p.audio {
            if a.update_peaks() {
                p.controls.set_peaks(&p.gpu.upload.queue, &a.peaks);
                p.window.request_redraw();
            } else if a.analyzing() && !p.playing {
                el.set_control_flow(ControlFlow::WaitUntil(
                    Instant::now() + Duration::from_millis(50),
                ));
            }
        }
        if let Some(frame) = p.staged.take() {
            if p.playing && p.pending.is_none() && Instant::now() < p.due {
                p.staged = Some(frame);
                el.set_control_flow(ControlFlow::WaitUntil(p.due));
                return;
            }
            if let Err(e) = p.ready(el, frame, self.smoke) {
                self.failure = Some(e);
                el.exit();
                return;
            }
        }
        if p.playing && !p.busy {
            // A seek invalidates the old clock. Wait for the callback to
            // acknowledge this position before scheduling the second frame.
            // Keep the event loop responsive and bound the wait on device loss.
            if let (Some(start), Some(a)) = (p.audio_started, &p.audio)
                && a.deadline(p.frame).is_none()
                && !a.failed()
                && (a.waiting() || start.elapsed() < Duration::from_millis(250))
            {
                el.set_control_flow(ControlFlow::WaitUntil(
                    Instant::now() + Duration::from_millis(1),
                ));
                return;
            }
            if p.prepare_early || Instant::now() >= p.due {
                let mut next = p.frame + 1;
                // After a stall, avoid presenting a burst of obsolete frames.
                if p.audio_started.is_some()
                    && let Some((pos, _)) =
                        p.audio.as_ref().and_then(|a| a.position(Instant::now()))
                {
                    next = next_picture(p.frame, pos, p.info.fps());
                }
                p.request(next);
            } else {
                el.set_control_flow(ControlFlow::WaitUntil(p.due));
            }
        }
    }
}
pub fn run(path: &Path, smoke: bool) -> Result<()> {
    launch(path, None, smoke, false, false)
}

pub fn pace(path: &Path) -> Result<()> {
    anyhow::ensure!(
        Decoder::open(path)?.info().frames >= 901,
        "Need at least 901 frames"
    );
    launch(path, None, true, true, false)
}

pub fn with_bed(path: &Path, bed: &Path) -> Result<()> {
    launch(path, Some(bed), false, false, false)
}
pub fn avsync(path: &Path, bed: Option<&Path>) -> Result<()> {
    launch(path, bed, false, false, true)
}
fn launch(path: &Path, bed: Option<&Path>, smoke: bool, trace: bool, sync: bool) -> Result<()> {
    let launch = Instant::now();
    let el = EventLoop::<Ready>::with_user_event().build()?;
    let mut app = App {
        launch,
        path: path.to_owned(),
        bed: bed.map(Path::to_path_buf),
        sync,
        player: None,
        events: el.create_proxy(),
        failure: None,
        smoke,
        trace,
    };
    el.run_app(&mut app)?;
    if let Some(err) = app.failure {
        return Err(err);
    }
    if (sync || smoke)
        && let Some(a) = app.player.as_ref().and_then(|p| p.audio.as_ref())
    {
        let (waits, underruns) = a.stalls();
        eprintln!("Audio initial_wait_buffers={waits} underrun_buffers={underruns}");
        anyhow::ensure!(!a.failed(), "Audio output failed");
    }
    if sync
        && !app
            .player
            .as_ref()
            .and_then(|p| p.sync.as_ref())
            .is_some_and(|s| s.done)
    {
        bail!("Incomplete sync trace");
    }
    if smoke
        && app.player.is_none_or(|p| {
            p.times.len()
                != if trace {
                    901
                } else {
                    152 + usize::from(p.proxy_gpu.is_some())
                }
        })
    {
        bail!("Incomplete window test");
    }
    Ok(())
}

const STARTS: [u32; 4] = [0, 1985, 41, 3000];

enum Advance {
    Continue,
    Seek(u32),
    Done,
}
struct SyncCheck {
    segment: usize,
    count: u32,
    previous: u32,
    start: Instant,
    requested: Instant,
    done: bool,
    rows: Vec<String>,
}
impl SyncCheck {
    fn new() -> Self {
        Self {
            segment: 0,
            count: 0,
            previous: 0,
            start: Instant::now(),
            requested: Instant::now(),
            done: false,
            rows: Vec::with_capacity(360),
        }
    }
    fn record(&mut self, now: Instant, a: &Output, info: Info, frame: u32) -> Result<Advance> {
        anyhow::ensure!(frame + 1 < info.frames, "End of video during sync trace");
        anyhow::ensure!(!a.failed(), "Output stream failed");
        let first = STARTS[self.segment];
        if self.count == 0 {
            anyhow::ensure!(frame == first, "Wrong first frame");
            self.start = now;
        } else {
            anyhow::ensure!(frame > self.previous, "Frame order changed");
            let (pos, delay) = a.position(now).context("No live audio clock")?;
            let drift = (pos - f64::from(frame) / info.fps()) * 1000.;
            let gap = frame - self.previous - 1;
            let startup = a
                .deadline(first)
                .context("Missing audio origin")?
                .saturating_duration_since(self.start)
                .as_secs_f64()
                * 1000.;
            let seek = self.start.duration_since(self.requested).as_secs_f64() * 1000.;
            self.rows.push(format!(
                "{},{},{},{},{:.6},{:.6},{gap},{startup:.6},{seek:.6}",
                self.segment,
                self.count,
                frame,
                a.rate(),
                drift,
                delay * 1000.
            ));
        }
        self.previous = frame;
        self.count += 1;
        if self.count <= 90 {
            return Ok(Advance::Continue);
        }
        self.segment += 1;
        self.count = 0;
        if self.segment == STARTS.len() {
            println!("segment,step,frame,rate,drift_ms,buffer_ms,skipped,origin_ms,seek_ms");
            for line in &self.rows {
                println!("{line}");
            }
            self.done = true;
            return Ok(Advance::Done);
        }
        self.requested = Instant::now();
        Ok(Advance::Seek(STARTS[self.segment]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_stalls_preserve_order_but_sustained_lag_resyncs() {
        // The original trace skipped frames 115 and 123 at these offsets.
        for (frame, ms) in [(114, 68.980208), (122, 70.285584)] {
            let audio = f64::from(frame) / 30. + ms / 1000.;
            assert_eq!(next_picture(frame, audio, 30.), frame + 1);
        }
        assert_eq!(next_picture(30, 1.25, 30.), 37);
        assert_eq!(next_picture(30, 0.95, 30.), 31);
        assert_eq!(next_picture(60, 1.06, 60.), 63);
    }

    #[test]
    fn input_supersedes_a_prepared_frame() {
        let r = Request {
            index: 42,
            edit: false,
            proxy: false,
        };
        assert!(defer_playback(r, 41, true, false));
        assert!(!defer_playback(r, 41, true, true));
        assert!(!defer_playback(r, 41, false, false));
        assert!(!defer_playback(r, 40, true, false));
        assert!(!defer_playback(
            Request { edit: true, ..r },
            41,
            true,
            false
        ));
        assert!(!defer_playback(
            Request { proxy: true, ..r },
            41,
            true,
            false
        ));
    }

    #[test]
    fn minor_jitter_keeps_phase_and_long_stalls_reset_it() {
        let t = Instant::now();
        let d = Duration::from_millis;
        assert_eq!(next_deadline(t + d(3), t, d(33), false), t + d(33));
        assert_eq!(next_deadline(t + d(90), t, d(33), false), t + d(123));
        assert_eq!(next_deadline(t + d(7), t, d(33), true), t + d(40));
    }
}
