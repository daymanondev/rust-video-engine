//! Non-blocking background waveform decoder cache for the timeline editor.
//! One worker thread decodes unique project paths progressively without blocking
//! frame presentation or playback.
use rust_video_engine::{audio::waveform::Waveform, timeline::Project};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
};

const MAX_CACHE_BYTES: usize = 32 << 20;

enum Entry {
    Loading(Option<Arc<Waveform>>),
    Ready(Arc<Waveform>),
    Failed,
}

impl Entry {
    fn waveform(&self) -> Option<&Waveform> {
        match self {
            Self::Loading(Some(wf)) | Self::Ready(wf) => Some(wf.as_ref()),
            Self::Loading(None) | Self::Failed => None,
        }
    }

    fn bytes(&self) -> usize {
        self.waveform().map_or(0, Waveform::bytes)
    }
}

struct Job {
    generation: u64,
    path: PathBuf,
}

struct Update {
    generation: u64,
    path: PathBuf,
    result: Result<Arc<Waveform>, String>,
    done: bool,
}

#[derive(Clone, Copy)]
pub enum Waveforms<'a> {
    Cache(&'a WaveformCache),
    Map(&'a HashMap<PathBuf, Arc<Waveform>>),
}

impl<'a> Waveforms<'a> {
    pub fn get(self, path: &Path) -> Option<&'a Waveform> {
        match self {
            Self::Cache(cache) => cache.get(path),
            Self::Map(map) => map.get(path).map(Arc::as_ref),
        }
    }
}

pub struct WaveformCache {
    tx: Option<mpsc::Sender<Job>>,
    rx: mpsc::Receiver<Update>,
    cancel: Arc<AtomicBool>,
    active_gen: Arc<AtomicU64>,
    generation: u64,
    entries: HashMap<PathBuf, Entry>,
    worker: Option<JoinHandle<()>>,
}

impl WaveformCache {
    pub fn new() -> anyhow::Result<Self> {
        let (job_tx, job_rx) = mpsc::channel::<Job>();
        let (upd_tx, upd_rx) = mpsc::channel::<Update>();
        let cancel = Arc::new(AtomicBool::new(false));
        let active_gen = Arc::new(AtomicU64::new(0));
        let worker_cancel = cancel.clone();
        let worker_gen = active_gen.clone();
        let worker = thread::Builder::new()
            .name("timeline-waveform".into())
            .spawn(move || {
                while let Ok(job) = job_rx.recv() {
                    if worker_cancel.load(Ordering::Acquire) {
                        break;
                    }
                    if job.generation != worker_gen.load(Ordering::Acquire) {
                        continue;
                    }
                    let job_cancel = Arc::new(AtomicBool::new(false));
                    let result = Waveform::decode_progressive(&job.path, &job_cancel, |partial| {
                        if worker_cancel.load(Ordering::Acquire)
                            || job.generation != worker_gen.load(Ordering::Acquire)
                        {
                            job_cancel.store(true, Ordering::Release);
                            return;
                        }
                        let _ = upd_tx.send(Update {
                            generation: job.generation,
                            path: job.path.clone(),
                            result: Ok(Arc::new(partial)),
                            done: false,
                        });
                    });
                    if worker_cancel.load(Ordering::Acquire)
                        || job.generation != worker_gen.load(Ordering::Acquire)
                    {
                        continue;
                    }
                    let payload = match result {
                        Ok(wf) => Ok(Arc::new(wf)),
                        Err(err) => Err(err.to_string()),
                    };
                    let _ = upd_tx.send(Update {
                        generation: job.generation,
                        path: job.path,
                        result: payload,
                        done: true,
                    });
                }
            })?;
        Ok(Self {
            tx: Some(job_tx),
            rx: upd_rx,
            cancel,
            active_gen,
            generation: 0,
            entries: HashMap::new(),
            worker: Some(worker),
        })
    }

    pub fn sync(&mut self, project: &Project) {
        let active: HashSet<&Path> = project
            .tracks
            .iter()
            .flatten()
            .map(|c| c.path.as_path())
            .collect();
        let Some(tx) = &self.tx else {
            return;
        };
        let mut requested = HashSet::new();
        for &path in &active {
            if !requested.insert(path) || self.entries.contains_key(path) {
                continue;
            }
            let owned = path.to_path_buf();
            self.entries.insert(owned.clone(), Entry::Loading(None));
            let _ = tx.send(Job {
                generation: self.generation,
                path: owned,
            });
        }
        let mut total_bytes: usize = self.entries.values().map(Entry::bytes).sum();
        if total_bytes > MAX_CACHE_BYTES {
            let stale: Vec<PathBuf> = self
                .entries
                .iter()
                .filter(|(path, entry)| {
                    matches!(entry, Entry::Ready(_)) && !active.contains(path.as_path())
                })
                .map(|(path, _)| path.clone())
                .collect();
            for path in stale {
                if total_bytes <= MAX_CACHE_BYTES {
                    break;
                }
                if let Some(removed) = self.entries.remove(&path) {
                    total_bytes = total_bytes.saturating_sub(removed.bytes());
                }
            }
        }
    }

    pub fn retry(&mut self, path: &Path) {
        if matches!(self.entries.get(path), Some(Entry::Failed)) {
            self.entries.remove(path);
        }
    }

