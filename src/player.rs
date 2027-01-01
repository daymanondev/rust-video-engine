use crate::{
    controls::Controls,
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
use rust_video_engine::surface::{NativeRenderer, PixelBuffer};
type Completed = (Request, Option<PixelBuffer>);
type Ready = Result<Completed>;

// A queued frame owns the upload slot until presented or superseded. Do
// not wait for its deadline after a pause or a new seek.
fn defer_playback(r: Request, current: u32, playing: bool, pending: bool) -> bool {
    playing && !pending && !r.edit && !r.proxy && current.checked_add(1) == Some(r.index)
}

fn next_deadline(now: Instant, due: Instant, period: Duration, reset: bool) -> Instant {
    if reset || now.saturating_duration_since(due) >= period {
        now + period
    } else {
        due + period
    }
}
struct App {
    path: PathBuf,
    events: EventLoopProxy<Ready>,
    player: Option<Player>,
    failure: Option<anyhow::Error>,
    smoke: bool,
    trace: bool,
}
struct Player {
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
        let display = if self.showing_proxy {
            self.proxy_gpu.as_ref().context("No proxy renderer")?
        } else {
            &self.gpu
        };
        if let Some(native) = self.native.as_ref().filter(|_| !self.showing_proxy) {
            native.draw(&view, [w, h - bar], self.turn)?;
        } else {
            display.draw(&view, [w, h - bar], self.turn, false)?;
        }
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
                "Rust Video Engine{}   ·   {:02}:{:02}   ·   #{}   ·   {}°",
                if self.showing_proxy { " · Proxy" } else { "" },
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
                    if self.dragging {
                        self.dragging = false;
                        self.scrub();
                    }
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
            !self.loaded || request.edit || request.proxy,
        );
        self.frame = frame;
        self.loaded = true;
        if self.frame == self.info.frames - 1 {
            self.playing = false;
        }
        if self.present()? && smoke {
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
            && let Err(e) = result.and_then(|i| {
                if self.trace {
                    p.ready_at = Instant::now();
                }
                p.ready(el, i, self.smoke)
            })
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
        let Some(p) = self.player.as_mut() else {
            return;
        };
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
            if p.prepare_early || Instant::now() >= p.due {
                p.request(p.frame + 1);
            } else {
                el.set_control_flow(ControlFlow::WaitUntil(p.due));
            }
        }
    }
}
pub fn run(path: &Path, smoke: bool) -> Result<()> {
    launch(path, smoke, false)
}

pub fn pace(path: &Path) -> Result<()> {
    anyhow::ensure!(
        Decoder::open(path)?.info().frames >= 901,
        "Need at least 901 frames"
    );
    launch(path, true, true)
}

fn launch(path: &Path, smoke: bool, trace: bool) -> Result<()> {
    let el = EventLoop::<Ready>::with_user_event().build()?;
    let mut app = App {
        path: path.to_owned(),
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

#[cfg(test)]
mod tests {
    use super::*;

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
