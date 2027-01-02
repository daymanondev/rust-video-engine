//! Concurrent per-lane FFmpeg decoders. A frame barrier keeps uploads
//! aligned to one timeline position before the shared Metal pass.
use super::Project;
use crate::{
    cache::CachedDecoder,
    decode::{Backend, Decoder},
    gpu::{Gpu, Staging},
};
use anyhow::{Context, Result, ensure};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool, mpsc},
    thread,
    time::{Duration, Instant},
};
use wgpu::*;

#[derive(Default, Clone, Copy)]
pub struct Stats {
    /// Concurrent maxima, potentially on different lanes. Do not add them.
    pub decode: Duration,
    pub upload: Duration,
    pub hits: u64,
    pub direct: usize,
    pub prepacked: usize,
    pub resident: usize,
    pub scratch: usize,
}

struct Reply {
    stats: Stats,
    staged: Option<Staging>,
}

enum Request {
    Picture {
        frame: u32,
        measure: bool,
        remaining: u32,
    },
    Remember(u32),
    CatchUp(u32),
    Forget,
}

// Both contexts stay on the lane's FFmpeg thread. A replay request
// never queues a picture, touches a texture or holds the frame barrier.
#[derive(Default)]
struct Replay {
    spare: Option<Decoder>,
    target: Option<u32>,
    continuing: bool,
    ready: bool,
}

impl Replay {
    fn catch_up(
        decoder: &mut CachedDecoder,
        end: u32,
        frames: &mpsc::Receiver<Request>,
    ) -> Option<Request> {
        let mut pending = None;
        decoder.catch_up(end, || {
            // A request for the exact handoff needs the work in progress.
            // Any other request gets priority at the next packet boundary.
            if pending.is_some() {
                return false;
            }
            match frames.try_recv() {
                Ok(r) => {
                    let handoff = matches!(r, Request::Picture { frame, .. } if frame == end + 1);
                    pending = Some(r);
                    !handoff
                }
                Err(mpsc::TryRecvError::Empty) => false,
                Err(mpsc::TryRecvError::Disconnected) => true,
            }
        });
        pending
    }

    fn arm(&mut self, path: &Path, lanes: usize, at: u32) {
        if self.target == Some(at) {
            return;
        }
        if self.spare.is_none() {
            self.spare = Decoder::open_layer(path, lanes).ok();
        }
        self.target = self.spare.as_ref().map(|_| at);
        self.ready = false;
        self.continuing = false;
    }

    fn next(&mut self, frames: &mpsc::Receiver<Request>) -> Option<Request> {
        if !self.ready
            && let (Some(at), Some(spare)) = (self.target, &mut self.spare)
        {
            let mut pending = None;
            let progress = spare.advance(at, self.continuing, || {
                match frames.try_recv() {
                    Ok(r) => pending = Some(r),
                    Err(mpsc::TryRecvError::Empty) => return false,
                    Err(mpsc::TryRecvError::Disconnected) => (),
                }
                true
            });
            match progress {
                Ok(Some(_)) => self.ready = true,
                Ok(None) => {
                    self.continuing = true;
                    return pending;
                }
                Err(_) => *self = Self::default(),
            }
        }
        frames.recv().ok()
    }

    fn activate(&mut self, frame: u32, decoder: &mut CachedDecoder) {
        if self.ready
            && let (Some(at), Some(spare)) = (self.target, &mut self.spare)
            && at + 1 == frame
            && decoder.resume_from(at, spare)
        {
            self.ready = false;
            self.continuing = false;
        }
    }
}

// Each lane owns one staging buffer. It is either mapped here, in a reply,
// in flight on Metal or back in the free queue, never in two places.
#[derive(Default)]
struct Lookahead {
    packed: Option<(u32, Staging)>,
    decode: Duration,
    upload: Duration,
}

fn available(free: &mpsc::Receiver<Staging>, device: &Device, poll: bool) -> Option<Staging> {
    free.try_recv().ok().or_else(|| {
        if poll {
            // A copy may have finished during decode. Never block on a mapping.
            let _ = device.poll(PollType::Poll);
            free.try_recv().ok()
        } else {
            None
        }
    })
}

