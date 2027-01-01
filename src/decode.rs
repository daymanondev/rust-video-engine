//! The only unsafe boundary. Own one demuxer and decoder on a single thread.
//! Pixels borrowed by a Frame cannot outlive the next decoder operation.
use anyhow::{Result, bail, ensure};
use ffmpeg_sys_next::*;
use std::{
    ffi::{CStr, CString},
    path::Path,
    ptr::{null, null_mut},
};

#[derive(Clone, Copy, Debug)]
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

pub struct Decoder {
    format: *mut AVFormatContext,
    codec: *mut AVCodecContext,
    packet: *mut AVPacket,
    frame: *mut AVFrame,
    stream: i32,
    time_base: AVRational,
    next: Option<u32>,
    draining: bool,
    info: Info,
}

fn check(code: i32) -> Result<i32> {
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
        let name = CString::new(path.canonicalize()?.as_os_str().as_encoded_bytes())?;
        let mut d = Self {
            format: null_mut(),
            codec: null_mut(),
            packet: null_mut(),
            frame: null_mut(),
            stream: -1,
            time_base: AVRational { num: 0, den: 1 },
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
            (*d.codec).thread_count = 4;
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

    pub fn read(&mut self, index: u32) -> Result<Frame<'_>> {
        ensure!(index < self.info.frames, "Frame {index} out of bounds");
        let [num, den] = self.info.rate;
        // SAFETY: self has exclusive access. Drain decoded frames before feeding
        // packets, unref each packet, and send EOF once to release delayed frames.
        unsafe {
            let target = av_rescale_q(
                index as i64,
                AVRational { num: den, den: num },
                self.time_base,
            );
            if self.next != Some(index) {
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
                    f.format == AVPixelFormat::AV_PIX_FMT_YUV420P as i32
                        && f.width == self.info.width as i32
                        && f.height == self.info.height as i32,
                    "Expected fixed-size planar YUV420P 8-bit"
                );
                ensure!(
                    f.colorspace == AVColorSpace::AVCOL_SPC_BT709
                        && f.color_range == AVColorRange::AVCOL_RANGE_MPEG,
                    "Expected BT.709 limited-range input"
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
                self.next = Some(index + 1);
                return Ok(Frame {
                    pts,
                    planes: [plane(0)?, plane(1)?, plane(2)?],
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
}
