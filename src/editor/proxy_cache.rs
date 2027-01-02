//! Non-blocking background proxy generator for the timeline editor.
//! One worker thread creates half-size proxies in the managed cache directory
//! without modifying source folders or blocking playback and scrubbing.
use rust_video_engine::{decode::Decoder, proxy, timeline::Project};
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

enum Entry {
    Pending,
    Ready(PathBuf),
    Skipped,
    Failed,
}

struct Job {
    generation: u64,
    path: PathBuf,
}

struct Update {
    generation: u64,
    path: PathBuf,
    result: Result<Option<PathBuf>, String>,
}

pub struct ProxyCache {
    cache_dir: PathBuf,
    max_bytes: u64,
    tx: Option<mpsc::Sender<Job>>,
    rx: mpsc::Receiver<Update>,
    cancel: Arc<AtomicBool>,
    active_gen: Arc<AtomicU64>,
    generation: u64,
    entries: HashMap<PathBuf, Entry>,
    worker: Option<JoinHandle<()>>,
}

impl ProxyCache {
    pub fn from_env() -> anyhow::Result<Option<Self>> {
        if std::env::var("RVE_AUTO_PROXY").as_deref() == Ok("0") {
            return Ok(None);
        }
        Ok(Some(Self::new(proxy::cache_dir(), proxy::MAX_CACHE_BYTES)?))
    }

    pub fn new(cache_dir: PathBuf, max_bytes: u64) -> anyhow::Result<Self> {
        let (job_tx, job_rx) = mpsc::channel::<Job>();
        let (upd_tx, upd_rx) = mpsc::channel::<Update>();
        let cancel = Arc::new(AtomicBool::new(false));
        let active_gen = Arc::new(AtomicU64::new(0));
        let worker_cancel = cancel.clone();
        let worker_gen = active_gen.clone();
        let worker_dir = cache_dir.clone();
        let worker = thread::Builder::new()
            .name("timeline-proxy".into())
            .spawn(move || {
                while let Ok(job) = job_rx.recv() {
                    if worker_cancel.load(Ordering::Acquire) {
                        break;
                    }
                    if job.generation != worker_gen.load(Ordering::Acquire) {
                        continue;
                    }
                    let result = (|| -> anyhow::Result<Option<PathBuf>> {
                        let info = Decoder::open(&job.path)?.info();
                        proxy::ensure_cached(&job.path, info, &worker_dir, &worker_cancel)
                    })();
                    if worker_cancel.load(Ordering::Acquire)
                        || job.generation != worker_gen.load(Ordering::Acquire)
                    {
                        continue;
                    }
                    let payload = result.map_err(|err| err.to_string());
                    let _ = upd_tx.send(Update {
                        generation: job.generation,
                        path: job.path,
                        result: payload,
                    });
                }
            })?;
        Ok(Self {
            cache_dir,
            max_bytes,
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
        let Some(tx) = &self.tx else {
            return;
        };
        let mut requested = HashSet::new();
        for clip in project
            .tracks
            .iter()
            .flatten()
            .filter(|c| !c.audio_only && c.path.is_file())
        {
            let path = clip.path.as_path();
            if !requested.insert(path) || self.entries.contains_key(path) {
                continue;
            }
            let owned = path.to_path_buf();
            self.entries.insert(owned.clone(), Entry::Pending);
            let _ = tx.send(Job {
                generation: self.generation,
                path: owned,
            });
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
        let mut prune = false;
        while let Ok(update) = self.rx.try_recv() {
            if update.generation != self.generation {
                continue;
            }
            changed = true;
            match update.result {
                Ok(Some(proxy_path)) => {
                    self.entries.insert(update.path, Entry::Ready(proxy_path));
                    prune = true;
                }
                Ok(None) => {
                    self.entries.insert(update.path, Entry::Skipped);
                }
                Err(err) => {
                    eprintln!("Proxy build skipped for {}: {err}", update.path.display());
                    self.entries.insert(update.path, Entry::Failed);
                }
            }
        }
        if prune {
            let protected: HashSet<PathBuf> = self
                .entries
                .values()
                .filter_map(|e| match e {
                    Entry::Ready(path) => Some(path.clone()),
                    _ => None,
                })
                .collect();
            let _ = proxy::prune_cache_in(&self.cache_dir, self.max_bytes, &protected);
        }
        changed
    }

    pub fn has_pending(&self) -> bool {
        self.entries.values().any(|e| matches!(e, Entry::Pending))
    }

    pub fn ready_map(&self) -> HashMap<PathBuf, PathBuf> {
        self.entries
            .iter()
            .filter_map(|(src, entry)| match entry {
                Entry::Ready(proxy_path) => Some((src.clone(), proxy_path.clone())),
                _ => None,
            })
            .collect()
    }
}

impl Drop for ProxyCache {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        self.tx.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
