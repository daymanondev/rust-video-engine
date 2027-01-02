//! Concurrent per-lane FFmpeg decoders. A frame barrier keeps uploads
//! aligned to one timeline position before the shared Metal pass.
use super::{Project, caption_overlay::CaptionOverlay};
use crate::{
    cache::CachedDecoder,
    decode::{Backend, Decoder},
    gpu::{Gpu, Staging},
    surface::{NativeInput, PixelBuffer},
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
    pub native: usize,
    pub resident: usize,
    pub scratch: usize,
}

struct Reply {
    stats: Stats,
    picture: Picture,
}

enum Picture {
    Uploaded(Option<Staging>),
    Native(PixelBuffer),
}

enum Request {
    Picture {
        frame: u32,
        measure: bool,
        next: Option<u32>,
    },
    Prime(u32, bool),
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

// This worker never maps or copies the decoded planes on the CPU. It
// hands ownership of a retained pixel buffer to the compositor.
fn native_worker(
    mut decoder: Decoder,
    frames: mpsc::Receiver<Request>,
    done: mpsc::Sender<Result<Reply>>,
) {
    let mut ahead = Duration::ZERO;
    for request in frames {
        let (frame, measure, next) = match request {
            Request::Picture {
                frame,
                measure,
                next,
            } => (frame, measure, next),
            Request::Prime(index, measure) => {
                let start = measure.then(Instant::now);
                decoder.prime_next(index);
                if let Some(t) = start {
                    ahead += t.elapsed();
                }
                continue;
            }
            _ => continue,
        };
        let start = measure.then(Instant::now);
        let result = decoder.read_surface(frame).map(|image| Reply {
            picture: Picture::Native(image),
            stats: Stats {
                native: 1,
                decode: ahead + start.map_or(Duration::ZERO, |t| t.elapsed()),
                ..Stats::default()
            },
        });
        let prime = next.filter(|_| result.is_ok());
        if done.send(result).is_err() {
            break;
        }
        ahead = Duration::ZERO;
        if let Some(index) = prime {
            let start = measure.then(Instant::now);
            decoder.prime_next(index);
            if let Some(start) = start {
                ahead = start.elapsed();
            }
        }
    }
}

// Keep one picture of lookahead. At a cut only continue the same source
// or rewind it to frame zero. Arbitrary offsets can require a long preroll.
fn playback_target(
    p: &Project,
    lane: usize,
    frame: u32,
    layer_info: crate::decode::Info,
    across_cut: bool,
) -> Option<u32> {
    let clip = p.active(lane, frame)?;
    let cur = super::map_frame_to_media(clip.source_frame(frame), p.rate, layer_info);
    let next = frame + 1;
    if next < clip.end() {
        let nxt = super::map_frame_to_media(clip.source_frame(next), p.rate, layer_info);
        return (nxt == cur + 1).then_some(nxt);
    }
    if !across_cut {
        return None;
    }
    let following = p.active(lane, next)?;
    if following.path != clip.path || following.audio_only || following.opacity <= 0. {
        return None;
    }
    let next_start = super::map_frame_to_media(following.source, p.rate, layer_info);
    (next_start == 0 || next_start == cur + 1).then_some(next_start)
}

#[derive(Clone)]
struct UploadSlot {
    recycle: mpsc::Sender<Staging>,
    free: Arc<std::sync::Mutex<mpsc::Receiver<Staging>>>,
}

impl UploadSlot {
    fn take(&self) -> Option<Staging> {
        self.free.lock().ok()?.try_recv().ok()
    }
}

// These dedicated workers feed the active editor's presentation deadline.
// Avoid changing priorities for exports, scrubbing or the software default.
#[cfg(target_os = "macos")]
fn request_display_priority() {
    unsafe extern "C" {
        fn pthread_set_qos_class_self_np(class: u32, relative: i32) -> i32;
    }
    // QOS_CLASS_USER_INTERACTIVE from the Darwin sys/qos.h header.
    const INTERACTIVE: u32 = 0x21;
    // SAFETY: both arguments are valid scalar values. The request affects
    // only this worker. A denied hint leaves the system policy in place.
    let status = unsafe { pthread_set_qos_class_self_np(INTERACTIVE, 0) };
    if status != 0 {
        eprintln!("Display priority unavailable for timeline worker (error {status})");
    }
}

struct Layer {
    native: Option<NativeInput>,
    high_rate: bool,
    slot: UploadSlot,
    release_upload: Option<mpsc::Sender<()>>,
    path: PathBuf,
    gpu: Gpu,
    request: mpsc::Sender<Request>,
    ready: mpsc::Receiver<Result<Reply>>,
}

impl Layer {
    fn open(
        gpu: &Gpu,
        path: &Path,
        lanes: usize,
        cancel: Option<Arc<AtomicBool>>,
        native: bool,
        mixed: bool,
        partner: Option<&Layer>,
    ) -> Result<Self> {
        let (start, work) = mpsc::channel::<(crate::gpu::Upload, UploadSlot, bool)>();
        let (release, permit) = mpsc::channel();
        let (init, metadata) = mpsc::channel();
        let (request, frames) = mpsc::channel();
        let (done, ready) = mpsc::channel();
        let source = path.to_owned();
        let reuse_uploads = cancel.is_none();
        let device = gpu.device.clone();
        thread::Builder::new()
            .name("timeline-video".into())
            .spawn(move || {
                let opened = if native {
                    Decoder::open_layer_with(&source, lanes, Backend::VideoToolbox)
                } else {
                    Decoder::open_layer(&source, lanes)
                };
                let mut decoder = match opened {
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
                #[cfg(target_os = "macos")]
                if mixed && high_rate {
                    request_display_priority();
                }
                if init.send(Ok((info, high_rate))).is_err() {
                    return;
                }
                if native {
                    return native_worker(decoder, frames, done);
                }
                let Ok((upload, slot, shared)) = work.recv() else {
                    return;
                };
                let mut decoder = if let Some(signal) = cancel {
                    decoder.cancel = Some(signal);
                    CachedDecoder::new(decoder, 0)
                } else {
                    CachedDecoder::timeline(decoder, lanes)
                };
                let mut replay = Replay::default();
                let mut ahead_time = Duration::ZERO;
                let mut pending = None;
                while let Some(request) = pending.take().or_else(|| replay.next(&frames)) {
                    let (frame, measure, next) = match request {
                        Request::Prime(index, measure) => {
                            let start = measure.then(Instant::now);
                            decoder.prime(index);
                            if let Some(t) = start {
                                ahead_time += t.elapsed();
                            }
                            continue;
                        }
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
                            next,
                        } => (frame, measure, next),
                    };
                    replay.activate(frame, &mut decoder);
                    let start = if measure { Some(Instant::now()) } else { None };
                    let result = (|| -> Result<Reply> {
                        let f = decoder.timeline_frame(frame)?;
                        let decoded = start.map(|_| Instant::now());
                        // A shared lane may decode immediately, but cannot take
                        // its partner's staging slot until the copy has retired.
                        if shared {
                            permit.recv().context("Upload batch cancelled")?;
                        }
                        let uploading = start.map(|_| Instant::now());
                        // A busy or oversized buffer uses the original path.
                        // Fall back to a direct write when no buffer is mapped.
                        let staged = slot.take().or_else(|| {
                            // A GPU copy can complete while FFmpeg is decoding.
                            if high_rate && next.is_some() {
                                let _ = device.poll(PollType::Poll);
                                slot.take()
                            } else {
                                None
                            }
                        });
                        if let Some(buffer) = &staged {
                            buffer.write(&f);
                        } else {
                            upload.write(&f);
                        }
                        let (decode, upload) = match (start, decoded, uploading) {
                            (Some(a), Some(b), Some(c)) => (b - a, c.elapsed()),
                            _ => Default::default(),
                        };
                        let direct = usize::from(staged.is_none());
                        Ok(Reply {
                            picture: Picture::Uploaded(staged),
                            stats: Stats {
                                // Charge speculative decode to the next request,
                                // even when a seek makes that work redundant.
                                decode: decode + ahead_time,
                                direct,
                                native: 0,
                                upload,
                                hits: decoder.hits + decoder.disk_hits,
                                resident: decoder.resident_bytes(),
                                scratch: decoder.disk_bytes(),
                            },
                        })
                    })();
                    let ahead = next.filter(|_| high_rate && result.is_ok());
                    if done.send(result).is_err() {
                        break;
                    }
                    ahead_time = Duration::ZERO;
                    if let Some(index) = ahead {
                        // The frame barrier has released this worker. Only decode
                        // here: uploading would overwrite the current picture.
                        let start = measure.then(Instant::now);
                        decoder.prime(index);
                        if let Some(t) = start {
                            ahead_time = t.elapsed();
                        }
                    }
                }
            })?;
        let (info, high_rate) = metadata.recv()??;
        ensure!(
            info.width.max(info.height) <= gpu.device.limits().max_texture_dimension_2d,
            "Source exceeds texture limit"
        );
        let gpu = gpu.layer(info, native);
        // Pair only matching software planes. Textures and decoders stay
        // independent, only the temporary CPU-to-GPU copy buffer is shared.
        let partner = partner.filter(|other| {
            !native
                && high_rate
                && other.high_rate
                && other.native.is_none()
                && other.gpu.coded_size() == gpu.coded_size()
        });
        let shared = partner.is_some();
        let slot = match partner {
            Some(other) => other.slot.clone(),
            None => {
                let (recycle, free) = mpsc::channel();
                UploadSlot {
                    recycle,
                    free: Arc::new(std::sync::Mutex::new(free)),
                }
            }
        };
        let native = if native {
            Some(NativeInput::new(&gpu)?)
        } else {
            if reuse_uploads
                && !shared
                && let Some(buffer) = Staging::new(&gpu.device, &gpu.upload, lanes)
            {
                let _ = slot.recycle.send(buffer);
            }
            start
                .send((gpu.upload.clone(), slot.clone(), shared))
                .map_err(|_| anyhow::anyhow!("Video worker exited"))?;
            None
        };
        Ok(Self {
            native,
            high_rate,
            path: path.to_owned(),
            gpu,
            slot,
            release_upload: shared.then_some(release),
            request,
            ready,
        })
    }
}

pub struct Compositor {
    pub gpu: Gpu,
    // Only the last batch of plane copies. Never store a draw or a UI submission.
    transfer: Option<SubmissionIndex>,
    native_lanes: usize,
    layers: Vec<Option<Layer>>,
    visible: Vec<(usize, [f32; 4], f32, u32)>,
    caption: Option<String>,
    captions: CaptionOverlay,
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
        let captions = CaptionOverlay::new(&gpu);
        Self {
            gpu,
            transfer: None,
            native_lanes: 0,
            layers: vec![],
            visible: vec![],
            caption: None,
            captions,
            lanes: 0,
            stats: Stats::default(),
            measure: false,
            cancel: None,
        }
    }

