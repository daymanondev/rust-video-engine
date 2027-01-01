//! FFmpeg audio decode and stereo conversion, confined to the loading thread.
use super::Stereo;
use crate::decode::check;
use anyhow::{Result, ensure};
use ffmpeg_sys_next::*;
use std::{
    ffi::CString,
    path::Path,
    ptr::{null, null_mut},
};

struct Input {
    format: *mut AVFormatContext,
    codec: *mut AVCodecContext,
    packet: *mut AVPacket,
    frame: *mut AVFrame,
    swr: *mut SwrContext,
}

impl Drop for Input {
    fn drop(&mut self) {
        // SAFETY: the pointers are null or owned, including on partial initialization.
        unsafe {
            swr_free(&mut self.swr);
            av_frame_free(&mut self.frame);
            av_packet_free(&mut self.packet);
            avcodec_free_context(&mut self.codec);
            avformat_close_input(&mut self.format);
        }
    }
}

impl Input {
    fn convert(&self, dst: &mut Vec<Stereo>, limit: usize, flush: bool) -> Result<usize> {
        // SAFETY: the resampler produces packed f32 stereo. The supplied
        // capacity is in stereo frames. The AVFrame lives through the call.
        unsafe {
            let f = &*self.frame;
            let (src, count) = if flush {
                (null(), 0)
            } else {
                (
                    f.extended_data.cast::<*const u8>().cast_const(),
                    f.nb_samples,
                )
            };
            let n = check(swr_get_out_samples(self.swr, count))?
                .min(65536)
                .min((limit - dst.len()) as i32);
            if n == 0 {
                return Ok(0);
            }
            let start = dst.len();
            dst.resize(start + n as usize, [0.; 2]);
            let data = dst[start..].as_mut_ptr().cast::<u8>();
            let wrote = check(swr_convert(self.swr, &data, n, src, count))? as usize;
            dst.truncate(start + wrote);
            Ok(wrote)
        }
    }
}

/// Decode the best audio stream. No audio stream is a valid silent input.
pub(super) fn load(path: &Path, rate: u32, limit: usize) -> Result<Vec<Stereo>> {
    ensure!((8000..=192000).contains(&rate) && limit <= super::MAX_FRAMES);
    let path = CString::new(path.canonicalize()?.as_os_str().as_encoded_bytes())?;
    let mut a = Input {
        format: null_mut(),
        codec: null_mut(),
        packet: null_mut(),
        frame: null_mut(),
        swr: null_mut(),
    };
    let mut pcm = Vec::new();
    // SAFETY: every FFmpeg allocation belongs to a. AVStream and decoder
    // descriptors are borrowed. Frames are drained before sending more input.
    unsafe {
        check(avformat_open_input(
            &mut a.format,
            path.as_ptr(),
            null(),
            null_mut(),
        ))?;
        check(avformat_find_stream_info(a.format, null_mut()))?;
        let mut codec = null();
        let stream = av_find_best_stream(
            a.format,
            AVMediaType::AVMEDIA_TYPE_AUDIO,
            -1,
            -1,
            &mut codec,
            0,
        );
        if stream == AVERROR_STREAM_NOT_FOUND {
            return Ok(pcm);
        }
        check(stream)?;
        let st = *(*a.format).streams.add(stream as usize);
        let tb = (*st).time_base;
        ensure!(tb.num > 0 && tb.den > 0, "Invalid audio time base");
        a.codec = avcodec_alloc_context3(codec);
        a.frame = av_frame_alloc();
        a.packet = av_packet_alloc();
        ensure!(
            !a.codec.is_null() && !a.frame.is_null() && !a.packet.is_null(),
            "Audio allocation failed"
        );
        check(avcodec_parameters_to_context(a.codec, (*st).codecpar))?;
        (*a.codec).pkt_timebase = tb;
        check(avcodec_open2(a.codec, codec, null_mut()))?;
        let mut draining = false;
        let mut trim = 0usize;
        let mut layout: AVChannelLayout = std::mem::zeroed();
        av_channel_layout_default(&mut layout, 2);
        let mut input_rate = 0;
        let mut channels = 0;
        let mut format = AVSampleFormat::AV_SAMPLE_FMT_NONE;
        let mut expected = 0i64;
        while pcm.len() < limit {
            let status = avcodec_receive_frame(a.codec, a.frame);
            if status == AVERROR_EOF {
                break;
            }
            if status == AVERROR(EAGAIN) {
                ensure!(!draining, "Unexpected audio request after EOF");
                let read = av_read_frame(a.format, a.packet);
                if read == AVERROR_EOF {
                    check(avcodec_send_packet(a.codec, null()))?;
                    draining = true;
                } else {
                    check(read)?;
                    let sent = if (*a.packet).stream_index == stream {
                        avcodec_send_packet(a.codec, a.packet)
                    } else {
                        0
                    };
                    av_packet_unref(a.packet);
                    check(sent)?;
                }
                continue;
            }
            check(status)?;
            let f = &*a.frame;
            ensure!(
                f.sample_rate > 0
                    && f.nb_samples > 0
                    && !f.extended_data.is_null()
                    && av_channel_layout_check(&f.ch_layout) != 0,
                "Invalid audio frame"
            );
            if a.swr.is_null() {
                input_rate = f.sample_rate;
                channels = f.ch_layout.nb_channels;
                format = (*a.codec).sample_fmt;
                check(swr_alloc_set_opts2(
                    &mut a.swr,
                    &layout,
                    AVSampleFormat::AV_SAMPLE_FMT_FLT,
                    rate as i32,
                    &f.ch_layout,
                    format,
                    input_rate,
                    0,
                    null_mut(),
                ))?;
                check(swr_init(a.swr))?;
                let first = if f.best_effort_timestamp == AV_NOPTS_VALUE {
                    0
                } else {
                    f.best_effort_timestamp
                };
                let offset = av_rescale_q(
                    first,
                    tb,
                    AVRational {
                        num: 1,
                        den: rate as i32,
                    },
                );
                ensure!(
                    offset.unsigned_abs() <= super::MAX_FRAMES as u64,
                    "Unsupported audio start time"
                );
                pcm.resize((offset.max(0) as usize).min(limit), [0.; 2]);
                trim = (-offset).max(0) as usize;
                expected = av_rescale_q(
                    first,
                    tb,
                    AVRational {
                        num: 1,
                        den: input_rate,
                    },
                );
            }
            ensure!(
                f.sample_rate == input_rate
                    && f.ch_layout.nb_channels == channels
                    && f.format == format as i32,
                "Audio format changed midstream"
            );
            if f.best_effort_timestamp != AV_NOPTS_VALUE {
                let pts = av_rescale_q(
                    f.best_effort_timestamp,
                    tb,
                    AVRational {
                        num: 1,
                        den: input_rate,
                    },
                );
                // Allow time-base rounding and small encoder clock jitter.
                ensure!(
                    pts.abs_diff(expected) <= (input_rate / 100) as u64,
                    "Audio timestamp discontinuity over 10 ms"
                );
            }
            expected = expected.saturating_add(i64::from(f.nb_samples));
            a.convert(&mut pcm, limit, false)?;
            if trim > 0 {
                let cut = trim.min(pcm.len());
                pcm.drain(..cut);
                trim -= cut;
            }
        }
        if !a.swr.is_null() {
            while a.convert(&mut pcm, limit, true)? > 0 {}
        }
        if trim > 0 {
            pcm.drain(..trim.min(pcm.len()));
        }
    }
    ensure!(
        pcm.iter().flatten().all(|v| v.is_finite()),
        "Non-finite audio samples"
    );
    Ok(pcm)
}
