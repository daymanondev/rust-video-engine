//! Timeline audio shares immutable PCM between overlapping uses of one file.
//! Only referenced sample spans are retained. No file reads in the callback.
use super::{MAX_FRAMES, Stereo, input, sample_at, wav::Writer};
use crate::timeline::Project;
use anyhow::{Result, ensure};
use std::{collections::HashMap, path::Path, sync::Arc};

struct Voice {
    at: usize,
    end: usize,
    offset: usize,
    gain: f32,
    samples: Arc<Vec<Stereo>>,
}

pub struct TimelineMix {
    voices: Vec<Voice>,
    pub frames: usize,
    pub rate: u32,
}

impl TimelineMix {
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
            let range = ranges.entry(&c.path).or_insert((first, last));
            range.0 = range.0.min(first);
            range.1 = range.1.max(last);
            plan.push((c, at, end, first));
        }
        let mut storage = HashMap::new();
        let mut remaining = MAX_FRAMES;
        for (path, (first, last)) in ranges {
            ensure!(
                last - first <= remaining,
                "Timeline audio spans exceed the 256 MiB PCM budget"
            );
            remaining -= last - first;
            let mut pcm = Vec::with_capacity(last - first);
            let mut cursor = 0;
            input::decode(path, rate, last, |chunk| {
                let skip = first.saturating_sub(cursor).min(chunk.len());
                pcm.extend_from_slice(&chunk[skip..]);
                cursor += chunk.len();
                Ok(())
            })?;
            storage.insert(path, (first, Arc::new(pcm)));
        }
        let mut voices = vec![];
        for (c, at, end, first) in plan {
            let (base, data) = &storage[&c.path];
            let offset = first - base;
            ensure!(
                !c.audio_only || offset < data.len(),
                "Audio-only clip has no samples at its source position"
            );
            if offset < data.len() {
                voices.push(Voice {
                    at,
                    end,
                    offset,
                    gain: c.gain,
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
            for (dst, src) in buffer[from - start..end - start].iter_mut().zip(data) {
                dst[0] += src[0] * v.gain;
                dst[1] += src[1] * v.gain;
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
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn voices_cross_cuts_and_sum_before_clamping() {
        let voice = |at, end, value| Voice {
            at,
            end,
            offset: 0,
            gain: 1.,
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
        p.edit(1, 75, crate::timeline::Edit::Split)?;
        let b = TimelineMix::open(&p, 48000)?;
        let mut left = [0.; 8192];
        let mut right = left;
        a.render(119000, &mut left);
        b.render(119000, &mut right);
        assert_eq!(left, right);
        Ok(())
    }
}
