//! FFmpeg audio decode and stereo conversion, confined to the calling thread.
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
    fn convert(&self, dst: &mut Vec<Stereo>, flush: bool) -> Result<usize> {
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
            dst.clear();
            let n = check(swr_get_out_samples(self.swr, count))?.min(65536);
            if n == 0 {
                return Ok(0);
            }
            dst.resize(n as usize, [0.; 2]);
            let data = dst.as_mut_ptr().cast::<u8>();
            let wrote = check(swr_convert(self.swr, &data, n, src, count))? as usize;
            dst.truncate(wrote);
            Ok(wrote)
        }
    }
}

/// Decode the best audio stream. No audio stream is a valid silent input.
pub(super) fn load(path: &Path, rate: u32, limit: usize) -> Result<Vec<Stereo>> {
    ensure!(limit <= super::MAX_FRAMES);
    let mut pcm = Vec::new();
    decode(path, rate, limit, |chunk| {
        pcm.extend_from_slice(chunk);
        Ok(())
    })?;
    Ok(pcm)
}

/// Emit borrowed, project-aligned chunks. The sink can stop decoding by
/// returning an error. No FFmpeg buffer or pointer crosses the thread boundary.
pub(crate) fn decode(
    path: &Path,
    rate: u32,
    limit: usize,
    mut emit: impl FnMut(&[Stereo]) -> Result<()>,
) -> Result<()> {
    ensure!((8000..=192000).contains(&rate));
    let mut remaining = limit;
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
            return Ok(());
        }
        check(stream)?;
        let st = *(*a.format).streams.add(stream as usize);
        let tb = (*st).time_base;
        ensure!(tb.num > 0 && tb.den > 0, "Invalid audio time base");
        let v_idx = av_find_best_stream(
            a.format,
            AVMediaType::AVMEDIA_TYPE_VIDEO,
            -1,
            -1,
            null_mut(),
            0,
        );
        let origin_tb = if v_idx >= 0 {
            let vst = *(*a.format).streams.add(v_idx as usize);
            if (*vst).start_time != AV_NOPTS_VALUE
                && (*vst).start_time > 0
                && (*vst).time_base.num > 0
                && (*vst).time_base.den > 0
            {
                av_rescale_q((*vst).start_time, (*vst).time_base, tb)
            } else {
                0
            }
        } else if (*st).start_time != AV_NOPTS_VALUE && (*st).start_time > 0 {
            (*st).start_time
        } else {
            0
        };
        for i in 0..(*a.format).nb_streams {
            if i as i32 != stream {
                let other = *(*a.format).streams.add(i as usize);
                (*other).discard = AVDiscard::AVDISCARD_ALL;
            }
        }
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
        while remaining != 0 {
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
                let raw_first = if f.best_effort_timestamp == AV_NOPTS_VALUE {
                    origin_tb
                } else {
                    f.best_effort_timestamp
                };
                let rel_first = raw_first.saturating_sub(origin_tb);
                let offset = av_rescale_q(
                    rel_first,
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
                let mut gap = (offset.max(0) as usize).min(remaining);
                while gap > 0 {
                    let count = gap.min(4096);
                    emit(&[[0.; 2]; 4096][..count])?;
                    remaining -= count;
                    gap -= count;
                }
                trim = (-offset).max(0) as usize;
                expected = av_rescale_q(
                    raw_first,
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
            a.convert(&mut pcm, false)?;
            forward(&pcm, &mut trim, &mut remaining, &mut emit)?;
        }
        while remaining != 0 && !a.swr.is_null() && a.convert(&mut pcm, true)? > 0 {
            forward(&pcm, &mut trim, &mut remaining, &mut emit)?;
        }
    }
    Ok(())
}

fn forward(
    pcm: &[Stereo],
    trim: &mut usize,
    remaining: &mut usize,
    emit: &mut impl FnMut(&[Stereo]) -> Result<()>,
) -> Result<()> {
    let skip = (*trim).min(pcm.len());
    *trim -= skip;
    let count = (*remaining).min(pcm.len() - skip);
    if count > 0 {
        let samples = &pcm[skip..skip + count];
        ensure!(
            samples.iter().flatten().all(|v| v.is_finite()),
            "Non-finite audio samples"
        );
        emit(samples)?;
        *remaining -= count;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trim_and_limit_span_chunk_boundaries() -> Result<()> {
        let mut collected = vec![];
        let (mut trim, mut left) = (3, 2);
        for i in [1., 2., 3.] {
            forward(&[[i; 2]; 2], &mut trim, &mut left, &mut |chunk| {
                collected.extend_from_slice(chunk);
                Ok(())
            })?;
        }
        assert_eq!(collected, [[2.; 2], [3.; 2]]);
        assert_eq!((trim, left), (0, 0));
        Ok(())
    }
}
