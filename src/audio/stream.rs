//! Each worker owns one sequential decoder and a private, unnamed PCM file.
//! Only the worker touches the file. The callback sees a rolling set of pages.
use super::{
    BINS, Stereo, input,
    spool::{PAGE, Spool},
};
use anyhow::{Result, ensure};
use std::{
    path::Path,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{
            AtomicBool, AtomicUsize,
            Ordering::{Acquire, Release},
        },
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const SLOTS: usize = 8;
const BYTES: usize = size_of::<Stereo>();
// Limit scratch space to 2 GiB per track. Also fits the playback command.
const MAX_FRAMES: usize = (2 << 30) / BYTES;

struct Page {
    index: usize,
    data: Vec<Stereo>,
}

struct Analysis {
    peaks: Vec<f32>,
    bytes: u64,
    frames: usize,
    elapsed: Duration,
}

struct Shared {
    pages: [Mutex<Page>; SLOTS],
    wanted: AtomicUsize,
    analysis: OnceLock<Analysis>,
    stop: AtomicBool,
    failed: AtomicBool,
}

impl Shared {
    fn new() -> Self {
        Self {
            pages: std::array::from_fn(|_| {
                Mutex::new(Page {
                    index: usize::MAX,
                    data: vec![[0.; 2]; PAGE],
                })
            }),
            wanted: AtomicUsize::new(0),
            analysis: OnceLock::new(),
            stop: AtomicBool::new(false),
            failed: AtomicBool::new(false),
        }
    }

    // A missing page never advances the playback clock. The caller discards
    // the entire output buffer, including any contribution from the other track.
    fn add(&self, start: usize, gain: f32, out: &mut [Stereo]) -> bool {
        self.wanted.store(start / PAGE, Release);
        let end = self.analysis.get().map_or(usize::MAX, |a| a.frames);
        let mut offset = 0;
        while offset < out.len() && start + offset < end {
            let pos = start + offset;
            let index = pos / PAGE;
            let Ok(page) = self.pages[index % SLOTS].try_lock() else {
                return false;
            };
            if page.index != index {
                return false;
            }
            let n = (PAGE - pos % PAGE).min(out.len() - offset);
            for (dst, src) in out[offset..offset + n]
                .iter_mut()
                .zip(&page.data[pos % PAGE..])
            {
                dst[0] += src[0] * gain;
                dst[1] += src[1] * gain;
            }
            offset += n;
        }
        true
    }
}

struct Cache {
    spool: Spool,
    written: usize,
    resident: [usize; SLOTS],
    scratch: Vec<Stereo>,
}

impl Cache {
    fn new() -> Result<Self> {
        Ok(Self {
            spool: Spool::new()?,
            written: 0,
            resident: [usize::MAX; SLOTS],
            scratch: vec![[0.; 2]; PAGE],
        })
    }

    fn append(&mut self, page: &[Stereo], peaks: &mut [f32], frames: usize) -> Result<()> {
        self.spool.append(page)?;
        // Group contiguous samples by waveform bin. The ceiling division
        // produces the same partition as floor(sample * BINS / frames).
        let mut samples = page;
        while !samples.is_empty() {
            let bin = self.written * BINS / frames;
            let end = ((bin + 1) * frames).div_ceil(BINS);
            let count = (end - self.written).min(samples.len());
            let peak = samples[..count]
                .as_flattened()
                .iter()
                .fold(peaks[bin], |v, x| v.max(x.abs()));
            peaks[bin] = peak.min(1.);
            self.written += count;
            samples = &samples[count..];
        }
        Ok(())
    }

    fn refill(&mut self, shared: &Shared, eof: bool) -> Result<()> {
        // A short track can close its file at EOF only after every page
        // is resident, even if a seek raced the initial decode.
        let first = if eof && self.written <= PAGE * SLOTS {
            0
        } else {
            shared.wanted.load(Acquire)
        };
        let available = if eof {
            self.written.div_ceil(PAGE)
        } else {
            self.written / PAGE
        };
        for index in first..(first + SLOTS).min(available) {
            let slot = index % SLOTS;
            if self.resident[slot] == index {
                continue;
            }
            let start = index * PAGE;
            let n = (self.written - start).min(PAGE);
            self.spool.read(index, &mut self.scratch[..n])?;
            self.scratch[n..].fill([0.; 2]);
            let mut page = shared.pages[slot].lock().unwrap();
            std::mem::swap(&mut page.data, &mut self.scratch);
            page.index = index;
            self.resident[slot] = index;
        }
        Ok(())
    }
}

fn produce(
    path: &Path,
    rate: u32,
    frames: usize,
    shared: &Shared,
    ready: &mut Option<mpsc::Sender<Result<bool>>>,
) -> Result<()> {
    let start = Instant::now();
    let mut cache = Cache::new()?;
    let mut peaks = vec![0f32; BINS];
    let mut page = Vec::with_capacity(PAGE);
    input::decode(path, rate, frames, |mut chunk| {
        ensure!(!shared.stop.load(Acquire), "Playback closed");
        while !chunk.is_empty() {
            let n = (PAGE - page.len()).min(chunk.len());
            page.extend_from_slice(&chunk[..n]);
            chunk = &chunk[n..];
            if page.len() == PAGE {
                cache.append(&page, &mut peaks, frames)?;
                page.clear();
                cache.refill(shared, false)?;
                if let Some(tx) = ready.take() {
                    tx.send(Ok(true)).ok();
                }
            }
        }
        Ok(())
    })?;
    if !page.is_empty() {
        cache.append(&page, &mut peaks, frames)?;
    }
    drop(page);
    cache.refill(shared, true)?;
    let written = cache.written;
    shared
        .analysis
        .set(Analysis {
            peaks,
            frames: written,
            bytes: cache.spool.bytes(),
            elapsed: start.elapsed(),
        })
        .ok();
    if let Some(tx) = ready.take() {
        tx.send(Ok(written > 0)).ok();
    }
    if written <= PAGE * SLOTS {
        return Ok(());
    }
    while !shared.stop.load(Acquire) {
        cache.refill(shared, true)?;
        thread::park_timeout(Duration::from_millis(80));
    }
    Ok(())
}

struct Track {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

impl Track {
    fn open(path: &Path, rate: u32, frames: usize) -> Result<Option<Self>> {
        let (tx, rx) = mpsc::channel();
        let path = path.to_owned();
        let shared = Arc::new(Shared::new());
        let writer = shared.clone();
        let worker = thread::Builder::new()
            .name("audio-cache".into())
            .spawn(move || {
                let mut ready = Some(tx);
                if let Err(e) = produce(&path, rate, frames, &writer, &mut ready) {
                    if let Some(tx) = ready {
                        tx.send(Err(e)).ok();
                    } else if !writer.stop.load(Acquire) {
                        writer.failed.store(true, Release);
                        eprintln!("Audio cache failed: {e}");
                    }
                }
            })?;
        let track = Self {
            shared,
            worker: Some(worker),
        };
        Ok(rx.recv()??.then_some(track))
    }

    fn seek(&self, sample: usize) {
        self.shared.wanted.store(sample / PAGE, Release);
        if let Some(worker) = &self.worker {
            worker.thread().unpark();
        }
    }
}

impl Drop for Track {
    fn drop(&mut self) {
        self.shared.stop.store(true, Release);
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark();
            let _ = worker.join();
        }
    }
}

pub(super) struct Preview {
    tracks: [Option<Track>; 2],
}

impl Preview {
    pub fn open(path: &Path, bed: Option<&Path>, rate: u32, frames: usize) -> Result<Option<Self>> {
        ensure!(
            (1..=MAX_FRAMES).contains(&frames),
            "Audio exceeds the preview scratch limit"
        );
        let source = Track::open(path, rate, frames)?;
        let background = if let Some(bed) = bed {
            let track = Track::open(bed, rate, frames)?;
            ensure!(track.is_some(), "No audio in background track");
            track
        } else {
            None
        };
        Ok((source.is_some() || background.is_some()).then_some(Self {
            tracks: [source, background],
        }))
    }

    pub fn seek(&self, sample: usize) {
        for track in self.tracks.iter().flatten() {
            track.seek(sample);
        }
    }

    pub fn supports_buffer(samples: usize) -> bool {
        samples.is_multiple_of(2) && samples / 2 <= PAGE * (SLOTS - 1)
    }

    pub fn render(&self, start: usize, gain: [f32; 2], pcm: &mut [f32]) -> bool {
        pcm.fill(0.);
        for (track, level) in self.tracks.iter().zip(gain) {
            if let Some(track) = track
                && !track
                    .shared
                    .add(start, level, bytemuck::cast_slice_mut(pcm))
            {
                pcm.fill(0.);
                return false;
            }
        }
        for x in pcm {
            *x = x.clamp(-1., 1.);
        }
        true
    }

    pub fn failed(&self) -> bool {
        self.tracks
            .iter()
            .flatten()
            .any(|t| t.shared.failed.load(Acquire))
    }

    pub fn peaks(&self, bins: &mut [Stereo]) -> bool {
        let mut bytes = 0;
        let mut elapsed = Duration::ZERO;
        for (i, track) in self.tracks.iter().enumerate() {
            if let Some(track) = track {
                let Some(a) = track.shared.analysis.get() else {
                    return false;
                };
                for (bin, peak) in bins.iter_mut().zip(&a.peaks) {
                    bin[i] = *peak;
                }
                bytes += a.bytes;
                elapsed = elapsed.max(a.elapsed);
            }
        }
        eprintln!(
            "Preview scratch_bytes={bytes} longest_decode_ms={:.3}",
            elapsed.as_secs_f64() * 1000.
        );
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        audio::{Mix, sample_at},
        decode::Decoder,
    };

    #[test]
    fn evicted_pages_never_alias_and_short_tails_are_silent() -> Result<()> {
        let mut cache = Cache::new()?;
        let shared = Shared::new();
        let data: Vec<Stereo> = (0..PAGE * SLOTS + 1).map(|i| [i as f32, 1.]).collect();
        for page in data.chunks(PAGE) {
            cache.spool.append(page)?;
        }
        cache.written = data.len();
        cache.refill(&shared, false)?;
        let mut out = [[0.; 2]; 3];
        assert!(!shared.add(PAGE * SLOTS - 1, 1., &mut out));
        cache.refill(&shared, true)?;
        out.fill([0.; 2]);
        assert!(shared.add(PAGE * SLOTS - 1, 1., &mut out));
        assert_eq!(&out[..2], &data[data.len() - 2..]);
        assert_eq!(out[2], [0.; 2]);
        assert!(!shared.add(0, 1., &mut out));
        cache.refill(&shared, true)?;
        out.fill([0.; 2]);
        assert!(shared.add(0, 1., &mut out));
        assert_eq!(out, data[..3]);
        Ok(())
    }

    #[test]
    #[ignore = "Requires VIDEO_SAMPLE and a Metal-capable macOS test host"]
    fn streamed_audio_matches_offline_mix_across_all_pages_and_seeks() -> Result<()> {
        let path = std::env::var_os("VIDEO_SAMPLE").unwrap();
        let path = Path::new(&path);
        let info = Decoder::open(path)?.info();
        let frames = sample_at(info.frames, info, 48000);
        let reference = Mix::open(path, Some(path), info, 48000)?;
        let preview = Preview::open(path, Some(path), 48000, frames)?.unwrap();
        let gain = [0.6, 0.2];
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut buf = vec![0.; 2 * PAGE];
        for start in (0..frames)
            .step_by(PAGE)
            .chain([frames - 41, 0, frames / 2, PAGE - 1, 41])
        {
            preview.seek(start);
            while !preview.render(start, gain, &mut buf) {
                assert!(!preview.failed() && Instant::now() < deadline);
                thread::sleep(Duration::from_micros(200));
            }
            for (i, actual) in buf.chunks_exact(2).enumerate() {
                assert_eq!(
                    actual,
                    reference.sample(start + i, gain),
                    "sample {}",
                    start + i
                );
            }
        }
        let mut peaks = vec![[0.; 2]; BINS];
        assert!(preview.peaks(&mut peaks));
        assert_eq!(peaks, reference.peaks());
        Ok(())
    }
}