impl Lookahead {
    fn prime(&mut self, decoder: &mut CachedDecoder, frame: u32, measure: bool) -> bool {
        let start = measure.then(Instant::now);
        let ready = decoder.prime(frame);
        if let Some(t) = start {
            self.decode += t.elapsed();
        }
        ready
    }

    fn pack(
        &mut self,
        decoder: &mut CachedDecoder,
        frame: u32,
        buffer: Staging,
        measure: bool,
    ) -> Result<(), Staging> {
        let start = measure.then(Instant::now);
        // Only consume a successful software prime. A speculative error
        // leaves the next explicit request responsible for a checked read.
        let Ok(f) = decoder.timeline_frame(frame) else {
            return Err(buffer);
        };
        buffer.write(&f);
        self.packed = Some((frame, buffer));
        if let Some(t) = start {
            self.upload = t.elapsed();
        }
        Ok(())
    }
}

struct Layer {
    recycle: mpsc::Sender<Staging>,
    path: PathBuf,
    gpu: Gpu,
    request: mpsc::Sender<Request>,
    ready: mpsc::Receiver<Result<Reply>>,
}

impl Layer {
    fn open(gpu: &Gpu, path: &Path, lanes: usize, cancel: Option<Arc<AtomicBool>>) -> Result<Self> {
        let (recycle, free) = mpsc::channel::<Staging>();
        let (start, work) = mpsc::channel::<crate::gpu::Upload>();
        let (init, metadata) = mpsc::channel();
        let (request, frames) = mpsc::channel();
        let (done, ready) = mpsc::channel();
        let source = path.to_owned();
        let reuse_uploads = cancel.is_none();
        let device = gpu.device.clone();
        let unused = recycle.clone();
        thread::Builder::new()
            .name("timeline-video".into())
            .spawn(move || {
                let mut decoder = match Decoder::open_layer(&source, lanes) {
                    Ok(d) => d,
                    Err(e) => {
                        let _ = init.send(Err(e));
                        return;
                    }
                };
                let info = decoder.info();
                let high_rate = reuse_uploads
                    && info.fps() >= 50.
                    && info.width * info.height >= 3840 * 2160
                    && lanes >= 8;
                if init.send(Ok(info)).is_err() {
                    return;
                }
                let Ok(upload) = work.recv() else {
                    return;
                };
                let mut decoder = if let Some(signal) = cancel {
                    decoder.cancel = Some(signal);
                    CachedDecoder::new(decoder, 0)
                } else {
                    CachedDecoder::timeline(decoder, lanes)
                };
                let mut replay = Replay::default();
                let mut ahead = Lookahead::default();
                let mut pending = None;
                while let Some(request) = pending.take().or_else(|| replay.next(&frames)) {
                    let (frame, measure, remaining) = match request {
                        Request::Forget => {
                            replay = Replay::default();
                            continue;
                        }
                        Request::CatchUp(end) => {
                            pending = Replay::catch_up(&mut decoder, end, &frames);
                            continue;
                        }
                        Request::Remember(at) => {
                            replay.arm(&source, lanes, at);
                            continue;
                        }
                        Request::Picture {
                            frame,
                            measure,
                            remaining,
                        } => (frame, measure, remaining),
                    };
                    replay.activate(frame, &mut decoder);
                    let start = if measure { Some(Instant::now()) } else { None };
                    let result = (|| -> Result<Reply> {
                        let queued = ahead.packed.take();
                        let prepacked =
                            usize::from(queued.as_ref().is_some_and(|(at, _)| *at == frame));
                        let (staged, decoded) = match queued {
                            Some((at, buffer)) if at == frame => (Some(buffer), start),
                            other => {
                                let f = decoder.timeline_frame(frame)?;
                                let decoded = start.map(|_| Instant::now());
                                let staged = other.map(|(_, b)| b).or_else(|| {
                                    available(&free, &device, high_rate && remaining > 0)
                                });
                                if let Some(buffer) = &staged {
                                    buffer.write(&f);
                                } else {
                                    upload.write(&f);
                                }
                                (staged, decoded)
                            }
                        };
                        let (decode, upload) = match (start, decoded) {
                            (Some(a), Some(b)) => (b - a, b.elapsed()),
                            _ => Default::default(),
                        };
                        let direct = usize::from(staged.is_none());
                        Ok(Reply {
                            staged,
                            stats: Stats {
                                // Charge speculative decode to the next request,
                                // even when a seek makes that work redundant.
                                decode: decode + ahead.decode,
                                prepacked,
                                direct,
                                upload: upload + ahead.upload,
                                hits: decoder.hits + decoder.disk_hits,
                                resident: decoder.resident_bytes(),
                                scratch: decoder.disk_bytes(),
                            },
                        })
                    })();
                    let predict = remaining > 0 && high_rate && result.is_ok();
                    if done.send(result).is_err() {
                        break;
                    }
                    ahead = Lookahead::default();
                    if predict
                        && ahead.prime(&mut decoder, frame + 1, measure)
                        && let Some(buffer) = available(&free, &device, true)
                    {
                        // The mapped buffer can hold N+1 while FFmpeg prepares
                        // N+2. Only the compositor can commit it to a texture.
                        if let Err(buffer) = ahead.pack(&mut decoder, frame + 1, buffer, measure) {
                            let _ = unused.send(buffer);
                        } else if remaining > 1 {
                            match frames.try_recv() {
                                Ok(r) => pending = Some(r),
                                Err(mpsc::TryRecvError::Disconnected) => break,
                                Err(mpsc::TryRecvError::Empty) => {
                                    ahead.prime(&mut decoder, frame + 2, measure);
                                }
                            }
                        }
                    }
                }
            })?;
        let info = metadata.recv()??;
        ensure!(
            info.width.max(info.height) <= gpu.device.limits().max_texture_dimension_2d,
            "Source exceeds texture limit"
        );
        let gpu = gpu.layer(info);
        if reuse_uploads && let Some(buffer) = Staging::new(&gpu.device, &gpu.upload, lanes) {
            let _ = recycle.send(buffer);
        }
        start
            .send(gpu.upload.clone())
            .map_err(|_| anyhow::anyhow!("Video worker exited"))?;
        Ok(Self {
            path: path.to_owned(),
            gpu,
            recycle,
            request,
            ready,
        })
    }
}