    /// Use native VideoToolbox on the first `count` track slots. Other
    /// lanes keep their software decoding and the same compositing order.
    pub fn with_native_lanes(gpu: Gpu, count: usize) -> Result<Self> {
        ensure!(
            count <= super::MAX_TRACKS,
            "Native lane count exceeds the track limit"
        );
        ensure!(
            count == 0 || std::env::var_os("RVE_DECODER").is_none(),
            "Unset RVE_DECODER when selecting native timeline lanes"
        );
        Ok(Self {
            native_lanes: count,
            ..Self::new(gpu)
        })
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
                layer.native.is_none() && replay_eligible(w, h, self.lanes)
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
        for &(lane, _, _, _) in &self.visible {
            let clip = p.active(lane, end).context("Missing replay clip")?;
            let layer = self.layers[lane].as_ref().unwrap();
            ensure!(clip.path == layer.path, "Replay source changed");
            let mapped =
                super::map_frame_to_media(clip.source_frame(end), p.rate, layer.gpu.info());
            layer.request.send(Request::CatchUp(mapped))?;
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
        for &(lane, _, _, _) in &self.visible {
            let Some(clip) = p.active(lane, frame) else {
                continue;
            };
            let layer = self.layers[lane].as_ref().unwrap();
            let [w, h] = layer.gpu.source_size();
            if layer.native.is_none()
                && replay_eligible(w, h, self.lanes)
                && frame + 1 < clip.end()
                && clip.path == layer.path
            {
                let mapped =
                    super::map_frame_to_media(clip.source_frame(frame), p.rate, layer.gpu.info());
                let _ = layer.request.send(Request::Remember(mapped));
            }
        }
    }

    /// The paused picture is already uploaded. Start the next decode while
    /// the editor presents it and starts the audio clock.
    pub fn prime_start(&self, project: &Project, frame: u32) {
        for &(lane, _, _, _) in &self.visible {
            let layer = self.layers[lane].as_ref().unwrap();
            if layer.high_rate
                && let Some(index) = playback_target(project, lane, frame, layer.gpu.info(), true)
            {
                let _ = layer.request.send(Request::Prime(index, self.measure));
            }
        }
    }

    /// Clear visible layers so the next draw renders black (used when all clips
    /// at the playhead are offline in preview mode).
    pub fn clear(&mut self) {
        self.visible.clear();
        self.caption = None;
    }

    pub fn set_caption(&mut self, text: Option<String>) {
        self.caption = text;
    }

    /// Decode every visible layer, even when two clips use the same file.
    pub fn prepare(&mut self, p: &Project, frame: u32) -> Result<usize> {
        self.prepare_frame(p, frame, false)
    }

    /// During playback a worker may decode one more sequential picture
    /// after handing off the requested frame. No extra texture is allocated.
    pub fn prepare_playback(&mut self, p: &Project, frame: u32) -> Result<usize> {
        self.prepare_frame(p, frame, true)
    }

    fn prepare_frame(&mut self, p: &Project, frame: u32, playing: bool) -> Result<usize> {
        ensure!(frame < p.info().frames, "Frame outside timeline");
        if let Err(e) = self.dispatch(p, frame, playing) {
            // No pending reply from a partially initialized frame may be reused.
            self.layers.clear();
            self.visible.clear();
            self.caption = None;
            self.lanes = 0;
            return Err(e);
        }
        self.caption = p.visible_caption(frame).map(str::to_owned);
        Ok(self.visible.len())
    }

    fn dispatch(&mut self, p: &Project, frame: u32, playing: bool) -> Result<()> {
        self.visible.clear();
        let previous = self.transfer.take();
        if self.cancel.is_none() && !self.layers.is_empty() {
            // Before workers race for the same staging slots, retire only the
            // previous UHD transfer. This leaves the later video and UI passes
            // free to overlap decoding. Seeks and scrubs never wait here.
            let poll = match previous {
                Some(copy) if playing => PollType::WaitForSubmissionIndex(copy),
                _ => PollType::Poll,
            };
            self.gpu.device.poll(poll)?;
        }
        let n = p.tracks.len();
        if self.lanes != n {
            self.layers.clear();
            self.layers.resize_with(n, || None);
            self.lanes = n;
        }
        let mut first = Vec::with_capacity(n);
        let mut second = Vec::new();
        self.stats = Stats::default();
        for lane in 0..n {
            let Some(clip) = p
                .active(lane, frame)
                .filter(|c| !c.audio_only && c.opacity > 0.)
            else {
                continue;
            };
            let (prior, rest) = self.layers.split_at_mut(lane);
            let slot = &mut rest[0];
            if slot.as_ref().is_none_or(|l| l.path != clip.path) {
                *slot = Some(Layer::open(
                    &self.gpu,
                    &clip.path,
                    n,
                    self.cancel.clone(),
                    lane < self.native_lanes,
                    self.native_lanes > 0 && self.native_lanes < n,
                    if self.native_lanes > 0
                        && lane > self.native_lanes
                        && (lane - self.native_lanes) % 2 == 1
                    {
                        prior[lane - 1].as_ref()
                    } else {
                        None
                    },
                )?);
            }
            // Earlier lanes can start preroll while later inputs are opening.
            let layer = slot.as_ref().unwrap();
            let layer_info = layer.gpu.info();
            let request = Request::Picture {
                frame: super::map_frame_to_media(clip.source_frame(frame), p.rate, layer_info),
                measure: self.measure,
                next: if playing {
                    playback_target(p, lane, frame, layer_info, layer.high_rate)
                } else {
                    None
                },
            };
            layer.request.send(request)?;
            if layer.release_upload.is_some() {
                second.push(lane);
            } else {
                first.push(lane);
            }
            self.visible
                .push((lane, clip.rect, clip.opacity, u32::from(clip.turn)));
        }
        if second.is_empty() {
            return self.finish(&first);
        }
        // Only software layers populate the staging buffers. Release the
        // second group without waiting for native pictures to arrive.
        let native = first.partition_point(|&lane| lane < self.native_lanes);
        self.finish(&first[native..])?;
        first.truncate(native);
        // Retire just the first batch of copies before refilling those slots.
        // Never change the draw order or wait for the full render pass.
        if let Some(copy) = self.transfer.take() {
            self.gpu
                .device
                .poll(PollType::WaitForSubmissionIndex(copy))?;
        }

        for lane in second {
            let layer = self.layers[lane].as_ref().unwrap();
            layer.release_upload.as_ref().unwrap().send(())?;
            first.push(lane);
        }
        // Native workers were dispatched first. Bind their surfaces while the
        // second group fills the recycled slots. Draw order stays in visible.
        self.finish(&first)
    }
    fn finish(&mut self, batch: &[usize]) -> Result<()> {
        let mut result = Ok(());
        let mut copies = None;
        let mut high_rate = false;
        let mut buffers = Vec::new();
        for &lane in batch {
            let done = self.layers[lane]
                .as_ref()
                .unwrap()
                .ready
                .recv()
                .context("Decoder exited")?;
            match done {
                Ok(Reply {
                    stats: mut s,
                    picture,
                }) => {
                    let layer = self.layers[lane].as_mut().unwrap();
                    match picture {
                        Picture::Native(image) => {
                            let t = self.measure.then(Instant::now);
                            // Drain every pending reply even if one import fails.
                            if let Err(e) = layer
                                .native
                                .as_mut()
                                .expect("Native layer")
                                .bind(&mut layer.gpu, image)
                            {
                                result = Err(e);
                            }
                            s.upload = t.map_or(Duration::ZERO, |t| t.elapsed());
                        }
                        Picture::Uploaded(None) => (),
                        Picture::Uploaded(Some(buffer)) => {
                            high_rate |= layer.high_rate;
                            let encoder = copies.get_or_insert_with(|| {
                                self.gpu.device.create_command_encoder(&Default::default())
                            });
                            buffer.encode(encoder, &layer.gpu.upload);
                            buffers.push((buffer, layer.slot.recycle.clone()));
                        }
                    }
                    self.stats.decode = self.stats.decode.max(s.decode);
                    self.stats.upload = self.stats.upload.max(s.upload);
                    self.stats.direct += s.direct;
                    self.stats.native += s.native;
                    self.stats.hits += s.hits;
                    self.stats.resident += s.resident;
                    self.stats.scratch += s.scratch;
                }
                Err(e) => result = Err(e),
            }
        }
        if let Some(encoder) = copies {
            let copy = self.gpu.upload.queue.submit([encoder.finish()]);
            self.transfer = high_rate.then_some(copy);
            for (buffer, sender) in buffers {
                buffer.recycle(sender);
            }
        }
        result
    }

    pub fn draw(&self, target: &TextureView, size: [u32; 2], wait: bool) -> Result<()> {
        self.draw_with_caption(target, size, wait, None)
    }

    pub fn draw_with_caption(
        &self,
        target: &TextureView,
        size: [u32; 2],
        wait: bool,
        caption_override: Option<Option<&str>>,
    ) -> Result<()> {
        let mut retained = Vec::new();
        let mut encoder = self.gpu.device.create_command_encoder(&Default::default());
        let [w, h] = size.map(|n| n as f32);
        let [cw, ch] = self.gpu.source_size().map(|n| n as f32);
        let scale = (w / cw).min(h / ch);
        let (dw, dh) = (cw * scale, ch * scale);
        let canvas_x = (w - dw) * 0.5;
        let canvas_y = (h - dh) * 0.5;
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
            for &(lane, [left, top, width, height], opacity, turn) in &self.visible {
                let a = f64::from(opacity);
                pass.set_blend_constant(Color {
                    r: a,
                    g: a,
                    b: a,
                    a: 1.,
                });
                let x = canvas_x + left * dw;
                let y = canvas_y + top * dh;
                let rect = [x, y, (width * dw).min(w - x), (height * dh).min(h - y)];
                let layer = self.layers[lane].as_ref().unwrap();
                if let Some(native) = &layer.native {
                    retained.push(native.retain()?);
                }
                layer.gpu.draw_rect(&mut pass, rect, turn);
            }
            let effective = caption_override.unwrap_or(self.caption.as_deref());
            if let Some(text) = effective.filter(|t| !t.trim().is_empty()) {
                self.captions
                    .draw(&self.gpu, &mut pass, text, [canvas_x, canvas_y, dw, dh]);
            }
        }
        let submission = self.gpu.upload.queue.submit([encoder.finish()]);
        if !retained.is_empty() {
            // Rebinding or removing a lane can precede GPU completion.
            // Release this draw's images only after its submitted work retires.
            self.gpu
                .upload
                .queue
                .on_submitted_work_done(move || drop(retained));
        }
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
    fn lookahead_respects_source_and_cut_boundaries() {
        let clip = crate::timeline::Clip {
            path: "first.mp4".into(),
            at: 0,
            source: 4,
            length: 10,
            gain: 1.,
            muted: false,
            opacity: 1.,
            rect: [0., 0., 1., 1.],
            turn: 0,
            audio_only: false,
            dialogue: false,
            envelope: Vec::new(),
        };
        let mut project = Project {
            version: 1,
            size: [2160, 3840],
            rate: [60, 1],
            tracks: vec![vec![
                clip.clone(),
                crate::timeline::Clip {
                    at: 10,
                    source: 0,
                    ..clip
                },
            ]],
            captions: Vec::new(),
            hide_captions: false,
        };
        let layer_info = project.info();
        assert_eq!(playback_target(&project, 0, 8, layer_info, false), Some(13));
        assert_eq!(playback_target(&project, 0, 9, layer_info, false), None);
        assert_eq!(playback_target(&project, 0, 9, layer_info, true), Some(0));
        assert_eq!(playback_target(&project, 0, 19, layer_info, true), None);
        for (source, expected) in [(14, Some(14)), (11, None)] {
            project.tracks[0][1].source = source;
            assert_eq!(playback_target(&project, 0, 9, layer_info, true), expected);
        }
        project.tracks[0][1].source = 0;
        project.tracks[0][1].audio_only = true;
        assert_eq!(playback_target(&project, 0, 9, layer_info, true), None);
        project.tracks[0][1].audio_only = false;
        project.tracks[0][1].opacity = 0.;
        assert_eq!(playback_target(&project, 0, 9, layer_info, true), None);
        project.tracks[0][1].opacity = 1.;
        project.tracks[0][1].path = "second.mp4".into();
        assert_eq!(playback_target(&project, 0, 9, layer_info, true), None);
        project.tracks[0][1].path = "first.mp4".into();
        project.tracks[0][1].at = 11;
        assert_eq!(playback_target(&project, 0, 9, layer_info, true), None);
    }

    #[test]
    #[ignore = "Requires VIDEO_SAMPLE, Metal, VideoToolbox and an unset RVE_DECODER"]
    fn native_and_mixed_draws_match_software() -> Result<()> {
        compare_native_draws(4, &[0, 1, 4])
    }

    #[test]
    #[ignore = "Use UHD60 VIDEO_SAMPLE, Metal, VideoToolbox and an unset RVE_DECODER"]
    fn mixed_playback_matches_after_rewinds() -> Result<()> {
        compare_native_draws(8, &[0, 4])
    }

    // Withhold a native reply until the second software batch has returned.
    // The timeout only bounds a deadlock if the old ordering comes back.
    fn prepare_with_delayed_native(video: &mut Compositor, project: &Project) -> Result<()> {
        let mut intercept = |lane: usize| {
            let (tx, rx) = mpsc::channel();
            let real = std::mem::replace(&mut video.layers[lane].as_mut().unwrap().ready, rx);
            (tx, real)
        };
        let (send_native, native) = intercept(0);
        let (send_shared, shared) = intercept(5);
        let bridge = thread::spawn(move || {
            let reply = shared
                .recv_timeout(Duration::from_secs(5))
                .expect("The second batch waited on a native reply");
            assert!(matches!(
                &reply,
                Ok(Reply {
                    picture: Picture::Uploaded(Some(_)),
                    ..
                })
            ));
            assert!(send_shared.send(reply).is_ok());
            assert!(send_native.send(native.recv().unwrap()).is_ok());
            (native, shared)
        });
        let result = video.prepare_playback(project, 1);
        let (native, shared) = bridge.join().expect("Mixed playback dependency failed");
        video.layers[0].as_mut().unwrap().ready = native;
        video.layers[5].as_mut().unwrap().ready = shared;
        assert_eq!(result?, 8);
        Ok(())
    }

    fn compare_native_draws(lanes: usize, counts: &[usize]) -> Result<()> {
        use sha2::{Digest, Sha256};

        let source = std::env::var_os("VIDEO_SAMPLE").unwrap();
        let mut project = Project::demo(Path::new(&source), lanes, 150, false)?;
        // Exercise full-canvas blending and positioned layers in one pass.
        project.tracks[2][0].rect = [0.125, 0.25, 0.5, 0.5];
        for lane in 0..lanes {
            project.edit(lane, 75, crate::timeline::Edit::Split)?;
            project.tracks[lane][1].source = if lanes == 8 { 0 } else { 10 };
        }
        let info = project.info();
        let gpu = Gpu::new(&gpu::instance(), info, None)?;
        let mut video = Compositor::new(gpu);
        let target = video.gpu.target(0);
        let view = target.create_view(&Default::default());
        let frames = [0, 1, 2, 4, 41, 42, 8, 8, 9, 72, 73, 74, 75, 76, 149, 0];
        let mut expected = Vec::new();
        for &count in counts {
            video = Compositor::with_native_lanes(video.gpu, count)?;
            assert_eq!(video.prepare(&project, frames[0])?, lanes);
            if lanes == 8 && count == 4 {
                let slot = |i: usize| &video.layers[i].as_ref().unwrap().slot.free;
                let eligible = info.fps() >= 50. && info.width * info.height >= 3840 * 2160;
                assert_eq!(Arc::ptr_eq(slot(4), slot(5)), eligible);
                assert_eq!(Arc::ptr_eq(slot(6), slot(7)), eligible);
                assert!(!Arc::ptr_eq(slot(4), slot(6)));
            }
            if count != 0 {
                video.prime_start(&project, frames[0]);
            }
            for (i, &frame) in frames.iter().enumerate() {
                assert_eq!(video.stats.native, count);
                if count > 0 {
                    assert!(!video.use_rendered_replay());
                }
                video.draw(&view, project.size, false)?;
                if let Some(&next) = frames.get(i + 1) {
                    // Rebind before readback to exercise in-flight lifetime.
                    let visible = if i == 0
                        && lanes == 8
                        && count == 4
                        && video.layers[5].as_ref().unwrap().release_upload.is_some()
                        && info.width * info.height == 3840 * 2160
                    {
                        prepare_with_delayed_native(&mut video, &project)?;
                        lanes
                    } else if count == 0 || frame == 42 {
                        video.prepare(&project, next)?
                    } else {
                        video.prepare_playback(&project, next)?
                    };
                    assert_eq!(visible, lanes);
                } else {
                    // Drop every layer immediately after the last submission.
                    video = Compositor::new(video.gpu);
                }
                let hash = Sha256::digest(video.gpu.readback(&target)?);
                if count == 0 {
                    expected.push(hash);
                } else {
                    assert_eq!(
                        hash, expected[i],
                        "Changed frame {frame} with {count} native lanes"
                    );
                }
            }
        }
        Ok(())
    }

    #[test]
    #[ignore = "Requires VIDEO_SAMPLE and Metal. Use UHD60 to exercise staging reuse."]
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
        let frames = [0, 1, 2, 3, 5, 6, 41, 42, 8, 9, 72, 73, 74, 75, 76, 149, 0];
        let uhd = info.fps() >= 50. && info.width * info.height == 3840 * 2160;
        assert_eq!(playback.prepare_playback(&project, frames[0])?, 8);
        for (i, &frame) in frames.iter().enumerate() {
            // Dispatch the next upload while this draw may still be in flight.
            // Reading back first would hide the staging reuse race.
            playback.draw(&view, project.size, false)?;
            if let Some(&next) = frames.get(i + 1) {
                if uhd {
                    assert!(playback.transfer.is_some());
                }
                assert_eq!(playback.prepare_playback(&project, next)?, 8);
                if uhd {
                    assert_eq!(playback.stats.direct, 0);
                }
            }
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
                next: Some(next + 1),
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
            next: None,
        })?;
        assert!(matches!(
            replay.next(&rx),
            Some(Request::Picture {
                frame: 10,
                measure: false,
                next: None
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

    #[test]
    #[ignore = "Requires VIDEO_SAMPLE and Metal"]
    fn per_clip_rotation_matches_direct_gpu_across_quarter_turns_and_native() -> Result<()> {
        let source = std::env::var_os("VIDEO_SAMPLE").unwrap();
        let path = Path::new(&source);
        let mut p = Project::demo(path, 1, 60, false)?;
        let g = Gpu::new(&gpu::instance(), p.info(), None)?;
        let target = g.target(0);
        let view = target.create_view(&Default::default());
        let mut decoder = Decoder::open(path)?;
        let frame = decoder.read(12)?;
        let mut refs = Vec::new();
        for turn in 0..4u32 {
            g.upload.write(&frame);
            g.draw(&view, p.size, turn, true)?;
            refs.push(g.readback(&target)?);
        }
        // Distinct quarter-turns must actually produce different images on non-square source.
        if p.size[0] != p.size[1] {
            assert_ne!(refs[0], refs[1]);
            assert_ne!(refs[1], refs[3]);
            // Top-left corner of a 90-degree rotated portrait frame inside a portrait canvas is letterboxed black.
            assert_eq!(&refs[1][..4], &[0, 0, 0, 255]);
        }

        let mut compositor = Compositor::new(g);
        for turn in 0..4u8 {
            p.tracks[0][0].turn = turn;
            assert_eq!(compositor.prepare(&p, 12)?, 1);
            compositor.draw(&view, p.size, true)?;
            let got = compositor.gpu.readback(&target)?;
            assert_eq!(
                got, refs[turn as usize],
                "Software rotation mismatch for turn {turn}"
            );
        }

        if std::env::var_os("RVE_DECODER").is_none() {
            let mut native = Compositor::with_native_lanes(compositor.gpu, 1)?;
            for turn in [1u8, 2u8] {
                p.tracks[0][0].turn = turn;
                assert_eq!(native.prepare(&p, 12)?, 1);
                native.draw(&view, p.size, true)?;
                let got = native.gpu.readback(&target)?;
                assert_eq!(
                    got, refs[turn as usize],
                    "Native rotation mismatch for turn {turn}"
                );
            }
        }
        Ok(())
    }
}
