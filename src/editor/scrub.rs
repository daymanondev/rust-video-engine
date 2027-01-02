//! One in-flight scrub and one replaceable target. Only the newest completed
//! request may be drawn. The playback compositor never reads proxy pixels.
use super::{Compositor, Gpu, Project};
use anyhow::{Context, Result, ensure};
use rust_video_engine::{decode::Decoder, proxy};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

struct Session {
    project: Project,
    renderer: Compositor,
    cached_proxies: HashMap<PathBuf, PathBuf>,
    resolved: bool,
    proxies: usize,
    layers: usize,
}

impl Session {
    fn prepare(&mut self, frame: u32) -> Result<()> {
        if !self.resolved {
            let mut files = HashMap::new();
            for clip in self
                .project
                .tracks
                .iter_mut()
                .flatten()
                .filter(|c| !c.audio_only)
            {
                let path = files.entry(clip.path.clone()).or_insert_with(|| {
                    let info = Decoder::open(&clip.path).ok()?.info();
                    if let Ok(Some((sibling, _))) = proxy::probe(&clip.path, info) {
                        return Some(sibling);
                    }
                    let cached = self.cached_proxies.get(&clip.path)?;
                    proxy::probe_candidate(&clip.path, info, cached)
                        .ok()
                        .flatten()
                        .map(|(p, _)| p)
                });
                if let Some(proxy) = path {
                    clip.path = proxy.clone();
                    self.proxies += 1;
                }
            }
            self.resolved = true;
        }
        self.layers = self.renderer.prepare(&self.project, frame)?;
        Ok(())
    }
}

pub(super) struct Scrub {
    request: mpsc::Sender<(Session, u32)>,
    ready: mpsc::Receiver<(Session, Result<()>)>,
    idle: Option<Session>,
    cancel: Arc<AtomicBool>,
    pub(super) target: u32,
    shown: Option<u32>,
}