pub struct Compositor {
    pub gpu: Gpu,
    layers: Vec<Option<Layer>>,
    visible: Vec<(usize, [f32; 4], f32)>,
    lanes: usize,
    pub stats: Stats,
    pub measure: bool,
    cancel: Option<Arc<AtomicBool>>,
}

fn replay_eligible(w: u32, h: u32, lanes: usize) -> bool {
    let pixels = w as usize * h as usize;
    pixels <= 1920 * 1080 && pixels * 3 / 2 <= (32 << 20) / lanes
}

impl Compositor {
    pub fn new(gpu: Gpu) -> Self {
        Self {
            gpu,
            layers: vec![],
            visible: vec![],
            lanes: 0,
            stats: Stats::default(),
            measure: false,
            cancel: None,
        }
    }

    /// Use a separate set of cancellable workers for transient scrub frames.
    pub fn preview(gpu: Gpu, signal: Arc<AtomicBool>) -> Self {
        Self {
            cancel: Some(signal),
            ..Self::new(gpu)
        }
    }

    /// Only replace the spare decoder policy for a fully eligible stack.
    pub fn use_rendered_replay(&self) -> bool {
        if self.cancel.is_some()
            || self.lanes < 4
            || self.visible.len() != self.lanes
            || !matches!(Backend::from_env(), Ok(Backend::Software))
            || !self.layers.iter().flatten().all(|layer| {
                let [w, h] = layer.gpu.source_size();
                replay_eligible(w, h, self.lanes)
            })
        {
            return false;
        }
        for layer in self.layers.iter().flatten() {
            let _ = layer.request.send(Request::Forget);
        }
        true
    }

    /// Reposition the existing decoders while an uninterrupted run of
    /// previously composited pictures is on screen. No textures are changed.
    pub fn catch_up(&self, p: &Project, end: u32) -> Result<()> {
        for &(lane, _, _) in &self.visible {
            let clip = p.active(lane, end).context("Missing replay clip")?;
            let layer = self.layers[lane].as_ref().unwrap();
            ensure!(clip.path == layer.path, "Replay source changed");
            layer
                .request
                .send(Request::CatchUp(clip.source_frame(end)))?;
        }
        Ok(())
    }

