use crate::{
    controls::Controls,
    decode::{Decoder, Info},
    gpu::{self, Gpu},
};
use anyhow::{Context, Result, bail};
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

type Ready = Result<u32>;
struct App {
    path: PathBuf,
    events: EventLoopProxy<Ready>,
    player: Option<Player>,
    failure: Option<anyhow::Error>,
    smoke: bool,
}
struct Player {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    gpu: Gpu,
    controls: Controls,
    tx: mpsc::Sender<u32>,
    info: Info,
    playing: bool,
    due: Instant,
    frame: u32,
    turn: u32,
    busy: bool,
    pending: Option<u32>,
    mouse: [f64; 2],
    dragging: bool,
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
        let (tx, rx) = mpsc::channel();
        let path = path.to_owned();
        let upload = gpu.upload.clone();
        // At most one decode is in flight. The next target is coalesced in
        // the UI, so a slow keyframe seek cannot queue hundreds of stale jobs.
        std::thread::spawn(move || {
            let run = || -> Result<()> {
                let mut decoder = Decoder::open(&path)?;
                while let Ok(idx) = rx.recv() {
                    upload.write(&decoder.read(idx)?);
                    if events.send_event(Ok(idx)).is_err() {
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
            window,
            surface,
            config,
            gpu,
            controls,
            tx,
            info,
            playing: true,
            due: Instant::now(),
            frame: 0,
            turn: 0,
            busy: false,
            pending: None,
            mouse: [0.; 2],
            dragging: false,
            started: None,
            times: vec![],
            loaded: false,
        })
    }
    fn request(&mut self, index: u32) {
        let i = index.min(self.info.frames - 1);
        if self.busy {
            self.pending = Some(i);
            return;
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
    fn present(&mut self) -> Result<bool> {
        if self.busy || !self.loaded {
            return Ok(false);
        }
        let scale = self.window.scale_factor() as f32;
        let bar = (48. * scale) as u32;
        let (w, h) = (self.config.width, self.config.height);
        if h <= bar || w == 0 {
            return Ok(false);
        }
        let output = match self.surface.get_current_texture() {
            Ok(out) => out,
            Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                self.resize(w, h);
                return Ok(false);
            }
            Err(wgpu::SurfaceError::Timeout) => {
                self.window.request_redraw();
                return Ok(false);
            }
            Err(e) => bail!("Surface error: {e}"),
        };
        let view = output.texture.create_view(&Default::default());
        self.gpu.draw(&view, [w, h - bar], self.turn, false)?;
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
            ],
        );
        self.window.pre_present_notify();
        output.present();
        if !self.playing || self.frame.is_multiple_of(10) {
            let secs = (self.frame as f64 / self.info.fps()) as u32;
            self.window.set_title(&format!(
                "Rust Video Engine   ·   {:02}:{:02}   ·   #{}   ·   {}°",
                secs / 60,
                secs % 60,
                self.frame,
                self.turn * 90
            ));
        }
        Ok(true)
    }
    fn toggle(&mut self) {
        self.playing = !self.playing;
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
        self.request((pos * (self.info.frames - 1) as f64).round() as u32);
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
                        KeyCode::ArrowRight | KeyCode::ArrowLeft | KeyCode::Home | KeyCode::End => {
                            self.playing = false;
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
                    self.dragging = false;
                } else if self.mouse[1] < self.config.height as f64 / scale - 48.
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
    fn ready(&mut self, el: &ActiveEventLoop, frame: u32, smoke: bool) -> Result<()> {
        self.busy = false;
        if let Some(next) = self.pending.take()
            && next != frame
        {
            self.request(next);
            return Ok(());
        }
        let period = Duration::from_secs_f64(1. / self.info.fps());
        let now = Instant::now();
        if !self.loaded || now > self.due + period {
            self.due = now;
        }
        self.due += period;
        self.frame = frame;
        self.loaded = true;
        if self.frame == self.info.frames - 1 {
            self.playing = false;
        }
        if self.present()? && smoke {
            let start = *self.started.get_or_insert_with(Instant::now);
            self.times.push(start.elapsed().as_secs_f64());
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
                    self.request(1985);
                }
                152 => {
                    anyhow::ensure!(frame == 1985, "Smoke seek failed");
                    println!("seek to {frame} presented");
                    el.exit();
                }
                _ => {}
            }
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
                p.request(0);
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
            && let Err(e) = result.and_then(|i| p.ready(el, i, self.smoke))
        {
            self.failure = Some(e);
            el.exit();
        }
    }
    fn window_event(&mut self, el: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        if let Some(p) = self.player.as_mut()
            && let Err(e) = p.event(el, event)
        {
            self.failure = Some(e);
            el.exit();
        }
    }
    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        el.set_control_flow(ControlFlow::Wait);
        if let Some(p) = self.player.as_mut()
            && p.playing
            && !p.busy
        {
            if Instant::now() >= p.due {
                p.request(p.frame + 1);
            } else {
                el.set_control_flow(ControlFlow::WaitUntil(p.due));
            }
        }
    }
}
pub fn run(path: &Path, smoke: bool) -> Result<()> {
    let el = EventLoop::<Ready>::with_user_event().build()?;
    let mut app = App {
        path: path.to_owned(),
        player: None,
        events: el.create_proxy(),
        failure: None,
        smoke,
    };
    el.run_app(&mut app)?;
    if let Some(err) = app.failure {
        return Err(err);
    }
    if smoke && app.player.is_none_or(|p| p.times.len() != 152) {
        bail!("Incomplete window test");
    }
    Ok(())
}
