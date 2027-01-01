//! Concurrent per-lane FFmpeg decoders. A frame barrier keeps uploads
//! aligned to one timeline position before the shared Metal pass.
use super::Project;
use crate::{
    cache::CachedDecoder,
    decode::Decoder,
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
    pub resident: usize,
    pub scratch: usize,
}

struct Reply {
    stats: Stats,
    staged: Option<Staging>,
}

struct Layer {
    recycle: mpsc::Sender<Staging>,
    path: PathBuf,
    gpu: Gpu,
    request: mpsc::Sender<(u32, bool)>,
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
                if init.send(Ok(decoder.info())).is_err() {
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
                for (frame, measure) in frames {
                    let start = if measure { Some(Instant::now()) } else { None };
                    let result = (|| -> Result<Reply> {
                        let f = decoder.timeline_frame(frame)?;
                        let decoded = start.map(|_| Instant::now());
                        // A busy or oversized buffer uses the original path.
                        // Never wait for a mapping or omit a picture.
                        let staged = free.try_recv().ok();
                        if let Some(buffer) = &staged {
                            buffer.write(&f);
                        } else {
                            upload.write(&f);
                        }
                        let (decode, upload) = match (start, decoded) {
                            (Some(a), Some(b)) => (b - a, b.elapsed()),
                            _ => Default::default(),
                        };
                        let direct = usize::from(staged.is_none());
                        Ok(Reply {
                            staged,
                            stats: Stats {
                                decode,
                                direct,
                                upload,
                                hits: decoder.hits + decoder.disk_hits,
                                resident: decoder.resident_bytes(),
                                scratch: decoder.disk_bytes(),
                            },
                        })
                    })();
                    if done.send(result).is_err() {
                        break;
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

    /// Decode every visible layer, even when two clips use the same file.
    pub fn prepare(&mut self, p: &Project, frame: u32) -> Result<usize> {
        ensure!(frame < p.info().frames, "Frame outside timeline");
        if let Err(e) = self.dispatch(p, frame) {
            // No pending reply from a partially initialized frame may be reused.
            self.layers.clear();
            self.visible.clear();
            self.lanes = 0;
            return Err(e);
        }
        self.finish()
    }

    fn dispatch(&mut self, p: &Project, frame: u32) -> Result<()> {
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
            slot.as_ref()
                .unwrap()
                .request
                .send((clip.source_frame(frame), self.measure))?;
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