    /// Prepare one replay position per eligible lane during worker idle time.
    /// No speculative work for scrub, export, ordinary startup or large stacks.
    pub fn remember_start(&self, p: &Project, frame: u32) {
        if frame == 0
            || self.cancel.is_some()
            || !matches!(Backend::from_env(), Ok(Backend::Software))
        {
            return;
        }
        for &(lane, _, _) in &self.visible {
            let Some(clip) = p.active(lane, frame) else {
                continue;
            };
            let layer = self.layers[lane].as_ref().unwrap();
            let [w, h] = layer.gpu.source_size();
            if replay_eligible(w, h, self.lanes)
                && frame + 1 < clip.end()
                && clip.path == layer.path
            {
                let _ = layer
                    .request
                    .send(Request::Remember(clip.source_frame(frame)));
            }
        }
    }

    /// Decode every visible layer, even when two clips use the same file.
    pub fn prepare(&mut self, p: &Project, frame: u32) -> Result<usize> {
        self.prepare_frame(p, frame, false)
    }

    /// During UHD playback a worker may pack the next frame and prime one
    /// more in FFmpeg. Both slots reuse existing storage within this clip.
    pub fn prepare_playback(&mut self, p: &Project, frame: u32) -> Result<usize> {
        self.prepare_frame(p, frame, true)
    }

    fn prepare_frame(&mut self, p: &Project, frame: u32, playing: bool) -> Result<usize> {
        ensure!(frame < p.info().frames, "Frame outside timeline");
        if let Err(e) = self.dispatch(p, frame, playing) {
            // No pending reply from a partially initialized frame may be reused.
            self.layers.clear();
            self.visible.clear();
            self.lanes = 0;
            return Err(e);
        }
        self.finish()
    }

    fn dispatch(&mut self, p: &Project, frame: u32, playing: bool) -> Result<()> {
        self.visible.clear();
        if self.cancel.is_none() && !self.layers.is_empty() {
            self.gpu.device.poll(PollType::Poll)?;
        }
        let n = p.tracks.len();
        if self.lanes != n {
            self.layers.clear();
            self.layers.resize_with(n, || None);
            self.lanes = n;
        }
        for lane in 0..n {
            let Some(clip) = p
                .active(lane, frame)
                .filter(|c| !c.audio_only && c.opacity > 0.)
            else {
                continue;
            };
            let slot = &mut self.layers[lane];
            if slot.as_ref().is_none_or(|l| l.path != clip.path) {
                *slot = Some(Layer::open(&self.gpu, &clip.path, n, self.cancel.clone())?);
            }
            // Earlier lanes can start preroll while later inputs are opening.
            slot.as_ref().unwrap().request.send(Request::Picture {
                frame: clip.source_frame(frame),
                measure: self.measure,
                remaining: if playing { clip.end() - frame - 1 } else { 0 },
            })?;
            self.visible.push((lane, clip.rect, clip.opacity));
        }
        Ok(())
    }
    fn finish(&mut self) -> Result<usize> {
        let mut result = Ok(());
        let mut copies = None;
        let mut buffers = Vec::new();
        self.stats = Stats::default();
        for &(lane, _, _) in &self.visible {
            let done = self.layers[lane]
                .as_ref()
                .unwrap()
                .ready
                .recv()
                .context("Decoder exited")?;
            match done {
                Ok(Reply { stats: s, staged }) => {
                    if let Some(buffer) = staged {
                        let layer = self.layers[lane].as_ref().unwrap();
                        let encoder = copies.get_or_insert_with(|| {
                            self.gpu.device.create_command_encoder(&Default::default())
                        });
                        buffer.encode(encoder, &layer.gpu.upload);
                        buffers.push((buffer, layer.recycle.clone()));
                    }
                    self.stats.decode = self.stats.decode.max(s.decode);
                    self.stats.upload = self.stats.upload.max(s.upload);
                    self.stats.direct += s.direct;
                    self.stats.prepacked += s.prepacked;
                    self.stats.hits += s.hits;
                    self.stats.resident += s.resident;
                    self.stats.scratch += s.scratch;
                }
                Err(e) => result = Err(e),
            }
        }
        if let Some(encoder) = copies {
            self.gpu.upload.queue.submit([encoder.finish()]);
            for (buffer, sender) in buffers {
                buffer.recycle(sender);
            }
        }
        result?;
        Ok(self.visible.len())
    }