impl Drop for Scrub {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

impl Scrub {
    pub(super) fn start(gpu: &Gpu, p: &Project, frame: u32) -> Result<Self> {
        Self::start_with_proxies(gpu, p, frame, HashMap::new())
    }
    pub(super) fn start_with_proxies(
        gpu: &Gpu,
        p: &Project,
        frame: u32,
        cached_proxies: HashMap<PathBuf, PathBuf>,
    ) -> Result<Self> {
        let (tx, requests) = mpsc::channel::<(Session, u32)>();
        let (done, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        thread::Builder::new()
            .name("timeline-scrub".into())
            .spawn(move || {
                for (mut session, index) in requests {
                    let result = session.prepare(index);
                    if flag.load(Ordering::Acquire) || result.is_err() {
                        // Retire any uploads completed before the cancellation.
                        session.renderer.gpu.upload.queue.submit([]);
                    }
                    if done.send((session, result)).is_err() {
                        break;
                    }
                }
            })?;
        let idle = Session {
            project: p.clone(),
            renderer: Compositor::preview(gpu.for_input(p.info()), cancel.clone()),
            cached_proxies,
            resolved: false,
            proxies: 0,
            layers: 0,
        };
        let mut state = Self {
            request: tx,
            ready: rx,
            idle: Some(idle),
            cancel,
            target: frame,
            shown: None,
        };
        state.submit()?;
        Ok(state)
    }
    fn submit(&mut self) -> Result<()> {
        self.cancel.store(false, Ordering::Release);
        let session = self.idle.take().context("Preview already running")?;
        self.request
            .send((session, self.target))
            .map_err(|_| anyhow::anyhow!("Preview worker exited"))
    }
    pub(super) fn seek(&mut self, frame: u32) -> Result<()> {
        if frame == self.target {
            return Ok(());
        }
        self.target = frame;
        self.shown = None;
        if self.idle.is_some() {
            self.submit()?;
        } else {
            self.cancel.store(true, Ordering::Release);
        }
        Ok(())
    }
    pub(super) fn poll(&mut self) -> Result<bool> {
        if self.idle.is_some() {
            return Ok(false);
        }
        let (session, result) = match self.ready.try_recv() {
            Ok(reply) => reply,
            Err(mpsc::TryRecvError::Empty) => return Ok(false),
            Err(e) => return Err(e.into()),
        };
        self.idle = Some(session);
        if self.cancel.load(Ordering::Acquire) {
            self.submit()?;
            return Ok(false);
        }
        result?;
        self.shown = Some(self.target);
        Ok(true)
    }
    pub(super) fn image(&self) -> Option<(&Compositor, u32, bool)> {
        let s = self.idle.as_ref()?;
        Some((&s.renderer, self.shown?, s.proxies > 0))
    }
}

pub fn measure(p: &Project) -> Result<()> {
    let gpu = Gpu::new(&crate::gpu::instance(), p.info(), None)?;
    let texture = gpu.target(0);
    let view = texture.create_view(&Default::default());
    let mut original = Compositor::new(gpu);
    original.prepare(p, 0)?;
    original.draw(&view, p.size, true)?;
    println!("phase,frame,layers,proxy_clips,total_ms");
    let mut state: Option<Scrub> = None;
    for (i, frame) in [233, 41, 260, 10, 183, 63, 127].into_iter().enumerate() {
        let start = Instant::now();
        if let Some(s) = &mut state {
            if i == 6 {
                for f in 70..127 {
                    s.seek(f)?;
                }
            }
            s.seek(frame)?;
        } else {
            state = Some(Scrub::start(&original.gpu, p, frame)?);
        }
        let s = state.as_mut().unwrap();
        while !s.poll()? {
            ensure!(start.elapsed() < Duration::from_secs(30), "Scrub timeout");
            thread::sleep(Duration::from_micros(250));
        }
        let session = s.idle.as_ref().unwrap();
        let (video, index, _) = s.image().context("Missing preview")?;
        ensure!(
            index == frame && session.layers == p.tracks.len(),
            "Stale or incomplete preview"
        );
        video.draw(&view, p.size, true)?;
        let phase = match i {
            0 => "first",
            6 => "burst",
            _ => "drag",
        };
        println!(
            "{phase},{index},{},{},{:.6}",
            session.layers,
            session.proxies,
            start.elapsed().as_secs_f64() * 1000.
        );
    }
    let start = Instant::now();
    drop(state);
    let layers = original.prepare(p, 127)?;
    original.draw(&view, p.size, true)?;
    println!(
        "release,127,{layers},0,{:.6}",
        start.elapsed().as_secs_f64() * 1000.
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "Requires VIDEO_SAMPLE and Metal"]
    fn superseded_requests_draw_only_the_last_target() -> Result<()> {
        let path = std::env::var_os("VIDEO_SAMPLE").unwrap();
        let p = Project::demo(std::path::Path::new(&path), 2, 300, false)?;
        let gpu = Gpu::new(&crate::gpu::instance(), p.info(), None)?;
        let mut s = Scrub::start(&gpu, &p, 233)?;
        for n in 1..=41 {
            s.seek(n)?;
        }
        assert!(s.image().is_none());
        let start = Instant::now();
        while !s.poll()? {
            ensure!(start.elapsed() < Duration::from_secs(15), "Timeout");
            thread::sleep(Duration::from_millis(1));
        }
        let (preview, index, using_proxy) = s.image().unwrap();
        assert_eq!(index, 41);
        let target = gpu.target(0);
        let view = target.create_view(&Default::default());
        preview.draw(&view, p.size, true)?;
        let mut original = Compositor::new(gpu);
        let shown = original.gpu.readback(&target)?;
        drop(s);
        original.prepare(&p, 41)?;
        original.draw(&view, p.size, true)?;
        if !using_proxy {
            assert!(shown == original.gpu.readback(&target)?);
        }
        Ok(())
    }
}
