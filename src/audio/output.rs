//! Core Audio playback through CPAL. The callback reads immutable PCM and
//! publishes estimated playback time without waiting on the window thread.
use super::{Mix, sample_at};
use crate::decode::Info;
use anyhow::{Context, Result, ensure};
use cpal::{
    SampleFormat, Stream,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{
            AtomicBool, AtomicU64,
            Ordering::{Acquire, Release},
        },
    },
    time::{Duration, Instant},
};

#[derive(Clone, Copy)]
struct Anchor {
    command: u64,
    sample: usize,
    at: Instant,
    delay: Duration,
}

#[derive(Default)]
struct State {
    // High 32 bits change even when replaying the same position.
    // Low 32 bits store sample + 1, or zero for pause.
    command: AtomicU64,
    levels: AtomicU64,
    anchor: Mutex<Option<Anchor>>,
    failed: AtomicBool,
}

impl State {
    fn seek(&self, sample: Option<usize>) {
        let next = (self.command.load(Acquire) >> 32).wrapping_add(1);
        self.command
            .store((next << 32) | sample.map_or(0, |s| s as u64 + 1), Release);
    }
    fn publish_levels(&self, left: f32, right: f32) {
        self.levels.store(
            (u64::from(left.to_bits()) << 32) | u64::from(right.to_bits()),
            Release,
        );
    }
    fn clock(&self) -> Option<Anchor> {
        if self.failed.load(Acquire) {
            return None;
        }
        let v = (*self.anchor.lock().ok()?)?;
        (self.command.load(Acquire) == v.command).then_some(v)
    }
}

#[derive(Default)]
struct Cursor {
    command: u64,
    next: usize,
}

impl Cursor {
    fn fill(&mut self, state: &State, mix: &Mix, pcm: &mut [f32], at: Instant, delay: Duration) {
        let cmd = state.command.load(Acquire);
        if cmd as u32 == 0 {
            pcm.fill(0.);
            return;
        }
        if cmd != self.command {
            self.command = cmd;
            self.next = cmd as u32 as usize - 1;
        }
        let packed = state.levels.load(Acquire);
        let gain = [
            f32::from_bits((packed >> 32) as u32),
            f32::from_bits(packed as u32),
        ];
        if let Ok(mut anchor) = state.anchor.try_lock() {
            *anchor = Some(Anchor {
                command: cmd,
                sample: self.next,
                at,
                delay,
            });
        }
        for pair in pcm.chunks_exact_mut(2) {
            pair.copy_from_slice(&mix.sample(self.next, gain));
            self.next = self.next.saturating_add(1);
        }
        if state.command.load(Acquire) != cmd {
            pcm.fill(0.);
        }
    }
}

pub struct Output {
    _stream: Stream,
    state: Arc<State>,
    info: Info,
    rate: u32,
    pub peaks: Vec<[f32; 2]>,
    pub bed: bool,
    pub volume: u8,
    pub background: u8,
    pub muted: bool,
}

