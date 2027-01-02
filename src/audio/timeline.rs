//! Timeline audio shares immutable PCM between overlapping uses of one file.
//! Disjoint sample spans are packed without unused gaps. No file reads in the callback.
use super::{MAX_FRAMES, Stereo, input, sample_at, wav::Writer};
use crate::timeline::Project;
use anyhow::{Result, ensure};
use std::{collections::HashMap, path::Path, sync::Arc};

/// Source ranges with their dense PCM offsets. Each voice fits in one span.
#[derive(Debug, PartialEq)]
struct Span {
    start: usize,
    end: usize,
    offset: usize,
}

fn compact(mut intervals: Vec<(usize, usize)>) -> Vec<Span> {
    intervals.sort_unstable();
    let mut spans: Vec<Span> = vec![];
    for (start, end) in intervals {
        if let Some(prev) = spans.last_mut()
            && start <= prev.end
        {
            prev.end = prev.end.max(end);
        } else {
            let offset = spans.last().map_or(0, |s| s.offset + s.end - s.start);
            spans.push(Span { start, end, offset });
        }
    }
    spans
}

struct Voice {
    at: usize,
    end: usize,
    first: usize,
    offset: usize,
    gain: f32,
    envelope: Vec<(usize, f32)>,
    samples: Arc<Vec<Stereo>>,
}

pub struct TimelineMix {
    voices: Vec<Voice>,
    pub frames: usize,
    pub rate: u32,
}

