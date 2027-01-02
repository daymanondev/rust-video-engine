//! FFmpeg boundary. Own one demuxer and decoder on a single thread.
//! Pixels borrowed by a Frame cannot outlive the next decoder operation.
use anyhow::{Context, Result, bail, ensure};
use ffmpeg_sys_next::*;
use std::{
    ffi::{CStr, CString},
    path::Path,
    ptr::{null, null_mut},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Info {
    pub width: u32,
    pub height: u32,
    pub frames: u32,
    pub rate: [i32; 2],
}

impl Info {
    pub fn fps(self) -> f64 {
        self.rate[0] as f64 / self.rate[1] as f64
    }
    pub fn size(self, turn: u32) -> [u32; 2] {
        if turn.is_multiple_of(2) {
            [self.width, self.height]
        } else {
            [self.height, self.width]
        }
    }
}

pub struct Plane<'a> {
    pub bytes: &'a [u8],
    pub stride: u32,
    pub width: u32,
    pub height: u32,
}

pub struct Frame<'a> {
    pub pts: i64,
    pub planes: [Plane<'a>; 3],
}

/// A forced backend never silently changes decoder during a benchmark.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    Software,
    VideoToolbox,
}

impl Backend {
    pub fn from_env() -> Result<Self> {
        match std::env::var("RVE_DECODER").as_deref() {
            Ok("vt") => Ok(Self::VideoToolbox),
            Ok("cpu") | Err(std::env::VarError::NotPresent) => Ok(Self::Software),
            _ => bail!("RVE_DECODER must be cpu or vt"),
        }
    }
}

// SAFETY: FFmpeg passes a list terminated with AV_PIX_FMT_NONE. Only return
// an advertised hardware format. Refuse a silent fallback on this path.
unsafe extern "C" fn choose_vt(
    _: *mut AVCodecContext,
    mut fmt: *const AVPixelFormat,
) -> AVPixelFormat {
    use AVPixelFormat::*;
    unsafe {
        while *fmt != AV_PIX_FMT_NONE {
            if *fmt == AV_PIX_FMT_VIDEOTOOLBOX {
                return *fmt;
            }
            fmt = fmt.add(1);
        }
    }
    AV_PIX_FMT_NONE
}

// A frame-threaded decoder keeps extra decoded frames alive. Limit the
// increase to the measured 1080p H.264 case and reserve two logical CPUs.
fn interactive_threads(cpus: usize, width: i32, height: i32, h264: bool) -> i32 {
    if !h264 || width <= 0 || height <= 0 || i64::from(width) * i64::from(height) > 1920 * 1080 {
        return 4;
    }
    cpus.saturating_sub(2).clamp(4, 12) as i32
}

pub struct Decoder {
    forward_window: u32,
    skip_preroll: bool,
    pub(crate) cancel: Option<Arc<AtomicBool>>,
    backend: Backend,
    mapped: *mut AVFrame,
    chroma: [Vec<u8>; 2],
    format: *mut AVFormatContext,
    codec: *mut AVCodecContext,
    packet: *mut AVPacket,
    frame: *mut AVFrame,
    stream: i32,
    time_base: AVRational,
    primed: Option<(u32, i64)>,
    next: Option<u32>,
    draining: bool,
    info: Info,
}

pub(crate) fn check(code: i32) -> Result<i32> {
    if code < 0 {
        let mut msg = [0i8; 256];
        // SAFETY: av_strerror writes a terminated string within msg.
        unsafe {
            av_strerror(code, msg.as_mut_ptr(), msg.len());
            bail!(
                "FFmpeg {code}: {}",
                CStr::from_ptr(msg.as_ptr()).to_string_lossy()
            );
        }
    }
    Ok(code)
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: each pointer is either null or owned by this decoder, including
        // partially initialized instances when opening a stream fails.
        unsafe {
            av_frame_free(&mut self.mapped);
            av_frame_free(&mut self.frame);
            av_packet_free(&mut self.packet);
            avcodec_free_context(&mut self.codec);
            avformat_close_input(&mut self.format);
        }
    }
}

