//! FFmpeg boundary. Own one demuxer and decoder on a single thread.
//! Pixels borrowed by a Frame cannot outlive the next decoder operation.
use anyhow::{Context, Result, bail, ensure};
use ffmpeg_sys_next::*;
use std::{
    collections::HashMap,
    ffi::{CStr, CString},
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, UNIX_EPOCH},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ColorMatrix {
    #[default]
    Bt709,
    Bt601,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Info {
    /// Upright display width after applying container `rotation`.
    pub width: u32,
    /// Upright display height after applying container `rotation`.
    pub height: u32,
    pub frames: u32,
    pub rate: [i32; 2],
    /// Intrinsic clockwise quarter-turns (0..=3) from container display matrix.
    pub rotation: u8,
    /// True for JPEG/PC full-range YUV (0..=255), false for MPEG/TV limited range.
    pub full_range: bool,
    /// YCbCr-to-RGB matrix coefficients.
    pub matrix: ColorMatrix,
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
    pub fn coded_size(self) -> [u32; 2] {
        if self.rotation.is_multiple_of(2) {
            [self.width, self.height]
        } else {
            [self.height, self.width]
        }
    }
    pub fn total_turn(self, turn: u32) -> u32 {
        (u32::from(self.rotation) + turn) % 4
    }
    pub fn shader_flags(self, turn: u32) -> u32 {
        self.total_turn(turn)
            | (u32::from(self.full_range) << 2)
            | (u32::from(self.matrix == ColorMatrix::Bt601) << 3)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoCodec {
    H264,
    Hevc,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamCopyInfo {
    pub info: Info,
    pub codec: VideoCodec,
    pub zero_start: bool,
    pub has_extradata: bool,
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
// increase to the measured 1080p H.264/HEVC case and reserve two logical CPUs.
fn interactive_threads(cpus: usize, width: i32, height: i32, fast_nal: bool) -> i32 {
    if !fast_nal || width <= 0 || height <= 0 || i64::from(width) * i64::from(height) > 1920 * 1080
    {
        return 4;
    }
    cpus.saturating_sub(2).clamp(4, 12) as i32
}

#[derive(Clone, Hash, PartialEq, Eq)]
struct PtsCacheKey {
    path: PathBuf,
    len: u64,
    modified_ns: u128,
    stream: i32,
}

#[derive(Debug)]
struct PtsIndex {
    frames: u32,
    rate: [i32; 2],
    time_base: AVRational,
    uniform: bool,
    strictly_monotonic: bool,
    first_pts: i64,
    packet_pts: Vec<i64>,
    keyframes: Vec<(i64, i64)>,
}

impl PtsIndex {
    fn map_frame(&self, index: u32) -> (usize, i64) {
        if self.uniform {
            let idx = (index as usize).min(self.packet_pts.len() - 1);
            return (idx, self.packet_pts[idx]);
        }
        // SAFETY: av_rescale_q is pure integer math with validated positive rate/time_base.
        let virtual_ts = self.first_pts.saturating_add(unsafe {
            av_rescale_q(
                i64::from(index),
                AVRational {
                    num: self.rate[1],
                    den: self.rate[0],
                },
                self.time_base,
            )
        });
        let idx = self
            .packet_pts
            .partition_point(|&p| p <= virtual_ts)
            .saturating_sub(1);
        (idx, self.packet_pts[idx])
    }

    fn seek_ts_for(&self, target_pts: i64) -> i64 {
        let pos = self
            .keyframes
            .partition_point(|&(min_pts, _)| min_pts <= target_pts)
            .saturating_sub(1);
        self.keyframes[pos].1
    }
}

fn pts_cache() -> &'static Mutex<HashMap<PtsCacheKey, Arc<PtsIndex>>> {
    static CACHE: OnceLock<Mutex<HashMap<PtsCacheKey, Arc<PtsIndex>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn pts_cache_key(canonical: &Path, stream: i32) -> Result<PtsCacheKey> {
    let meta = canonical.metadata()?;
    let modified_ns = meta
        .modified()?
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_nanos();
    Ok(PtsCacheKey {
        path: canonical.to_path_buf(),
        len: meta.len(),
        modified_ns,
        stream,
    })
}

fn parse_display_matrix(par: *const AVCodecParameters) -> Result<u8> {
    // SAFETY: par is a valid stream codecpar borrowed from an open AVFormatContext.
    unsafe {
        let sd = av_packet_side_data_get(
            (*par).coded_side_data,
            (*par).nb_coded_side_data,
            AVPacketSideDataType::AV_PKT_DATA_DISPLAYMATRIX,
        );
        if sd.is_null() {
            return Ok(0);
        }
        ensure!(
            !(*sd).data.is_null() && (*sd).size >= 9 * std::mem::size_of::<i32>(),
            "Invalid display matrix side data"
        );
        let m: [i32; 9] = std::ptr::read_unaligned((*sd).data.cast::<[i32; 9]>());
        let det = i64::from(m[0]) * i64::from(m[4]) - i64::from(m[1]) * i64::from(m[3]);
        ensure!(
            det > 0,
            "Mirrored or singular display matrix is not supported"
        );
        let ccw = av_display_rotation_get(m.as_ptr());
        let cw = -ccw;
        let rounded = cw.round();
        ensure!(
            ccw.is_finite() && (cw - rounded).abs() <= 1.0 && (rounded as i32).rem_euclid(90) == 0,
            "Unsupported non-orthogonal display rotation"
        );
        Ok((rounded as i32).div_euclid(90).rem_euclid(4) as u8)
    }
}

fn check_sdr_format(
    par: *const AVCodecParameters,
    codec_pix_fmt: AVPixelFormat,
) -> Result<(bool, ColorMatrix)> {
    // SAFETY: par is valid and codec_pix_fmt comes from avcodec_parameters_to_context.
    unsafe {
        let desc = av_pix_fmt_desc_get(codec_pix_fmt);
        let depth = if desc.is_null() {
            0
        } else {
            (*desc).comp[0].depth
        };
        let hdr_trc = matches!(
            (*par).color_trc,
            AVColorTransferCharacteristic::AVCOL_TRC_SMPTE2084
                | AVColorTransferCharacteristic::AVCOL_TRC_ARIB_STD_B67
                | AVColorTransferCharacteristic::AVCOL_TRC_BT2020_10
                | AVColorTransferCharacteristic::AVCOL_TRC_BT2020_12
        );
        let hdr_space = matches!(
            (*par).color_space,
            AVColorSpace::AVCOL_SPC_BT2020_NCL
                | AVColorSpace::AVCOL_SPC_BT2020_CL
                | AVColorSpace::AVCOL_SPC_ICTCP
        );
        ensure!(
            depth <= 8
                && (*par).bits_per_raw_sample <= 8
                && !hdr_trc
                && (*par).color_primaries != AVColorPrimaries::AVCOL_PRI_BT2020
                && !hdr_space,
            "10-bit or HDR video is not supported yet (8-bit SDR required; convert to 8-bit BT.709 SDR first)"
        );
        ensure!(
            matches!(
                codec_pix_fmt,
                AVPixelFormat::AV_PIX_FMT_YUV420P | AVPixelFormat::AV_PIX_FMT_YUVJ420P
            ),
            "Expected 8-bit 4:2:0 SDR video"
        );
        let full_range = (*par).color_range == AVColorRange::AVCOL_RANGE_JPEG
            || codec_pix_fmt == AVPixelFormat::AV_PIX_FMT_YUVJ420P;
        let matrix = match (*par).color_space {
            AVColorSpace::AVCOL_SPC_BT709 | AVColorSpace::AVCOL_SPC_UNSPECIFIED => {
                ColorMatrix::Bt709
            }
            AVColorSpace::AVCOL_SPC_BT470BG
            | AVColorSpace::AVCOL_SPC_SMPTE170M
            | AVColorSpace::AVCOL_SPC_SMPTE240M => ColorMatrix::Bt601,
            _ => bail!("Unsupported video color space (expected BT.709 or BT.601 SDR)"),
        };
        Ok((full_range, matrix))
    }
}

fn rational_fps(r: AVRational) -> Option<f64> {
    (r.num > 0 && r.den > 0).then(|| r.num as f64 / r.den as f64)
}

fn is_strict_zero_cfr(s: *mut AVStream, time_base: AVRational) -> Option<(u32, [i32; 2])> {
    // SAFETY: s is a valid AVStream owned by an open AVFormatContext.
    unsafe {
        if (*s).start_time != 0 || !(1..=u32::MAX as i64).contains(&(*s).nb_frames) {
            return None;
        }
        let avg = (*s).avg_frame_rate;
        if avg.num <= 0 || avg.den <= 0 {
            return None;
        }
        let rf = (*s).r_frame_rate;
        if rf.num > 0
            && rf.den > 0
            && i64::from(avg.num) * i64::from(rf.den) != i64::from(rf.num) * i64::from(avg.den)
        {
            return None;
        }
        let count = avformat_index_get_entries_count(s);
        if count != (*s).nb_frames as i32 {
            return None;
        }
        let first = avformat_index_get_entry(s, 0);
        if first.is_null() || (*first).timestamp == AV_NOPTS_VALUE {
            return None;
        }
        let base_ts = (*first).timestamp;
        let step_q = AVRational {
            num: avg.den,
            den: avg.num,
        };
        for i in 0..count {
            let entry = avformat_index_get_entry(s, i);
            if entry.is_null() || (*entry).timestamp == AV_NOPTS_VALUE {
                return None;
            }
            let expected = av_rescale_q(i64::from(i), step_q, time_base);
            if (*entry).timestamp.saturating_sub(base_ts) != expected {
                return None;
            }
        }
        Some(((*s).nb_frames as u32, [avg.num, avg.den]))
    }
}

fn pick_nominal_rate(avg: AVRational, rf: AVRational, step_tb: i64, tb: AVRational) -> [i32; 2] {
    if let Some(fps) = rational_fps(rf)
        && (1.0..=120.0).contains(&fps)
    {
        return [rf.num, rf.den];
    }
    if let Some(fps) = rational_fps(avg)
        && (1.0..=240.0).contains(&fps)
    {
        return [avg.num, avg.den];
    }
    if step_tb > 0 && tb.den > 0 && tb.num > 0 {
        let num = i64::from(tb.den);
        let den = i64::from(tb.num).saturating_mul(step_tb);
        if num > 0 && den > 0 && num <= i32::MAX as i64 && den <= i32::MAX as i64 {
            let fps = num as f64 / den as f64;
            if (1.0..=240.0).contains(&fps) {
                return [num as i32, den as i32];
            }
        }
    }
    [30, 1]
}

fn build_pts_index(
    format: *mut AVFormatContext,
    stream_idx: i32,
    s: *mut AVStream,
    time_base: AVRational,
) -> Result<Arc<PtsIndex>> {
    struct RawPkt {
        pts: i64,
        dts: i64,
        duration: i64,
        is_key: bool,
    }
    let mut raw = Vec::<RawPkt>::new();
    // SAFETY: format is open with non-selected streams discarded. Packet is allocated
    // and freed cleanly within this scope before returning.
    unsafe {
        let mut pkt = av_packet_alloc();
        ensure!(!pkt.is_null(), "Cannot allocate packet for index scan");
        let scan_res = (|| -> Result<()> {
            loop {
                let r = av_read_frame(format, pkt);
                if r == AVERROR_EOF {
                    break;
                }
                check(r)?;
                if (*pkt).stream_index == stream_idx {
                    let pts = if (*pkt).pts != AV_NOPTS_VALUE {
                        (*pkt).pts
                    } else {
                        (*pkt).dts
                    };
                    if pts != AV_NOPTS_VALUE {
                        raw.push(RawPkt {
                            pts,
                            dts: (*pkt).dts,
                            duration: (*pkt).duration.max(0),
                            is_key: ((*pkt).flags & AV_PKT_FLAG_KEY) != 0,
                        });
                    }
                }
                av_packet_unref(pkt);
            }
            Ok(())
        })();
        av_packet_free(&mut pkt);
        scan_res?;
        ensure!(
            !raw.is_empty(),
            "Video stream contains no timestamped frames"
        );

        let mut suffix_min = vec![i64::MAX; raw.len()];
        let mut cur_min = i64::MAX;
        for i in (0..raw.len()).rev() {
            cur_min = cur_min.min(raw[i].pts);
            suffix_min[i] = cur_min;
        }
        let mut keyframes: Vec<(i64, i64)> = Vec::new();
        for (i, p) in raw.iter().enumerate() {
            if i == 0 || p.is_key {
                let seek_ts = if p.dts != AV_NOPTS_VALUE {
                    p.pts.min(p.dts)
                } else {
                    p.pts
                };
                if let Some(last) = keyframes.last_mut()
                    && last.0 == suffix_min[i]
                {
                    last.1 = seek_ts;
                } else {
                    keyframes.push((suffix_min[i], seek_ts));
                }
            }
        }
        let earliest_seek = keyframes[0].1;
        let _ = av_seek_frame(format, stream_idx, earliest_seek, AVSEEK_FLAG_BACKWARD);

        let mut sorted: Vec<(i64, i64)> = raw.iter().map(|p| (p.pts, p.duration)).collect();
        sorted.sort_by_key(|&(pts, _)| pts);

        let mut strictly_monotonic = true;
        let mut packet_pts = Vec::with_capacity(sorted.len());
        let mut last_dur = 0i64;
        for (pts, dur) in sorted {
            if let Some(&prev) = packet_pts.last()
                && pts == prev
            {
                strictly_monotonic = false;
                last_dur = last_dur.max(dur);
                continue;
            }
            packet_pts.push(pts);
            last_dur = dur;
        }

        let first_pts = packet_pts[0];
        let last_pts = *packet_pts.last().unwrap();
        let deltas: Vec<i64> = packet_pts
            .windows(2)
            .map(|w| w[1].saturating_sub(w[0]))
            .collect();
        let uniform = if !deltas.is_empty() {
            let ref_step = deltas[0];
            ref_step > 0 && deltas.iter().all(|&d| d.abs_diff(ref_step) <= 1)
        } else {
            true
        };
        let step_tb = deltas.first().copied().unwrap_or(last_dur);
        let avg = (*s).avg_frame_rate;
        let rf = (*s).r_frame_rate;
        let (frames, rate) = if uniform {
            let rate = if let Some(fps) = rational_fps(avg)
                && (1.0..=240.0).contains(&fps)
            {
                [avg.num, avg.den]
            } else {
                pick_nominal_rate(avg, rf, step_tb, time_base)
            };
            let frames = packet_pts.len().min(u32::MAX as usize) as u32;
            (frames, rate)
        } else {
            let rate = pick_nominal_rate(avg, rf, step_tb, time_base);
            let tail_dur = if last_dur > 0 {
                last_dur
            } else {
                av_rescale_q(
                    1,
                    AVRational {
                        num: rate[1],
                        den: rate[0],
                    },
                    time_base,
                )
                .max(1)
            };
            let span_tb = last_pts.saturating_sub(first_pts).saturating_add(tail_dur);
            let frames = av_rescale_rnd(
                span_tb,
                i64::from(time_base.num) * i64::from(rate[0]),
                i64::from(time_base.den) * i64::from(rate[1]),
                AVRounding::AV_ROUND_NEAR_INF,
            )
            .clamp(1, i64::from(u32::MAX)) as u32;
            (frames, rate)
        };

        Ok(Arc::new(PtsIndex {
            frames,
            rate,
            time_base,
            uniform,
            strictly_monotonic,
            first_pts,
            packet_pts,
            keyframes,
        }))
    }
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
    pts_index: Option<Arc<PtsIndex>>,
    current_pkt: Option<(usize, i64)>,
    current_cfr: Option<(u32, i64)>,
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
    pub fn is_zero_based_cfr(path: &Path) -> bool {
        let Ok(canonical) = path.canonicalize() else {
            return false;
        };
        let Ok(name) = CString::new(canonical.as_os_str().as_encoded_bytes()) else {
            return false;
        };
        let mut format: *mut AVFormatContext = null_mut();
        // SAFETY: format is closed cleanly before returning on every branch.
        unsafe {
            if avformat_open_input(&mut format, name.as_ptr(), null(), null_mut()) < 0 {
                return false;
            }
            let ok = if avformat_find_stream_info(format, null_mut()) >= 0 {
                let mut dec = null();
                let stream = av_find_best_stream(
                    format,
                    AVMediaType::AVMEDIA_TYPE_VIDEO,
                    -1,
                    -1,
                    &mut dec,
                    0,
                );
                if stream >= 0 {
                    let s = *(*format).streams.add(stream as usize);
                    is_strict_zero_cfr(s, (*s).time_base).is_some()
                } else {
                    false
                }
            } else {
                false
            };
            avformat_close_input(&mut format);
            ok
        }
    }
    pub fn probe_streamcopy(path: &Path) -> Result<StreamCopyInfo> {
        let dec = Self::open_with(path, Backend::Software)?;
        let info = dec.info();
        // SAFETY: dec owns an open format/codec/stream context.
        unsafe {
            let s = *(*dec.format).streams.add(dec.stream as usize);
            let par = (*s).codecpar;
            let codec = match (*par).codec_id {
                AVCodecID::AV_CODEC_ID_H264 => VideoCodec::H264,
                AVCodecID::AV_CODEC_ID_HEVC => VideoCodec::Hevc,
                _ => VideoCodec::Other,
            };
            let first_pts = match &dec.pts_index {
                Some(idx) => idx.first_pts,
                None => 0,
            };
            let zero_start = (*s).start_time == 0 && first_pts == 0;
            let has_extradata = (*par).extradata_size > 0;
            Ok(StreamCopyInfo {
                info,
                codec,
                zero_start,
                has_extradata,
            })
        }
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
        let fast_nal = unsafe {
            matches!(
                (*d.codec).codec_id,
                AVCodecID::AV_CODEC_ID_H264 | AVCodecID::AV_CODEC_ID_HEVC
            )
        };
        let monotonic = d.pts_index.as_ref().is_none_or(|p| p.strictly_monotonic);
        d.skip_preroll = d.backend == Backend::Software && fast_nal && monotonic;
        Ok(d)
    }

    fn open_impl(path: &Path, backend: Backend, tune: bool, threads: i32) -> Result<Self> {
        let canonical = path.canonicalize()?;
        let name = CString::new(canonical.as_os_str().as_encoded_bytes())?;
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
            pts_index: None,
            current_pkt: None,
            current_cfr: None,
            primed: None,
            next: Some(0),
            draining: false,
            info: Info {
                width: 0,
                height: 0,
                frames: 0,
                rate: [0, 1],
                rotation: 0,
                full_range: false,
                matrix: ColorMatrix::Bt709,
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
            for i in 0..(*d.format).nb_streams {
                if i as i32 != d.stream {
                    let other = *(*d.format).streams.add(i as usize);
                    (*other).discard = AVDiscard::AVDISCARD_ALL;
                }
            }
            let s = *(*d.format).streams.add(d.stream as usize);
            let par = (*s).codecpar;
            d.time_base = (*s).time_base;
            ensure!(
                d.time_base.num > 0 && d.time_base.den > 0,
                "Missing video time base"
            );
            let rotation = parse_display_matrix(par)?;
            d.codec = avcodec_alloc_context3(decoder);
            ensure!(!d.codec.is_null(), "Cannot allocate decoder");
            check(avcodec_parameters_to_context(d.codec, par))?;
            let (full_range, matrix) = check_sdr_format(par, (*d.codec).pix_fmt)?;

            let (frames, rate) = if let Some(cfr) = is_strict_zero_cfr(s, d.time_base) {
                cfr
            } else {
                let key = pts_cache_key(&canonical, d.stream)?;
                let cached = pts_cache().lock().ok().and_then(|m| m.get(&key).cloned());
                let idx = match cached {
                    Some(idx) => idx,
                    None => {
                        let built = build_pts_index(d.format, d.stream, s, d.time_base)?;
                        if let Ok(mut map) = pts_cache().lock() {
                            if map.len() >= 64 {
                                map.clear();
                            }
                            map.insert(key, built.clone());
                        }
                        built
                    }
                };
                let summary = (idx.frames, idx.rate);
                d.pts_index = Some(idx);
                summary
            };

            (*d.codec).thread_count = threads;
            if tune {
                let cpus = std::thread::available_parallelism().map_or(4, usize::from);
                let fast_nal = matches!(
                    (*d.codec).codec_id,
                    AVCodecID::AV_CODEC_ID_H264 | AVCodecID::AV_CODEC_ID_HEVC
                );
                (*d.codec).thread_count =
                    interactive_threads(cpus, (*d.codec).width, (*d.codec).height, fast_nal);
                if fast_nal {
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
            let (display_w, display_h) = if rotation.is_multiple_of(2) {
                (w as u32, h as u32)
            } else {
                (h as u32, w as u32)
            };
            d.info = Info {
                width: display_w,
                height: display_h,
                frames,
                rate,
                rotation,
                full_range,
                matrix,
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
                let [w, h] = self.info.coded_size();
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
                f.format == AVPixelFormat::AV_PIX_FMT_YUV420P as i32
                    || f.format == AVPixelFormat::AV_PIX_FMT_YUVJ420P as i32,
                "Expected software 8-bit 4:2:0 YUV"
            );
            let [cw, ch] = self.info.coded_size();
            let plane = |i: usize| -> Result<Plane<'_>> {
                let width = cw >> usize::from(i != 0);
                let height = ch >> usize::from(i != 0);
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
        let [cw, ch] = self.info.coded_size();
        let indexed = self.pts_index.as_ref().map(|idx| idx.map_frame(index));
        // SAFETY: self has exclusive access. Drain decoded frames before feeding
        // packets, unref each packet, and send EOF once to release delayed frames.
        unsafe {
            if !self.mapped.is_null() {
                av_frame_unref(self.mapped);
            }
            if !continuing {
                if let Some((target_pkt, target_pts)) = indexed {
                    if self.current_pkt == Some((target_pkt, target_pts)) {
                        self.next = Some(index + 1);
                        return Ok(Some(target_pts));
                    }
                } else if let Some((cur_idx, cur_pts)) = self.current_cfr
                    && cur_idx == index
                {
                    self.next = Some(index + 1);
                    return Ok(Some(cur_pts));
                }
            }
            let target = match indexed {
                Some((_, target_pts)) => target_pts,
                None => av_rescale_q(
                    index as i64,
                    AVRational { num: den, den: num },
                    self.time_base,
                ),
            };
            // On a playback correction, restarting an earlier GOP can cost
            // more than the time left until the next audio deadline. Continue
            // forward if the indexed keyframe predates our retained picture.
            // Bound sparse-index work to one second. Keep the ordinary seek
            // path for missing indexes, backward jumps and new keyframes.
            let forward = if let Some((target_pkt, _)) = indexed {
                self.current_pkt.is_some_and(|(cur_pkt, _)| {
                    target_pkt > cur_pkt
                        && target_pkt - (cur_pkt + 1) <= self.forward_window as usize
                })
            } else {
                self.next.is_some_and(|next| {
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
                    let key = avformat_index_get_entry_from_timestamp(
                        stream,
                        target,
                        AVSEEK_FLAG_BACKWARD,
                    );
                    !key.is_null() && (*key).timestamp != AV_NOPTS_VALUE && (*key).timestamp <= pts
                })
            };
            if !continuing && !forward {
                let seek_ts = match &self.pts_index {
                    Some(idx) => idx.seek_ts_for(target),
                    None => target,
                };
                check(av_seek_frame(
                    self.format,
                    self.stream,
                    seek_ts,
                    AVSEEK_FLAG_BACKWARD,
                ))?;
                avcodec_flush_buffers(self.codec);
                self.draining = false;
                self.current_pkt = None;
                self.current_cfr = None;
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
                            // Only disposable H.264/HEVC pictures strictly before the requested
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
                    "Frame {index} expected PTS {target}, got {pts}"
                );
                if pts < target {
                    continue;
                }
                ensure!(
                    f.width == cw as i32 && f.height == ch as i32,
                    "Expected fixed-size 8-bit 4:2:0 SDR video"
                );
                ensure!(
                    !matches!(
                        f.colorspace,
                        AVColorSpace::AVCOL_SPC_RGB
                            | AVColorSpace::AVCOL_SPC_BT2020_NCL
                            | AVColorSpace::AVCOL_SPC_BT2020_CL
                            | AVColorSpace::AVCOL_SPC_ICTCP
                    ),
                    "10-bit or HDR video is not supported yet (8-bit SDR required; convert to 8-bit BT.709 SDR first)"
                );
                if let Some((target_pkt, _)) = indexed {
                    self.current_pkt = Some((target_pkt, pts));
                } else {
                    self.current_cfr = Some((index, pts));
                }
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
            rotation: 0,
            full_range: false,
            matrix: ColorMatrix::Bt709,
        };
        assert_eq!(i.size(1), [1080, 1920]);
        assert_eq!(i.size(2), [1920, 1080]);
        assert!((i.fps() - 29.97003).abs() < 0.00001);
        let rot = Info {
            width: 1080,
            height: 1920,
            rotation: 1,
            full_range: true,
            matrix: ColorMatrix::Bt601,
            ..i
        };
        assert_eq!(rot.coded_size(), [1920, 1080]);
        assert_eq!(rot.size(0), [1080, 1920]);
        assert_eq!(rot.size(1), [1920, 1080]);
        assert_eq!(rot.total_turn(3), 0);
        assert_eq!(rot.shader_flags(0), 1 | 4 | 8);
        assert_eq!(rot.shader_flags(3), 4 | 8);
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
