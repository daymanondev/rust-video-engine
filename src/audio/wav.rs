//! Bounded stereo conversion. Publish the final file only after both
//! decoders have completed successfully and all project frames are written.
use super::{EXPORT_RATE, Stereo, input, sample_at};
use crate::decode::Info;
use anyhow::{Context, Result, ensure};
use std::{
    io::{BufWriter, Write},
    path::Path,
    sync::mpsc::{self, Receiver},
    thread,
};

const BLOCK: usize = 8192;

pub(super) struct Writer<'a> {
    file: BufWriter<tempfile::NamedTempFile>,
    path: &'a Path,
    remaining: usize,
}

impl<'a> Writer<'a> {
    pub fn new(path: &'a Path, rate: u32, frames: usize, gain: [f32; 2]) -> Result<Self> {
        ensure!(
            gain.iter().all(|g| (0.0..=1.).contains(g)),
            "Gains must be in [0,1]"
        );
        ensure!(
            path.extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("wav")),
            "Expected a .wav output"
        );
        ensure!(
            frames > 0 && frames <= ((u32::MAX - 36) / 4) as usize,
            "Project exceeds the RIFF WAV size limit"
        );
        ensure!(!path.try_exists()?, "Output already exists");
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut file =
            BufWriter::with_capacity(64 * 1024, tempfile::NamedTempFile::new_in(parent)?);
        let bytes = frames as u32 * 4;
        file.write_all(b"RIFF")?;
        file.write_all(&(36 + bytes).to_le_bytes())?;
        file.write_all(b"WAVEfmt ")?;
        file.write_all(&16u32.to_le_bytes())?;
        file.write_all(&1u16.to_le_bytes())?;
        file.write_all(&2u16.to_le_bytes())?;
        file.write_all(&rate.to_le_bytes())?;
        file.write_all(&(rate * 4).to_le_bytes())?;
        file.write_all(&4u16.to_le_bytes())?;
        file.write_all(&16u16.to_le_bytes())?;
        file.write_all(b"data")?;
        file.write_all(&bytes.to_le_bytes())?;
        Ok(Self {
            file,
            path,
            remaining: frames,
        })
    }

    pub fn write(&mut self, frame: Stereo) -> Result<()> {
        ensure!(self.remaining > 0, "Too many WAV frames");
        let bytes = frame.map(|x| ((x * 32768.).round() as i16).to_le_bytes());
        self.file.write_all(bytes.as_flattened())?;
        self.remaining -= 1;
        Ok(())
    }

    pub fn finish(self) -> Result<()> {
        ensure!(self.remaining == 0, "Incomplete WAV");
        let file = self.file.into_inner().map_err(|e| e.into_error())?;
        file.persist_noclobber(self.path)?;
        Ok(())
    }
}

// One producer per input. At most two pending blocks and one partial
// block per decoder. Dropping the receiver cancels a blocked send.
fn track<'a>(
    scope: &'a thread::Scope<'a, '_>,
    path: &'a Path,
    frames: usize,
) -> Receiver<Result<Vec<Stereo>>> {
    let (tx, rx) = mpsc::sync_channel(2);
    scope.spawn(move || {
        let mut buf = Vec::with_capacity(BLOCK);
        let result = input::decode(path, EXPORT_RATE, frames, |mut samples| {
            while !samples.is_empty() {
                let n = (BLOCK - buf.len()).min(samples.len());
                buf.extend_from_slice(&samples[..n]);
                samples = &samples[n..];
                if buf.len() == BLOCK {
                    tx.send(Ok(std::mem::replace(&mut buf, Vec::with_capacity(BLOCK))))
                        .map_err(|_| anyhow::anyhow!("Export cancelled"))?;
                }
            }
            Ok(())
        });
        if let Err(e) = result {
            let _ = tx.send(Err(e));
        } else if !buf.is_empty() {
            let _ = tx.send(Ok(buf));
        }
    });
    rx
}

/// Write an entire project as stereo PCM16 in blocks. Returns the project
/// and original track lengths in stereo frames, including any leading gap.
pub fn export_wav(
    path: &Path,
    bed: Option<&Path>,
    info: Info,
    out: &Path,
    gain: [f32; 2],
) -> Result<(usize, usize)> {
    ensure!(info.rate[0] > 0 && info.rate[1] > 0, "Invalid project rate");
    let frames = sample_at(info.frames, info, EXPORT_RATE);
    let mut writer = Writer::new(out, EXPORT_RATE, frames, gain)?;
    let mut source = 0;
    thread::scope(|scope| -> Result<()> {
        let a = track(scope, path, frames);
        let b = bed.map(|p| track(scope, p, frames));
        let mut dry = a.iter();
        let mut wet = b.iter().flat_map(Receiver::iter);
        for start in (0..frames).step_by(BLOCK) {
            let left = dry.next().transpose()?.unwrap_or_default();
            let right = wet.next().transpose()?.unwrap_or_default();
            if start == 0 {
                ensure!(
                    bed.is_none() || !right.is_empty(),
                    "No audio in background track"
                );
                ensure!(!left.is_empty() || !right.is_empty(), "No audio to export");
            }
            source += left.len();
            for i in 0..BLOCK.min(frames - start) {
                let x = left.get(i).copied().unwrap_or_default();
                let y = right.get(i).copied().unwrap_or_default();
                writer.write(std::array::from_fn(|c| x[c] * gain[0] + y[c] * gain[1]))?;
            }
        }
        ensure!(
            dry.next().transpose()?.is_none() && wet.next().transpose()?.is_none(),
            "Extra decoded audio"
        );
        Ok(())
    })
    .context("Streaming WAV export failed")?;
    writer.finish()?;
    Ok((frames, source))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn incomplete_and_oversized_files_are_never_published() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("partial.wav");
        assert!(Writer::new(&path, 48000, u32::MAX as usize, [1., 0.]).is_err());
        let mut writer = Writer::new(&path, 48000, 2, [1., 0.])?;
        writer.write([0.5, -0.5])?;
        assert!(writer.finish().is_err());
        assert!(!path.exists());
        Ok(())
    }

    #[test]
    fn different_track_lengths_match_the_in_memory_reference() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = |name: &str| dir.path().join(name);
        let (a, b) = (path("source.wav"), path("bed.wav"));
        for (file, frames) in [(&a, BLOCK + 1), (&b, 2 * BLOCK)] {
            let mut w = Writer::new(file, EXPORT_RATE, frames, [1., 0.])?;
            for i in 0..frames {
                w.write([(i % 113) as f32 / 114., -0.25])?;
            }
            w.finish()?;
        }
        let info = Info {
            frames: 20,
            rate: [30, 1],
            width: 2,
            height: 2,
            rotation: 0,
            full_range: false,
            matrix: crate::decode::ColorMatrix::Bt709,
        };
        let gain = [0.7, 0.6];
        let (expected, actual) = (path("expected.wav"), path("actual.wav"));
        super::super::Mix::open(&a, Some(&b), info, EXPORT_RATE)?.export(&expected, gain)?;
        assert_eq!(
            export_wav(&a, Some(&b), info, &actual, gain)?,
            (32000, BLOCK + 1)
        );
        assert_eq!(std::fs::read(expected)?, std::fs::read(actual)?);
        Ok(())
    }
}