impl Decoder {
    pub fn info(&self) -> Info {
        self.info
    }
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_with(path, Backend::from_env()?)
    }
    /// Software originals can use additional frame threads for random access.
    /// Proxies, prepared copies and validation decoders keep the baseline policy.
    pub fn open_interactive(path: &Path) -> Result<Self> {
        let backend = Backend::from_env()?;
        let tune =
            backend == Backend::Software && std::env::var("RVE_FAST_SEEK").as_deref() != Ok("0");
        Self::open_impl(path, backend, tune, 4)
    }

    pub fn open_with(path: &Path, backend: Backend) -> Result<Self> {
        Self::open_impl(path, backend, false, 4)
    }

    pub(crate) fn open_layer(path: &Path, lanes: usize) -> Result<Self> {
        Self::open_layer_with(path, lanes, Backend::from_env()?)
    }

    pub(crate) fn open_layer_with(path: &Path, lanes: usize, backend: Backend) -> Result<Self> {
        let cpus = std::thread::available_parallelism().map_or(4, usize::from);
        let mut d = Self::open_impl(
            path,
            backend,
            false,
            if cpus / lanes.max(1) < 2 {
                1
            } else {
                cpus.div_ceil(lanes.max(1)).min(6) as i32
            },
        )?;
        d.forward_window = 12;
        // SAFETY: open_impl returned an initialized codec owned by this decoder.
        d.skip_preroll = d.backend == Backend::Software
            && unsafe { (*d.codec).codec_id == AVCodecID::AV_CODEC_ID_H264 };
        Ok(d)
    }

    fn open_impl(path: &Path, backend: Backend, tune: bool, threads: i32) -> Result<Self> {
        let name = CString::new(path.canonicalize()?.as_os_str().as_encoded_bytes())?;
        let mut d = Self {
            forward_window: 0,
            skip_preroll: false,
            cancel: None,
            backend,
            mapped: null_mut(),
            chroma: Default::default(),
            format: null_mut(),
            codec: null_mut(),
            packet: null_mut(),
            frame: null_mut(),
            stream: -1,
            time_base: AVRational { num: 0, den: 1 },
            primed: None,
            next: Some(0),
            draining: false,
            info: Info {
                width: 0,
                height: 0,
                frames: 0,
                rate: [0, 1],
            },
        };
        // SAFETY: fields are initialized in order, with ownership transferred
        // to d immediately. The stream is borrowed from its open format context.
        unsafe {
            check(avformat_open_input(
                &mut d.format,
                name.as_ptr(),
                null(),
                null_mut(),
            ))?;
            check(avformat_find_stream_info(d.format, null_mut()))?;
            let mut decoder = null();
            d.stream = check(av_find_best_stream(
                d.format,
                AVMediaType::AVMEDIA_TYPE_VIDEO,
                -1,
                -1,
                &mut decoder,
                0,
            ))?;
            let s = *(*d.format).streams.add(d.stream as usize);
            d.time_base = (*s).time_base;
            let rate = (*s).avg_frame_rate;
            ensure!(
                rate.num > 0 && rate.den > 0 && d.time_base.num > 0 && d.time_base.den > 0,
                "Missing time base or frame rate"
            );
            ensure!(
                (*s).start_time == 0 && (1..=u32::MAX as i64).contains(&(*s).nb_frames),
                "Expected zero-based CFR video with frame count"
            );
            d.codec = avcodec_alloc_context3(decoder);
            ensure!(!d.codec.is_null(), "Cannot allocate decoder");
            check(avcodec_parameters_to_context(d.codec, (*s).codecpar))?;
            (*d.codec).thread_count = threads;
            if tune {
                let cpus = std::thread::available_parallelism().map_or(4, usize::from);
                let h264 = (*d.codec).codec_id == AVCodecID::AV_CODEC_ID_H264;
                (*d.codec).thread_count =
                    interactive_threads(cpus, (*d.codec).width, (*d.codec).height, h264);
                if h264 {
                    d.forward_window = 12;
                }
                eprintln!(
                    "Interactive decoder threads={} forward_window={}",
                    (*d.codec).thread_count,
                    d.forward_window
                );
            }
            if backend == Backend::VideoToolbox {
                check(av_hwdevice_ctx_create(
                    &mut (*d.codec).hw_device_ctx,
                    AVHWDeviceType::AV_HWDEVICE_TYPE_VIDEOTOOLBOX,
                    null(),
                    null_mut(),
                    0,
                ))?;
                (*d.codec).get_format = Some(choose_vt);
                (*d.codec).thread_count = 1;
                d.mapped = av_frame_alloc();
                ensure!(!d.mapped.is_null(), "Cannot allocate video mapping");
            }
            check(avcodec_open2(d.codec, decoder, null_mut()))?;
            let (w, h) = ((*d.codec).width, (*d.codec).height);
            ensure!(
                w > 0 && h > 0 && w % 2 == 0 && h % 2 == 0 && w <= 8192 && h <= 8192,
                "Expected even dimensions up to 8192"
            );
            d.info = Info {
                width: w as u32,
                height: h as u32,
                frames: (*s).nb_frames as u32,
                rate: [rate.num, rate.den],
            };
            d.packet = av_packet_alloc();
            d.frame = av_frame_alloc();
            ensure!(
                !d.packet.is_null() && !d.frame.is_null(),
                "Cannot allocate video buffers"
            );
        }
        Ok(d)
    }

    /// Borrow FFmpeg's current frame until the next request. On a miss or
    /// failed speculation the ordinary checked read remains authoritative.
    pub(crate) fn prime(&mut self, index: u32) {
        if self.backend == Backend::Software {
            self.prime_next(index);
        }
    }

    // The native timeline also speculates one frame. Only the requested
    // picture is retained for Metal, ahead frames stay owned by FFmpeg.
    pub(crate) fn prime_next(&mut self, index: u32) {
        // Only an explicit timeline rewind may prime a non-sequential frame.
        if (self.next == Some(index) || (index == 0 && self.next.is_some()))
            && index < self.info.frames
            && self.primed.is_none_or(|(target, _)| target != index)
        {
            self.primed = self.decode_to(index).ok().map(|pts| (index, pts));
        }
    }

    fn select_frame(&mut self, index: u32) -> Result<i64> {
        match self.primed {
            Some((target, pts)) if target == index => {
                self.primed = None;
                Ok(pts)
            }
            _ => self.decode_to(index),
        }
    }

    pub fn read(&mut self, index: u32) -> Result<Frame<'_>> {
        let pts = self.select_frame(index)?;
        // SAFETY: decode_to leaves the requested frame alive until the next
        // mutable decoder call. The returned slices borrow this decoder.
        unsafe {
            let f = &*self.frame;
            if self.backend == Backend::VideoToolbox {
                // Map only the requested frame, never the GOP preroll.
                // mapped holds the CVPixelBuffer lock until the next mutable call.
                check(av_hwframe_map(
                    self.mapped,
                    self.frame,
                    AV_HWFRAME_MAP_READ as i32,
                ))?;
                let map = &*self.mapped;
                ensure!(
                    map.format == AVPixelFormat::AV_PIX_FMT_NV12 as i32
                        && map.width == f.width
                        && map.height == f.height,
                    "Expected NV12 mapping, got format {}",
                    map.format
                );
                let w = self.info.width;
                let h = self.info.height;
                let rows = |i: usize, height: u32| -> Result<Plane<'_>> {
                    ensure!(
                        !map.data[i].is_null() && map.linesize[i] >= w as i32,
                        "Invalid NV12 stride"
                    );
                    let stride = map.linesize[i] as u32;
                    let len = stride as usize * (height - 1) as usize + w as usize;
                    Ok(Plane {
                        width: w,
                        height,
                        stride,
                        bytes: std::slice::from_raw_parts(map.data[i], len),
                    })
                };
                let y = rows(0, h)?;
                let uv = rows(1, h / 2)?;
                let [u, v] = &mut self.chroma;
                u.resize((w * h / 4) as usize, 0);
                v.resize(u.len(), 0);
                let half = (w / 2) as usize;
                for ((line, a), b) in uv
                    .bytes
                    .chunks(uv.stride as usize)
                    .zip(u.chunks_exact_mut(half))
                    .zip(v.chunks_exact_mut(half))
                {
                    for ((pair, x), z) in line[..w as usize].chunks_exact(2).zip(a).zip(b) {
                        *x = pair[0];
                        *z = pair[1];
                    }
                }
                let [u, v] = self.chroma.each_ref().map(|bytes| Plane {
                    bytes,
                    width: w / 2,
                    height: h / 2,
                    stride: w / 2,
                });
                return Ok(Frame {
                    pts,
                    planes: [y, u, v],
                });
            }
            ensure!(
                f.format == AVPixelFormat::AV_PIX_FMT_YUV420P as i32,
                "Expected software YUV420P"
            );
            let plane = |i: usize| -> Result<Plane<'_>> {
                let width = self.info.width >> usize::from(i != 0);
                let height = self.info.height >> usize::from(i != 0);
                ensure!(
                    !f.data[i].is_null() && f.linesize[i] >= width as i32,
                    "Invalid plane layout"
                );
                let stride = f.linesize[i] as u32;
                // FFmpeg owns these positive-stride decoded rows until the
                // next receive/free. No trailing padding required on last row.
                let len = stride as usize * (height as usize - 1) + width as usize;
                Ok(Plane {
                    bytes: std::slice::from_raw_parts(f.data[i], len),
                    stride,
                    width,
                    height,
                })
            };

            Ok(Frame {
                pts,
                planes: [plane(0)?, plane(1)?, plane(2)?],
            })
        }
    }

    pub fn read_surface(&mut self, index: u32) -> Result<crate::surface::PixelBuffer> {
        ensure!(
            self.backend == Backend::VideoToolbox,
            "Native surfaces require VideoToolbox"
        );
        self.select_frame(index)?;
        // SAFETY: AV_PIX_FMT_VIDEOTOOLBOX puts a CVPixelBufferRef in data[3].
        // Retain it before FFmpeg can unref the current frame.
        unsafe { crate::surface::PixelBuffer::retain((*self.frame).data[3].cast()) }
    }

    fn decode_to(&mut self, index: u32) -> Result<i64> {
        self.advance(index, false, || false)?
            .context("Unexpected decoder interruption")
    }

    /// Allow an idle decoder to yield between packets. Only resume the same
    /// target, with no intervening reads on this decoder.
    pub(crate) fn advance(
        &mut self,
        index: u32,
        continuing: bool,
        mut busy: impl FnMut() -> bool,
    ) -> Result<Option<i64>> {
        let primed = self.primed.take();
        ensure!(index < self.info.frames, "Frame {index} out of bounds");
        let [num, den] = self.info.rate;
        // SAFETY: self has exclusive access. Drain decoded frames before feeding
        // packets, unref each packet, and send EOF once to release delayed frames.
        unsafe {
            if !self.mapped.is_null() {
                av_frame_unref(self.mapped);
            }
            let target = av_rescale_q(
                index as i64,
                AVRational { num: den, den: num },
                self.time_base,
            );
            // On a playback correction, restarting an earlier GOP can cost
            // more than the time left until the next audio deadline. Continue
            // forward if the indexed keyframe predates our retained picture.
            // Bound sparse-index work to one second. Keep the ordinary seek
            // path for missing indexes, backward jumps and new keyframes.
            let forward = self.next.is_some_and(|next| {
                let Some(gap) = index.checked_sub(next) else {
                    return false;
                };
                if gap <= self.forward_window {
                    return true;
                }
                let Some((_, pts)) = primed else { return false };
                if gap > self.info.fps().ceil() as u32 {
                    return false;
                }
                // The video stream was selected at open. The index entry is
                // borrowed only until the next FFmpeg operation on this input.
                let stream = *(*self.format).streams.add(self.stream as usize);
                let key =
                    avformat_index_get_entry_from_timestamp(stream, target, AVSEEK_FLAG_BACKWARD);
                !key.is_null() && (*key).timestamp != AV_NOPTS_VALUE && (*key).timestamp <= pts
            });
            if !continuing && !forward {
                check(av_seek_frame(
                    self.format,
                    self.stream,
                    target,
                    AVSEEK_FLAG_BACKWARD,
                ))?;
                avcodec_flush_buffers(self.codec);
                self.draining = false;
            }
            self.next = None;
            loop {
                if busy() {
                    return Ok(None);
                }
                // A cancelled scrub leaves next unset so a later request reseeks.
                if self
                    .cancel
                    .as_ref()
                    .is_some_and(|c| c.load(Ordering::Relaxed))
                {
                    bail!("Superseded timeline preview");
                }
                let r = avcodec_receive_frame(self.codec, self.frame);
                if r == AVERROR(EAGAIN) {
                    ensure!(!self.draining, "Unexpected request for data after EOF");
                    let r = av_read_frame(self.format, self.packet);
                    if r == AVERROR_EOF {
                        check(avcodec_send_packet(self.codec, null()))?;
                        self.draining = true;
                    } else {
                        check(r)?;
                        let sent = if (*self.packet).stream_index == self.stream {
                            // Only disposable H.264 pictures strictly before the requested
                            // PTS may be skipped. Later packets can arrive out of order.
                            // Restore default decoding for the target and future pictures.
                            if self.skip_preroll {
                                let pts = (*self.packet).pts;
                                (*self.codec).skip_frame = if pts != AV_NOPTS_VALUE && pts < target
                                {
                                    AVDiscard::AVDISCARD_NONREF
                                } else {
                                    AVDiscard::AVDISCARD_DEFAULT
                                };
                            }
                            avcodec_send_packet(self.codec, self.packet)
                        } else {
                            0
                        };
                        av_packet_unref(self.packet);
                        check(sent)?;
                    }
                    continue;
                }
                check(r)?;
                let f = &*self.frame;
                let pts = f.best_effort_timestamp;
                ensure!(
                    pts != AV_NOPTS_VALUE && pts <= target,
                    "Frame {index} expected PTS {target}, got {pts}. Only CFR supported"
                );
                if pts < target {
                    continue;
                }
                ensure!(
                    f.width == self.info.width as i32 && f.height == self.info.height as i32,
                    "Expected fixed-size planar YUV420P 8-bit"
                );
                ensure!(
                    f.colorspace == AVColorSpace::AVCOL_SPC_BT709
                        && f.color_range == AVColorRange::AVCOL_RANGE_MPEG,
                    "Expected BT.709 limited-range input"
                );
                self.next = Some(index + 1);
                if self.backend == Backend::VideoToolbox {
                    ensure!(
                        f.format == AVPixelFormat::AV_PIX_FMT_VIDEOTOOLBOX as i32,
                        "Decoder did not produce a VideoToolbox frame"
                    );
                }
                return Ok(Some(pts));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "Requires VIDEO_SAMPLE"]
    fn lookahead_matches_sequential_reads_and_abandoned_targets() -> Result<()> {
        let source = std::env::var_os("VIDEO_SAMPLE").unwrap();
        let path = std::path::Path::new(&source);
        let mut fast = Decoder::open_layer(path, 8)?;
        let mut reference = Decoder::open(path)?;
        let end = fast.info.frames - 1;
        for index in [
            0, 1, 2, 10, 11, 13, 1, 2, 59, 96, 144, 170, 171, 171, end, 41, 42,
        ] {
            let actual = fast.read(index)?;
            let expected = reference.read(index)?;
            assert_eq!(actual.pts, expected.pts);
            for (x, y) in actual.planes.iter().zip(&expected.planes) {
                for (l, r) in x
                    .bytes
                    .chunks(x.stride as usize)
                    .zip(y.bytes.chunks(y.stride as usize))
                {
                    assert!(l[..x.width as usize] == r[..y.width as usize]);
                }
            }
            fast.prime(index + 1);
            assert_eq!(fast.primed.is_some(), index < end);
        }
        Ok(())
    }

    #[test]
    fn rotation_sizes_and_fractional_fps() {
        let i = Info {
            width: 1920,
            height: 1080,
            frames: 30,
            rate: [30000, 1001],
        };
        assert_eq!(i.size(1), [1080, 1920]);
        assert_eq!(i.size(2), [1920, 1080]);
        assert!((i.fps() - 29.97003).abs() < 0.00001);
    }

    #[test]
    fn original_threads_respect_codec_resolution_and_cpu_budget() {
        assert_eq!(interactive_threads(14, 1080, 1920, true), 12);
        assert_eq!(interactive_threads(8, 1920, 1080, true), 6);
        assert_eq!(interactive_threads(2, 1080, 1920, true), 4);
        assert_eq!(interactive_threads(24, 2160, 3840, true), 4);
        assert_eq!(interactive_threads(24, 1920, 1080, false), 4);
    }

    #[test]
    #[ignore = "set VIDEO_SAMPLE to the 3305-frame clip"]
    fn forward_and_distant_seeks_match_every_visible_byte() -> Result<()> {
        let path = std::env::var("VIDEO_SAMPLE")?;
        let path = Path::new(&path);
        let mut tuned = Decoder::open_impl(path, Backend::Software, true, 4)?;
        let mut reference = Decoder::open_with(path, Backend::Software)?;
        for i in [
            0, 3, 16, 30, 159, 168, 169, 180, 1985, 1986, 1988, 1985, 3300, 3304, 0, 3304,
        ] {
            let a = tuned.read(i)?;
            let b = reference.read(i)?;
            assert_eq!(a.pts, b.pts);
            for (u, v) in a.planes.iter().zip(&b.planes) {
                for (x, y) in u
                    .bytes
                    .chunks(u.stride as usize)
                    .zip(v.bytes.chunks(v.stride as usize))
                {
                    assert!(x[..u.width as usize] == y[..v.width as usize], "frame {i}");
                }
            }
        }
        Ok(())
    }

    #[test]
    #[ignore = "Requires VIDEO_SAMPLE with 3305 frames"]
    fn timeline_preroll_preserves_pixels_and_following_frames() -> Result<()> {
        let path = std::env::var_os("VIDEO_SAMPLE").unwrap();
        let path = Path::new(&path);
        for lanes in [2, 4, 8] {
            let mut fast = Decoder::open_layer(path, lanes)?;
            let mut reference = Decoder::open_with(path, Backend::Software)?;
            for i in [429, 430, 431, 433, 223, 224, 3005, 3006, 3304, 2, 0] {
                let a = fast.read(i)?;
                let b = reference.read(i)?;
                assert_eq!(a.pts, b.pts);
                for (u, v) in a.planes.iter().zip(&b.planes) {
                    for (x, y) in u
                        .bytes
                        .chunks(u.stride as usize)
                        .zip(v.bytes.chunks(v.stride as usize))
                    {
                        assert!(
                            x[..u.width as usize] == y[..v.width as usize],
                            "lane count {lanes} frame {i}"
                        );
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    fn invalid_input_returns_error() {
        assert!(Decoder::open(Path::new("Cargo.toml")).is_err());
    }
    #[test]
    #[ignore = "set VIDEO_SAMPLE to the 3305-frame clip"]
    fn eof_seek_and_invalid_index() -> Result<()> {
        let path = std::env::var("VIDEO_SAMPLE")?;
        let mut d = Decoder::open(Path::new(&path))?;
        assert_eq!(d.info().frames, 3305);
        assert!(d.read(3305).is_err());
        assert!(d.read(3303)?.pts < d.read(3304)?.pts);
        assert_eq!(d.read(0)?.pts, 0);
        let pts = d.read(1985)?.pts;
        assert_eq!(d.read(1985)?.pts, pts);
        Ok(())
    }
    #[test]
    #[ignore = "requires VideoToolbox and VIDEO_SAMPLE"]
    fn hardware_matches_cpu_after_seeks() -> Result<()> {
        let path = std::env::var("VIDEO_SAMPLE")?;
        let mut sw = Decoder::open_with(Path::new(&path), Backend::Software)?;
        let mut vt = Decoder::open_with(Path::new(&path), Backend::VideoToolbox)?;
        let n = sw.info().frames;
        for idx in [0, 1, 41, 1985 % n, 70, n - 1, 0] {
            let a = sw.read(idx)?;
            let b = vt.read(idx)?;
            assert_eq!(a.pts, b.pts);
            for (a, b) in a.planes.iter().zip(b.planes.iter()) {
                for (x, y) in a
                    .bytes
                    .chunks(a.stride as usize)
                    .zip(b.bytes.chunks(b.stride as usize))
                {
                    assert!(
                        x[..a.width as usize] == y[..b.width as usize],
                        "mismatch at frame {idx}"
                    );
                }
            }
        }
        Ok(())
    }
}
