//! Multi-resolution peak pyramid for timeline clip waveforms.
//! Base blocks aggregate absolute stereo peaks across 256 samples at 48 kHz so
//! opposite-phase channels never cancel and every zoom level queries in O(1) per pixel.
use super::{Stereo, input};
use crate::timeline::Project;
use anyhow::{Result, ensure};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

pub const RATE: u32 = super::EXPORT_RATE;
pub const BLOCK_SAMPLES: usize = 256;
// Two-hour safety cap at 48 kHz (~5.4 MiB across the full pyramid).
const MAX_SAMPLES: usize = 2 * 3600 * RATE as usize;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(120);

fn quantize(peak: f32) -> u16 {
    (peak.clamp(0.0, 1.0) * f32::from(u16::MAX)).round() as u16
}

fn build_pyramid(level0: Vec<u16>) -> Vec<Vec<u16>> {
    if level0.is_empty() {
        return Vec::new();
    }
    let mut levels = vec![level0];
    while let Some(prev) = levels.last()
        && prev.len() > 1
    {
        let next: Vec<u16> = prev
            .chunks(2)
            .map(|pair| pair.iter().copied().max().unwrap_or(0))
            .collect();
        levels.push(next);
    }
    levels
}

#[derive(Default)]
struct Builder {
    level0: Vec<u16>,
    total_samples: usize,
    block_pos: usize,
    block_peak: f32,
}

impl Builder {
    fn push(&mut self, chunk: &[Stereo]) {
        for &[l, r] in chunk {
            self.block_peak = self.block_peak.max(l.abs()).max(r.abs());
            self.total_samples += 1;
            self.block_pos += 1;
            if self.block_pos == BLOCK_SAMPLES {
                self.level0.push(quantize(self.block_peak));
                self.block_pos = 0;
                self.block_peak = 0.0;
            }
        }
    }

    fn blocks_len(&self) -> usize {
        self.level0.len() + usize::from(self.block_pos > 0)
    }

    fn snapshot(&self, rate: u32) -> Waveform {
        let mut level0 = self.level0.clone();
        if self.block_pos > 0 {
            level0.push(quantize(self.block_peak));
        }
        Waveform {
            rate,
            total_samples: self.total_samples,
            levels: build_pyramid(level0),
        }
    }