    pub fn draw(&self, target: &TextureView, size: [u32; 2], wait: bool) -> Result<()> {
        let mut encoder = self.gpu.device.create_command_encoder(&Default::default());
        let [w, h] = size.map(|n| n as f32);
        let [cw, ch] = self.gpu.source_size().map(|n| n as f32);
        let scale = (w / cw).min(h / ch);
        let (dw, dh) = (cw * scale, ch * scale);
        {
            let mut pass = encoder.begin_render_pass(&RenderPassDescriptor {
                color_attachments: &[Some(RenderPassColorAttachment {
                    view: target,
                    resolve_target: None,
                    depth_slice: None,
                    ops: Operations {
                        load: LoadOp::Clear(Color::BLACK),
                        store: StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            for &(lane, [left, top, width, height], opacity) in &self.visible {
                let a = f64::from(opacity);
                pass.set_blend_constant(Color {
                    r: a,
                    g: a,
                    b: a,
                    a: 1.,
                });
                let x = (w - dw) * 0.5 + left * dw;
                let y = (h - dh) * 0.5 + top * dh;
                let rect = [x, y, (width * dw).min(w - x), (height * dh).min(h - y)];
                self.layers[lane]
                    .as_ref()
                    .unwrap()
                    .gpu
                    .draw_rect(&mut pass, rect, 0);
            }
        }
        let submission = self.gpu.upload.queue.submit([encoder.finish()]);
        if wait {
            self.gpu
                .device
                .poll(PollType::WaitForSubmissionIndex(submission))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpu;
    #[test]
    #[ignore = "Requires VIDEO_SAMPLE and Metal. Use an eight-lane UHD60 input for lookahead."]
    fn playback_matches_checked_reads_across_seeks_and_cuts() -> Result<()> {
        let source = std::env::var_os("VIDEO_SAMPLE").unwrap();
        let mut project = Project::demo(Path::new(&source), 8, 150, false)?;
        for lane in 0..8 {
            project.edit(lane, 75, crate::timeline::Edit::Split)?;
            // Force a source discontinuity at the edit on the same layer.
            project.tracks[lane][1].source = 10;
        }
        let info = project.info();
        let gpu = Gpu::new(&gpu::instance(), info, None)?;
        let target = gpu.target(0);
        let view = target.create_view(&Default::default());
        let mut playback = Compositor::new(gpu);
        let mut reference = Compositor::new(Gpu::new(&gpu::instance(), info, None)?);
        let expected = reference.gpu.target(0);
        let reference_view = expected.create_view(&Default::default());
        for frame in [0, 1, 2, 3, 5, 6, 41, 42, 8, 9, 72, 73, 74, 75, 76, 149, 0] {
            assert_eq!(playback.prepare_playback(&project, frame)?, 8);
            playback.draw(&view, project.size, true)?;
            assert_eq!(reference.prepare(&project, frame)?, 8);
            reference.draw(&reference_view, project.size, true)?;
            assert!(
                playback.gpu.readback(&target)? == reference.gpu.readback(&expected)?,
                "Playback changed pixels at frame {frame}"
            );
        }
        Ok(())
    }

    #[test]
    #[ignore = "Requires VIDEO_SAMPLE"]
    fn catch_up_handles_exact_and_interrupted_requests() -> Result<()> {
        let source = std::env::var_os("VIDEO_SAMPLE").unwrap();
        let path = Path::new(&source);
        let mut live = CachedDecoder::timeline(Decoder::open_layer(path, 8)?, 8);
        let mut reference = Decoder::open(path)?;
        let (tx, rx) = mpsc::channel();
        for (end, next) in [(184, 185), (240, 41), (89, 90), (185, 170)] {
            tx.send(Request::Picture {
                frame: next,
                measure: false,
                remaining: 1,
            })?;
            let Some(Request::Picture { frame, .. }) = Replay::catch_up(&mut live, end, &rx) else {
                panic!("Lost a playback request");
            };
            assert_eq!(frame, next);
            for index in next..=next + 1 {
                let a = live.timeline_frame(index)?;
                let b = reference.read(index)?;
                assert_eq!(a.pts, b.pts);
                for (x, y) in a.planes.iter().zip(&b.planes) {
                    for (l, r) in x
                        .bytes
                        .chunks(x.stride as usize)
                        .zip(y.bytes.chunks(y.stride as usize))
                    {
                        assert!(l[..x.width as usize] == r[..y.width as usize]);
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    #[ignore = "Requires VIDEO_SAMPLE"]
    fn replay_yields_and_preserves_exact_frames() -> Result<()> {
        let source = std::env::var_os("VIDEO_SAMPLE").unwrap();
        let path = Path::new(&source);
        let mut live = CachedDecoder::timeline(Decoder::open_layer(path, 8)?, 8);
        let mut reference = Decoder::open(path)?;
        let mut replay = Replay::default();
        let (tx, rx) = mpsc::channel();
        replay.arm(path, 8, 41);
        tx.send(Request::Picture {
            frame: 10,
            measure: false,
            remaining: 0,
        })?;
        assert!(matches!(
            replay.next(&rx),
            Some(Request::Picture {
                frame: 10,
                measure: false,
                remaining: 0
            })
        ));
        assert!(replay.continuing && !replay.ready);
        // Replace an incomplete target, then prime in short bursts.
        replay.arm(path, 8, 170);
        assert!(!replay.continuing);
        for start in [170, 170, 41] {
            replay.arm(path, 8, start);
            let spare = replay.spare.as_mut().unwrap();
            loop {
                let mut calls = 0;
                if spare
                    .advance(start, replay.continuing, || {
                        calls += 1;
                        calls > 3
                    })?
                    .is_some()
                {
                    replay.ready = true;
                    break;
                }
                replay.continuing = true;
            }
            live.timeline_frame(start)?;
            live.timeline_frame(10)?;
            live.timeline_frame(11)?;
            replay.activate(start + 1, &mut live);
            assert!(replay.ready, "Do not consume an unrelated bookmark");
            live.timeline_frame(start)?;
            replay.activate(start + 1, &mut live);
            assert!(!replay.ready);
            for i in start + 1..=start + 5 {
                let a = live.timeline_frame(i)?;
                let b = reference.read(i)?;
                assert_eq!(a.pts, b.pts);
                for (x, y) in a.planes.iter().zip(&b.planes) {
                    for (l, r) in x
                        .bytes
                        .chunks(x.stride as usize)
                        .zip(y.bytes.chunks(y.stride as usize))
                    {
                        assert!(l[..x.width as usize] == r[..y.width as usize]);
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    #[ignore = "Requires VIDEO_SAMPLE and Metal"]
    fn blend_matches_independent_source_pixels_and_gaps_are_black() -> Result<()> {
        let source = std::env::var_os("VIDEO_SAMPLE").unwrap();
        let path = Path::new(&source);
        let mut p = Project::demo(path, 2, 300, false)?;
        let g = Gpu::new(&gpu::instance(), p.info(), None)?;
        let target = g.target(0);
        let view = target.create_view(&Default::default());
        let mut decoder = Decoder::open(path)?;
        let mut refs = Vec::new();
        for track in &p.tracks {
            g.upload.write(&decoder.read(track[0].source + 11)?);
            g.draw(&view, p.size, 0, true)?;
            refs.push(g.readback(&target)?);
        }
        let mut compositor = Compositor::new(g);
        assert_eq!(compositor.prepare(&p, 11)?, 2);
        compositor.draw(&view, p.size, true)?;
        let mixed = compositor.gpu.readback(&target)?;
        let mut changed = 0;
        for (i, &pixel) in mixed.iter().enumerate().step_by(211) {
            let expected = (u16::from(refs[0][i]) + u16::from(refs[1][i])) / 2;
            assert!(pixel.abs_diff(expected as u8) <= 2, "Pixel {i}");
            changed += usize::from(pixel.abs_diff(refs[0][i]) > 4);
        }
        assert!(changed > 100);
        for t in &mut p.tracks {
            t[0].at = 1;
        }
        assert_eq!(compositor.prepare(&p, 0)?, 0);
        compositor.draw(&view, p.size, true)?;
        assert!(
            compositor
                .gpu
                .readback(&target)?
                .chunks_exact(4)
                .all(|p| p == [0, 0, 0, 255])
        );
        Ok(())
    }
}