impl TimelineMix {
    /// Overlap PCM preparation with the first video request on the calling thread.
    pub fn alongside<T>(
        project: &Project,
        rate: u32,
        video: impl FnOnce() -> Result<T>,
    ) -> Result<(Self, T)> {
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| Self::open(project, rate));
            let first = video();
            let audio = worker
                .join()
                .map_err(|_| anyhow::anyhow!("Timeline audio worker failed"))??;
            Ok((audio, first?))
        })
    }

    pub fn open(project: &Project, rate: u32) -> Result<Self> {
        let info = project.info();
        ensure!(
            info.rate.iter().all(|r| *r > 0) && (8000..=192000).contains(&rate),
            "Invalid timeline rate"
        );
        let sample = |index| sample_at(index, info, rate);
        let frames = sample(info.frames);
        ensure!(
            (1..u32::MAX as usize).contains(&frames),
            "Project exceeds device clock range"
        );
        let mut ranges = HashMap::new();
        let mut plan = vec![];
        for c in project
            .tracks
            .iter()
            .flatten()
            .filter(|c| !c.muted && c.gain > 0.)
        {
            // Round the relative offset only once so splitting a clip on
            // fractional frame rates cannot introduce a one-sample splice.
            let at = sample(c.at);
            let end = sample(c.end());
            let delta = sample(c.at.abs_diff(c.source));
            let first = if c.source >= c.at {
                at + delta
            } else {
                at - delta
            };
            let last = first + end - at;
            ranges
                .entry(&c.path)
                .or_insert_with(Vec::new)
                .push((first, last));
            plan.push((c, at, end, first));
        }
        let mut storage = HashMap::new();
        let mut remaining = MAX_FRAMES;
        for (path, intervals) in ranges {
            let spans = compact(intervals);
            let tail = spans.last().unwrap();
            let count = tail.offset + tail.end - tail.start;
            ensure!(
                count <= remaining,
                "Timeline audio spans exceed the 256 MiB PCM budget"
            );
            remaining -= count;
            let mut pcm = Vec::with_capacity(count);
            let mut cursor = 0;
            let mut i = 0;
            input::decode(path, rate, tail.end, |chunk| {
                let limit = cursor + chunk.len();
                while let Some(span) = spans.get(i) {
                    if span.start >= limit {
                        break;
                    }
                    let lo = span.start.saturating_sub(cursor);
                    let hi = span.end.min(limit) - cursor;
                    pcm.extend_from_slice(&chunk[lo..hi]);
                    if span.end > limit {
                        break;
                    }
                    i += 1;
                }
                cursor = limit;
                Ok(())
            })?;
            storage.insert(path, (spans, Arc::new(pcm)));
        }
        let mut voices = vec![];
        for (c, at, end, first) in plan {
            let (spans, data) = &storage[&c.path];
            let span = &spans[spans.partition_point(|s| s.end <= first)];
            let offset = span.offset + (first - span.start);
            ensure!(
                !c.audio_only || offset < data.len(),
                "Audio-only clip has no samples at its source position"
            );
            if offset < data.len() {
                let mut envelope: Vec<(usize, f32)> = Vec::with_capacity(c.envelope.len());
                for pt in &c.envelope {
                    let s = sample(pt.source);
                    if let Some(last) = envelope.last_mut()
                        && last.0 == s
                    {
                        last.1 = pt.gain;
                    } else {
                        envelope.push((s, pt.gain));
                    }
                }
                voices.push(Voice {
                    at,
                    end,
                    first,
                    offset,
                    gain: c.gain,
                    envelope,
                    samples: data.clone(),
                });
            }
        }
        Ok(Self {
            voices,
            frames,
            rate,
        })
    }

    pub fn is_silent(&self) -> bool {
        self.voices.is_empty()
    }

    /// Mix into interleaved stereo. Trim at both ends and clamp only the sum.
    pub fn render(&self, start: usize, out: &mut [f32]) -> usize {
        let buffer: &mut [Stereo] = bytemuck::cast_slice_mut(out);
        buffer.fill([0.; 2]);
        let mut active = 0;
        for v in &self.voices {
            let from = start.max(v.at);
            let end = (start + buffer.len()).min(v.end);
            if from >= end {
                continue;
            }
            let offset = v.offset + (from - v.at);
            let Some(data) = v.samples.get(offset..) else {
                continue;
            };
            if data.is_empty() {
                continue;
            }
            active += 1;
            let out_slice = &mut buffer[from - start..end - start];
            if v.envelope.is_empty() {
                for (dst, src) in out_slice.iter_mut().zip(data) {
                    dst[0] += src[0] * v.gain;
                    dst[1] += src[1] * v.gain;
                }
            } else {
                let len = out_slice.len().min(data.len());
                let base_src = v.first + (from - v.at);
                let env = &v.envelope;
                let mut k = 0usize;
                // Leading flat segment before first keypoint.
                if base_src < env[0].0 {
                    let stop = (env[0].0 - base_src).min(len);
                    let g = v.gain * env[0].1;
                    for i in k..stop {
                        out_slice[i][0] += data[i][0] * g;
                        out_slice[i][1] += data[i][1] * g;
                    }
                    k = stop;
                }
                // Interior piecewise-linear ramp segments.
                if k < len && env.len() >= 2 {
                    let mut seg = env.partition_point(|&(s, _)| s <= base_src + k);
                    seg = seg.saturating_sub(1);
                    while k < len && seg + 1 < env.len() {
                        let (s0, g0) = env[seg];
                        let (s1, g1) = env[seg + 1];
                        let stop = s1.saturating_sub(base_src).min(len);
                        let span = (s1 - s0) as f64;
                        let dg = f64::from(g1) - f64::from(g0);
                        for i in k..stop {
                            let src_pos = base_src + i;
                            let t = (src_pos - s0) as f64 / span;
                            let mult = (f64::from(g0) + dg * t) as f32;
                            let g = v.gain * mult;
                            out_slice[i][0] += data[i][0] * g;
                            out_slice[i][1] += data[i][1] * g;
                        }
                        k = stop;
                        seg += 1;
                    }
                }
                // Trailing flat segment at/after last keypoint.
                if k < len {
                    let g = v.gain * env.last().unwrap().1;
                    for i in k..len {
                        out_slice[i][0] += data[i][0] * g;
                        out_slice[i][1] += data[i][1] * g;
                    }
                }
            }
        }
        for x in buffer.as_flattened_mut() {
            *x = x.clamp(-1., 1.);
        }
        active
    }

    pub fn export(&self, path: &Path) -> Result<()> {
        let mut writer = Writer::new(path, self.rate, self.frames, [1., 1.])?;
        let mut block = vec![0f32; 16384];
        for start in (0..self.frames).step_by(8192) {
            let block = &mut block[..2 * (self.frames - start).min(8192)];
            self.render(start, block);
            for pair in block.chunks_exact(2) {
                writer.write([pair[0], pair[1]])?;
            }
        }
        writer.finish()
    }

    /// Export a half-open timeline frame range `[start_frame, end_frame)` as stereo PCM16 WAV.
    pub fn export_frames(
        &self,
        project: &Project,
        start_frame: u32,
        end_frame: u32,
        path: &Path,
    ) -> Result<usize> {
        let info = project.info();
        ensure!(
            start_frame < end_frame && end_frame <= info.frames,
            "Audio sample frame range outside project"
        );
        let from = sample_at(start_frame, info, self.rate);
        let to = sample_at(end_frame, info, self.rate);
        ensure!(to > from, "Audio sample range is shorter than one sample");
        let count = to - from;
        let mut writer = Writer::new(path, self.rate, count, [1., 1.])?;
        let mut block = vec![0f32; 16384];
        for pos in (from..to).step_by(8192) {
            let block = &mut block[..2 * (to - pos).min(8192)];
            self.render(pos, block);
            for pair in block.chunks_exact(2) {
                writer.write([pair[0], pair[1]])?;
            }
        }
        writer.finish()?;
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn overlapping_and_adjacent_ranges_share_one_dense_span() {
        let s = compact(vec![(90, 110), (2, 7), (6, 8), (3, 4), (8, 10)]);
        assert_eq!(
            s,
            vec![
                Span {
                    start: 2,
                    end: 10,
                    offset: 0
                },
                Span {
                    start: 90,
                    end: 110,
                    offset: 8
                }
            ]
        );
    }

    #[test]
    fn voices_cross_cuts_and_sum_before_clamping() {
        let voice = |at, end, value| Voice {
            at,
            end,
            first: 0,
            offset: 0,
            gain: 1.,
            envelope: vec![],
            samples: Arc::new(vec![[value; 2]; 8]),
        };
        let mix = TimelineMix {
            voices: vec![voice(2, 4, 0.75), voice(3, 5, 0.75), voice(3, 4, -0.75)],
            frames: 6,
            rate: 48000,
        };
        let mut pcm = [1.; 10];
        assert_eq!(mix.render(1, &mut pcm), 3);
        assert_eq!(pcm, [0., 0., 0.75, 0.75, 0.75, 0.75, 0.75, 0.75, 0., 0.]);
    }
    #[test]
    #[ignore = "Requires VIDEO_SAMPLE"]
    fn shifted_tracks_share_pcm_and_split_without_changing_samples() -> Result<()> {
        let path = std::env::var_os("VIDEO_SAMPLE").unwrap();
        let mut p = Project::demo(Path::new(&path), 2, 300, false)?;
        p.rate = [30000, 1001];
        let a = TimelineMix::open(&p, 48000)?;
        assert!(Arc::ptr_eq(&a.voices[0].samples, &a.voices[1].samples));
        assert!(a.voices[0].samples.len() <= 2 * a.frames);
        assert_eq!(a.voices[1].offset, a.frames);
        p.edit(1, 75, crate::timeline::Edit::Split)?;
        let b = TimelineMix::open(&p, 48000)?;
        let mut left = [0.; 8192];
        let mut right = left;
        a.render(119000, &mut left);
        b.render(119000, &mut right);
        assert_eq!(left, right);
        Ok(())
    }

    #[test]
    fn gain_envelope_interpolates_identically_across_chunk_sizes_and_prevents_clipping() {
        let samples: Vec<Stereo> = (0..120).map(|_| [0.8, -0.8]).collect();
        let voice = Voice {
            at: 10,
            end: 110,
            first: 20,
            offset: 0,
            gain: 1.0,
            envelope: vec![(30, 1.0), (50, 0.25), (80, 0.25), (100, 1.0)],
            samples: Arc::new(samples),
        };
        let mix = TimelineMix {
            voices: vec![voice],
            frames: 120,
            rate: 48_000,
        };
        let mut full = vec![0.0f32; 120 * 2];
        mix.render(0, &mut full);

        // Render in odd chunk sizes and verify bit-for-bit equality.
        let mut chunked = vec![0.0f32; 120 * 2];
        let mut pos = 0usize;
        for step in [1, 7, 13, 3, 29, 67] {
            let end = (pos + step).min(120);
            mix.render(pos, &mut chunked[pos * 2..end * 2]);
            pos = end;
        }
        assert_eq!(pos, 120);
        assert_eq!(full, chunked);

        // Before clip -> silence; before first anchor -> 1.0; mid-ramp (src 40) -> 0.625; ducked (src 65) -> 0.25; tail -> 1.0.
        assert_eq!(full[9 * 2], 0.0);
        assert!((full[15 * 2] - 0.8).abs() < 1e-6);
        assert!((full[30 * 2] - 0.8 * 0.625).abs() < 1e-5);
        assert!((full[55 * 2] - 0.8 * 0.25).abs() < 1e-6);
        assert!((full[105 * 2] - 0.8).abs() < 1e-6);
        assert!((full[105 * 2 + 1] + 0.8).abs() < 1e-6);
    }

    #[test]
    #[ignore = "Requires VIDEO_SAMPLE"]
    fn split_and_join_preserve_ducked_samples_on_fractional_frame_rate() -> Result<()> {
        let path = std::env::var_os("VIDEO_SAMPLE").unwrap();
        let mut p = Project::demo(Path::new(&path), 1, 180, false)?;
        p.rate = [30000, 1001];
        p.tracks[0][0].envelope = vec![
            crate::timeline::GainPoint {
                source: 20,
                gain: 1.0,
            },
            crate::timeline::GainPoint {
                source: 30,
                gain: 0.3162,
            },
            crate::timeline::GainPoint {
                source: 90,
                gain: 0.3162,
            },
            crate::timeline::GainPoint {
                source: 110,
                gain: 1.0,
            },
        ];
        let a = TimelineMix::open(&p, 48_000)?;
        p.edit(0, 60, crate::timeline::Edit::Split)?;
        let b = TimelineMix::open(&p, 48_000)?;
        let mut left = [0.0f32; 8192];
        let mut right = left;
        a.render(92_000, &mut left);
        b.render(92_000, &mut right);
        assert_eq!(left, right);
        p.edit(0, 0, crate::timeline::Edit::Join)?;
        let c = TimelineMix::open(&p, 48_000)?;
        let mut rejoined = left;
        c.render(92_000, &mut rejoined);
        assert_eq!(left, rejoined);
        Ok(())
    }
}