impl Output {
    pub fn open(path: &Path, bed: Option<&Path>, info: Info, silent: bool) -> Result<Option<Self>> {
        let device = cpal::default_host()
            .default_output_device()
            .context("No default audio output")?;
        let config = device.default_output_config()?;
        ensure!(
            config.sample_format() == SampleFormat::F32 && config.channels() == 2,
            "Expected a stereo float output device"
        );
        let rate = config.sample_rate().0;
        let load = Instant::now();
        let mix = Mix::open(path, bed, info, rate)?;
        if !mix.has_audio() {
            return Ok(None);
        }
        let decoded = load.elapsed();
        let peaks = mix.peaks();
        let bed = mix.has_bed();
        eprintln!(
            "Audio rate={rate} frames={} decode_ms={:.3} peaks_ms={:.3} bed={bed}",
            mix.frames,
            decoded.as_secs_f64() * 1000.,
            (load.elapsed() - decoded).as_secs_f64() * 1000.
        );
        let state = Arc::new(State::default());
        let callback = state.clone();
        let err = state.clone();
        let mut cursor = Cursor::default();
        let stream = device.build_output_stream(
            &config.config(),
            move |pcm: &mut [f32], info| {
                let stamp = info.timestamp();
                let delay = stamp
                    .playback
                    .duration_since(&stamp.callback)
                    .unwrap_or_default();
                cursor.fill(&callback, &mix, pcm, Instant::now() + delay, delay);
                // Diagnostic runs exercise the same mixer and device clock without
                // playing the reference clip through the user's speakers.
                if silent {
                    std::hint::black_box(&*pcm);
                    pcm.fill(0.);
                }
            },
            move |_| {
                err.failed.store(true, Release);
            },
            None,
        )?;
        stream.play()?;
        let output = Self {
            _stream: stream,
            state,
            info,
            rate,
            peaks,
            bed,
            volume: if bed { 80 } else { 100 },
            background: 20,
            muted: false,
        };
        output.apply();
        Ok(Some(output))
    }
    fn apply(&self) {
        let scale = if self.muted { 0. } else { 0.01 };
        self.state.publish_levels(
            f32::from(self.volume) * scale,
            f32::from(self.background) * scale,
        );
    }
    pub fn adjust(&mut self, bed: bool, delta: i8) {
        let gain = if bed {
            &mut self.background
        } else {
            &mut self.volume
        };
        *gain = gain.saturating_add_signed(delta).min(100);
        self.apply();
    }
    pub fn mute(&mut self) {
        self.muted = !self.muted;
        self.apply();
    }
    pub fn play(&self, frame: u32) {
        self.state
            .seek(Some(sample_at(frame, self.info, self.rate)));
    }
    pub fn pause(&self) {
        self.state.seek(None);
    }
    pub fn failed(&self) -> bool {
        self.state.failed.load(Acquire)
    }
    pub fn rate(&self) -> u32 {
        self.rate
    }
    pub fn deadline(&self, frame: u32) -> Option<Instant> {
        let a = self.state.clock()?;
        let target = sample_at(frame, self.info, self.rate);
        let d = Duration::from_secs_f64(target.abs_diff(a.sample) as f64 / self.rate as f64);
        if target >= a.sample {
            a.at.checked_add(d)
        } else {
            a.at.checked_sub(d)
        }
    }
    pub fn position(&self, now: Instant) -> Option<(f64, f64)> {
        let a = self.state.clock()?;
        let elapsed = now.saturating_duration_since(a.at).as_secs_f64()
            - a.at.saturating_duration_since(now).as_secs_f64();
        Some((
            a.sample as f64 / self.rate as f64 + elapsed,
            a.delay.as_secs_f64(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn seek_pause_mute_and_restart_invalidate_old_clock() {
        let state = State::default();
        let mix = Mix {
            source: vec![[0.25, 0.5], [0.125, -0.5]],
            bed: vec![],
            rate: 48000,
            frames: 2,
        };
        state.publish_levels(1., 0.);
        let mut cursor = Cursor::default();
        let mut pcm = [1.; 2];
        let now = Instant::now();
        let mut render = || {
            cursor.fill(&state, &mix, &mut pcm, now, Duration::ZERO);
            pcm
        };
        state.seek(Some(1));
        assert_eq!(render(), [0.125, -0.5]);
        assert_eq!(state.clock().unwrap().sample, 1);
        state.seek(None);
        assert!(state.clock().is_none());
        assert_eq!(render(), [0.; 2]);
        state.seek(Some(1));
        assert_eq!(render(), [0.125, -0.5]);
        state.seek(Some(0));
        state.publish_levels(0., 0.);
        assert_eq!(render(), [0.; 2]);
        state.publish_levels(1., 0.);
        assert_eq!(render(), [0.125, -0.5]);
        assert_eq!(render(), [0.; 2]);
    }
}