    fn finish(mut self, rate: u32) -> Waveform {
        if self.block_pos > 0 {
            self.level0.push(quantize(self.block_peak));
            self.block_pos = 0;
        }
        Waveform {
            rate,
            total_samples: self.total_samples,
            levels: build_pyramid(self.level0),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Waveform {
    rate: u32,
    total_samples: usize,
    levels: Vec<Vec<u16>>,
}

impl Waveform {
    pub fn empty() -> Self {
        Self {
            rate: RATE,
            total_samples: 0,
            levels: Vec::new(),
        }
    }

    pub fn from_stereo(samples: &[Stereo], rate: u32) -> Self {
        let mut builder = Builder::default();
        builder.push(samples);
        builder.finish(rate)
    }

    pub fn open(path: &Path) -> Result<Self> {
        let mut builder = Builder::default();
        input::decode(path, RATE, MAX_SAMPLES, |chunk| {
            builder.push(chunk);
            Ok(())
        })?;
        Ok(builder.finish(RATE))
    }

    pub fn decode_progressive(
        path: &Path,
        cancel: &AtomicBool,
        mut on_progress: impl FnMut(Waveform),
    ) -> Result<Self> {
        let mut builder = Builder::default();
        let mut last_emit = Instant::now();
        let mut last_blocks = 0usize;
        input::decode(path, RATE, MAX_SAMPLES, |chunk| {
            ensure!(!cancel.load(Ordering::Acquire), "Waveform decode cancelled");
            builder.push(chunk);
            let blocks = builder.blocks_len();
            if blocks > last_blocks && last_emit.elapsed() >= PROGRESS_INTERVAL {
                on_progress(builder.snapshot(RATE));
                last_emit = Instant::now();
                last_blocks = blocks;
            }
            Ok(())
        })?;
        Ok(builder.finish(RATE))
    }

    pub fn is_empty(&self) -> bool {
        self.total_samples == 0 || self.levels.is_empty()
    }

    pub fn total_samples(&self) -> usize {
        self.total_samples
    }

    pub fn rate(&self) -> u32 {
        self.rate
    }

    pub fn bytes(&self) -> usize {
        self.levels.iter().map(|v| v.len() * size_of::<u16>()).sum()
    }

    pub fn peak_in_range(&self, start: usize, end: usize) -> f32 {
        if self.is_empty() || start >= end || start >= self.total_samples {
            return 0.0;
        }
        let end = end.min(self.total_samples);
        let base_len = self.levels[0].len();
        let mut l = (start / BLOCK_SAMPLES).min(base_len);
        let mut r = end.div_ceil(BLOCK_SAMPLES).min(base_len);
        let mut peak = 0u16;
        // Iterative max query over the binary pyramid: exact to 256-sample blocks
        // at every zoom level in O(log N) comparisons with zero boundary smearing.
        for lvl in &self.levels {
            if l >= r {
                break;
            }
            if l & 1 == 1 {
                peak = peak.max(lvl[l]);
                l += 1;
            }
            if r & 1 == 1 {
                r -= 1;
                peak = peak.max(lvl[r]);
            }
            l >>= 1;
            r >>= 1;
        }
        f32::from(peak) / f32::from(u16::MAX)
    }

    /// Synchronously build waveforms for every unique path in a project.
    pub fn from_project(project: &Project) -> HashMap<PathBuf, Arc<Waveform>> {
        let mut seen = HashSet::new();
        let mut out = HashMap::new();
        for clip in project.tracks.iter().flatten() {
            if !seen.insert(clip.path.clone()) {
                continue;
            }
            match Self::open(&clip.path) {
                Ok(wf) => {
                    out.insert(clip.path.clone(), Arc::new(wf));
                }
                Err(err) => {
                    eprintln!("Waveform decode failed for {}: {err}", clip.path.display());
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::{sample_at, timeline::TimelineMix};

    #[test]
    fn opposite_phase_stereo_does_not_cancel() {
        let wf = Waveform::from_stereo(&[[0.8, -0.8]; 512], RATE);
        let peak = wf.peak_in_range(0, 512);
        assert!((peak - 0.8).abs() < 0.001, "expected ~0.8, got {peak}");
    }

    #[test]
    fn pyramid_preserves_single_sample_impulse_across_all_zoom_levels() {
        let mut samples = vec![[0.0, 0.0]; 20_000];
        samples[12_345] = [0.0, -0.95];
        let wf = Waveform::from_stereo(&samples, RATE);
        assert_eq!(wf.total_samples(), 20_000);
        assert_eq!(wf.rate(), RATE);
        assert!(wf.levels.len() >= 4);
        assert!(
            wf.levels.iter().map(Vec::len).sum::<usize>()
                <= 2 * wf.levels[0].len() + wf.levels.len()
        );
        let narrow = wf.peak_in_range(12_300, 12_400);
        let medium = wf.peak_in_range(11_000, 14_000);
        let wide = wf.peak_in_range(0, 20_000);
        for p in [narrow, medium, wide] {
            assert!((p - 0.95).abs() < 0.001, "expected ~0.95, got {p}");
        }
        assert_eq!(wf.peak_in_range(0, 12_000), 0.0);
    }

    #[test]
    fn chunk_splitting_matches_contiguous_decode() {
        let samples: Vec<Stereo> = (0..1_777)
            .map(|i| {
                let t = (i as f32 * 0.13).sin();
                [t * 0.7, -t * 0.5]
            })
            .collect();
        let reference = Waveform::from_stereo(&samples, RATE);
        let mut builder = Builder::default();
        let sizes = [1, 7, 255, 257, 1000];
        let mut offset = 0;
        let mut step = 0;
        while offset < samples.len() {
            let n = sizes[step % sizes.len()].min(samples.len() - offset);
            builder.push(&samples[offset..offset + n]);
            offset += n;
            step += 1;
        }
        assert_eq!(builder.finish(RATE), reference);
    }

    #[test]
    fn empty_and_out_of_range_queries_return_zero() {
        let empty = Waveform::empty();
        assert!(empty.is_empty());
        assert_eq!(empty.bytes(), 0);
        assert_eq!(empty.peak_in_range(0, 100), 0.0);

        let wf = Waveform::from_stereo(&[[0.5, 0.5]; 300], RATE);
        assert!(!wf.is_empty());
        assert_eq!(wf.peak_in_range(100, 100), 0.0);
        assert_eq!(wf.peak_in_range(200, 100), 0.0);
        assert_eq!(wf.peak_in_range(300, 500), 0.0);
        assert_eq!(wf.peak_in_range(1000, 2000), 0.0);
        assert!((wf.peak_in_range(280, 1000) - 0.5).abs() < 0.001);
    }

    #[test]
    #[ignore = "Requires VIDEO_SAMPLE"]
    fn decodes_sample_video_with_nonzero_peaks() -> Result<()> {
        let path = std::env::var_os("VIDEO_SAMPLE").unwrap();
        let path = Path::new(&path);
        let wf = Waveform::open(path)?;
        assert!(!wf.is_empty());
        assert!(wf.total_samples() >= RATE as usize);
        let p = Project::demo(path, 1, 30, false)?;
        let mix = TimelineMix::open(&p, RATE)?;
        let end = sample_at(30, p.info(), RATE);
        let mut buf = vec![0.0f32; end * 2];
        mix.render(0, &mut buf);
        let ref_peak = buf.iter().fold(0.0f32, |m, x| m.max(x.abs()));
        let wf_peak = wf.peak_in_range(0, end);
        assert!(ref_peak > 0.01, "expected audible sample video");
        assert!(wf_peak > 0.01, "expected non-zero waveform peak");
        assert!(
            wf_peak >= ref_peak - 0.002,
            "waveform peak {wf_peak} fell below reference peak {ref_peak}"
        );
        Ok(())
    }
}