    pub fn reset(&mut self, project: &Project) {
        self.generation = self.generation.wrapping_add(1);
        self.active_gen.store(self.generation, Ordering::Release);
        self.entries.clear();
        self.sync(project);
    }

    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        while let Ok(update) = self.rx.try_recv() {
            if update.generation != self.generation {
                continue;
            }
            changed = true;
            match update.result {
                Ok(wf) if update.done => {
                    self.entries.insert(update.path, Entry::Ready(wf));
                }
                Ok(wf) => {
                    if matches!(self.entries.get(&update.path), Some(Entry::Loading(_))) {
                        self.entries.insert(update.path, Entry::Loading(Some(wf)));
                    }
                }
                Err(err) => {
                    eprintln!(
                        "Waveform decode failed for {}: {err}",
                        update.path.display()
                    );
                    self.entries.insert(update.path, Entry::Failed);
                }
            }
        }
        changed
    }

    pub fn has_pending(&self) -> bool {
        self.entries
            .values()
            .any(|e| matches!(e, Entry::Loading(_)))
    }

    pub fn get(&self, path: &Path) -> Option<&Waveform> {
        self.entries.get(path).and_then(Entry::waveform)
    }
}

impl Drop for WaveformCache {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        self.tx.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_video_engine::audio::EXPORT_RATE;
    use std::time::{Duration, Instant};

    fn write_test_wav(path: &Path, sample_count: usize, amplitude: f32) -> anyhow::Result<()> {
        let mut data = Vec::with_capacity(44 + sample_count * 4);
        let data_bytes = (sample_count * 4) as u32;
        data.extend_from_slice(b"RIFF");
        data.extend_from_slice(&(36 + data_bytes).to_le_bytes());
        data.extend_from_slice(b"WAVEfmt ");
        data.extend_from_slice(&16u32.to_le_bytes());
        data.extend_from_slice(&1u16.to_le_bytes());
        data.extend_from_slice(&2u16.to_le_bytes());
        data.extend_from_slice(&EXPORT_RATE.to_le_bytes());
        data.extend_from_slice(&(EXPORT_RATE * 4).to_le_bytes());
        data.extend_from_slice(&4u16.to_le_bytes());
        data.extend_from_slice(&16u16.to_le_bytes());
        data.extend_from_slice(b"data");
        data.extend_from_slice(&data_bytes.to_le_bytes());
        for i in 0..sample_count {
            let s = if (i / 4800) % 2 == 0 {
                (i as f32 * 0.06).sin() * amplitude
            } else {
                0.0
            };
            let v = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
            data.extend_from_slice(&v.to_le_bytes());
            data.extend_from_slice(&v.to_le_bytes());
        }
        std::fs::write(path, data)?;
        Ok(())
    }

    fn wait_ready(cache: &mut WaveformCache) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while cache.has_pending() && Instant::now() < deadline {
            cache.poll();
            thread::sleep(Duration::from_millis(5));
        }
        cache.poll();
    }

    fn project_with_paths(paths: &[PathBuf]) -> Project {
        let tracks: Vec<Vec<serde_json::Value>> = paths
            .iter()
            .enumerate()
            .map(|(i, p)| {
                vec![serde_json::json!({
                    "path": p,
                    "at": i as u32 * 10,
                    "source": 0,
                    "length": 30,
                    "gain": 1.0,
                    "opacity": 1.0,
                    "rect": [0, 0, 1, 1],
                    "audio_only": true
                })]
            })
            .collect();
        serde_json::from_value(serde_json::json!({
            "version": 1,
            "size": [640, 360],
            "rate": [30, 1],
            "tracks": tracks
        }))
        .unwrap()
    }

    #[test]
    fn deduplicates_paths_and_decodes_expected_peaks() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let wav = dir.path().join("tone.wav");
        write_test_wav(&wav, 24_000, 0.8)?;
        let project = project_with_paths(&[wav.clone(), wav.clone(), wav.clone()]);
        let mut cache = WaveformCache::new()?;
        cache.sync(&project);
        assert_eq!(cache.entries.len(), 1);
        assert!(cache.has_pending());
        wait_ready(&mut cache);
        assert!(!cache.has_pending());
        let wf = cache.get(&wav).expect("expected decoded waveform");
        assert_eq!(wf.total_samples(), 24_000);
        let loud = wf.peak_in_range(0, 4800);
        // Step past the single 256-sample boundary block at sample 4800.
        let silent = wf.peak_in_range(5120, 9216);
        assert!((loud - 0.8).abs() < 0.01, "expected ~0.8, got {loud}");
        assert_eq!(silent, 0.0);
        Ok(())
    }

    #[test]
    fn missing_file_marks_failed_without_panicking() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let missing = dir.path().join("does-not-exist.wav");
        let project = project_with_paths(std::slice::from_ref(&missing));
        let mut cache = WaveformCache::new()?;
        cache.sync(&project);
        wait_ready(&mut cache);
        assert!(!cache.has_pending());
        assert!(cache.get(&missing).is_none());
        assert!(matches!(cache.entries.get(&missing), Some(Entry::Failed)));
        Ok(())
    }

    #[test]
    fn reset_invalidates_previous_entries_and_drops_cleanly() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let wav_a = dir.path().join("a.wav");
        let wav_b = dir.path().join("b.wav");
        write_test_wav(&wav_a, 12_000, 0.5)?;
        write_test_wav(&wav_b, 12_000, 0.9)?;
        let mut cache = WaveformCache::new()?;
        cache.sync(&project_with_paths(std::slice::from_ref(&wav_a)));
        cache.reset(&project_with_paths(std::slice::from_ref(&wav_b)));
        wait_ready(&mut cache);
        assert!(cache.get(&wav_a).is_none());
        let wf_b = cache.get(&wav_b).expect("expected waveform b");
        assert!((wf_b.peak_in_range(0, 4800) - 0.9).abs() < 0.01);
        Ok(())
    }
}
