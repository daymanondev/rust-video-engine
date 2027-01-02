//! Streaming playback and project-aligned WAV export.
pub(crate) mod input;
mod spool;
mod wav;
pub use wav::export_wav;
mod stream;
use crate::decode::Info;
use anyhow::{Result, ensure};
use std::path::Path;

type Stereo = [f32; 2];
pub(crate) const MAX_FRAMES: usize = 32 * 1024 * 1024;
pub const BINS: usize = 2048;
pub const EXPORT_RATE: u32 = 48000;

pub fn sample_at(frame: u32, info: Info, rate: u32) -> usize {
    let n = u128::from(frame) * u128::from(rate) * info.rate[1] as u128;
    ((n + info.rate[0] as u128 / 2) / info.rate[0] as u128).min(usize::MAX as u128) as usize
}

pub struct Mix {
    source: Vec<Stereo>,
    bed: Vec<Stereo>,
    pub rate: u32,
    pub frames: usize,
}

impl Mix {
    pub fn open(path: &Path, bed: Option<&Path>, info: Info, rate: u32) -> Result<Self> {
        ensure!(
            info.rate[0] > 0 && info.rate[1] > 0 && rate > 0,
            "Invalid project rate"
        );
        let frames = sample_at(info.frames, info, rate);
        ensure!(
            frames > 0 && frames <= MAX_FRAMES,
            "Audio exceeds the short-clip memory limit"
        );
        let source = input::load(path, rate, frames)?;
        let bed = if let Some(p) = bed {
            let track = input::load(p, rate, frames)?;
            ensure!(!track.is_empty(), "No audio in background track");
            track
        } else {
            vec![]
        };
        Ok(Self {
            source,
            bed,
            rate,
            frames,
        })
    }

    pub fn has_audio(&self) -> bool {
        !self.source.is_empty() || !self.bed.is_empty()
    }
    pub fn has_bed(&self) -> bool {
        !self.bed.is_empty()
    }
    pub fn source_frames(&self) -> usize {
        self.source.len()
    }

    /// The bed starts at zero. Both inputs are trimmed or padded to the project.
    pub fn sample(&self, index: usize, gain: [f32; 2]) -> Stereo {
        if index >= self.frames {
            return [0.; 2];
        }
        let a = self.source.get(index).copied().unwrap_or_default();
        let b = self.bed.get(index).copied().unwrap_or_default();
        std::array::from_fn(|i| (a[i] * gain[0] + b[i] * gain[1]).clamp(-1., 1.))
    }

    /// Absolute peaks per track, preserving opposite-phase stereo transients.
    pub fn peaks(&self) -> Vec<[f32; 2]> {
        let mut bins = vec![[0f32; 2]; BINS];
        for (track, samples) in [&self.source, &self.bed].into_iter().enumerate() {
            for (i, [l, r]) in samples.iter().enumerate() {
                let peak = &mut bins[i * BINS / self.frames][track];
                *peak = peak.max(l.abs()).max(r.abs()).min(1.);
            }
        }
        bins
    }

    pub fn export(&self, path: &Path, gain: [f32; 2]) -> Result<()> {
        ensure!(self.has_audio(), "No audio to export");
        let mut output = wav::Writer::new(path, self.rate, self.frames, gain)?;
        for i in 0..self.frames {
            output.write(self.sample(i, gain))?;
        }
        output.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn mix() -> Mix {
        Mix {
            rate: 48000,
            frames: 3,
            source: vec![[0.75, -0.75], [0.2, 0.3]],
            bed: vec![[0.5, -0.5]],
        }
    }
    #[test]
    fn levels_silence_padding_and_peaks() {
        let m = mix();
        assert_eq!(m.sample(0, [1., 1.]), [1., -1.]);
        assert_eq!(m.sample(0, [0., 0.]), [0.; 2]);
        assert_eq!(m.sample(0, [0.5, 0.25]), [0.5, -0.5]);
        assert_eq!(m.sample(1, [1., 1.]), [0.2, 0.3]);
        assert_eq!(m.sample(2, [1., 1.]), [0.; 2]);
        assert_eq!(m.peaks()[0], [0.75, 0.5]);
    }
    #[test]
    fn rational_clock_has_no_accumulated_rounding() {
        let info = Info {
            rate: [30000, 1001],
            frames: 30000,
            width: 2,
            height: 2,
            rotation: 0,
            full_range: false,
            matrix: crate::decode::ColorMatrix::Bt709,
        };
        assert_eq!(sample_at(30000, info, 48000), 48000 * 1001);
        assert_eq!(sample_at(1, info, 48000), 1602);
    }
    #[test]
    fn wave_output_never_overwrites() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("mix.wav");
        mix().export(&path, [1., 1.])?;
        assert!(mix().export(&path, [0., 0.]).is_err());
        let raw = std::fs::read(path)?;
        assert_eq!(raw.len(), 56);
        assert_eq!(&raw[44..48], &[255, 127, 0, 128]);
        Ok(())
    }
}
pub mod duck;
pub mod output;
pub mod timeline;
pub mod waveform;
