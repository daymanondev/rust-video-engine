//! Opt-in measurements. The normal editor never hides controls or runs edits.
use super::{ActiveEventLoop, ControlFlow, Edit, Editor, Project};
use anyhow::{Result, ensure};
use rust_video_engine::timeline::video::Stats;
use std::{
    process::Command,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Mode {
    Preview,
    Smoke,
    Trace { with_panel: bool, through: u32 },
    Soak(usize),
    Resume { delay_ms: u64, trials: usize },
}

impl Mode {
    pub fn panel(self) -> bool {
        !matches!(
            self,
            Self::Trace {
                with_panel: false,
                ..
            }
        )
    }
    pub fn validate(self, p: &Project) -> Result<()> {
        match self {
            Self::Trace { through, .. } => ensure!(
                through > 0 && through < p.info().frames,
                "Trace end outside project"
            ),
            Self::Soak(n) | Self::Resume { trials: n, .. } => {
                ensure!(
                    n > 0
                        && p.tracks
                            .iter()
                            .all(|t| t.len() == 1 && t[0].at == 0 && t[0].length >= 300),
                    "Use a stacked demo with at least 300 frames and a positive cycle count"
                );
            }
            _ => (),
        }
        Ok(())
    }
}

#[derive(Default)]
struct Interval {
    attempts: u32,
    lanes: usize,
    prepare: Duration,
    decode: Duration,
    upload: Duration,
    acquire: Duration,
    video: Duration,
    panel: Duration,
    present: Duration,
    wake: Duration,
}

#[derive(Default)]
pub(super) struct Trace {
    current: Interval,
    rows: Vec<String>,
    last: Option<Instant>,
    cycles: usize,
    seek: Option<(Instant, Instant, Instant, u64)>,
    direct: usize,
    native: usize,
    uploads: usize,
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.
}

impl Trace {
    pub fn start(&mut self, t: Instant) {
        self.current = Interval::default();
        self.last = Some(t);
    }

    pub fn prepare(&mut self, start: Instant, stats: Stats, count: usize) {
        let i = &mut self.current;
        i.prepare += start.elapsed();
        if i.attempts == 0
            && let Some(t) = self.last
        {
            i.wake = start.saturating_duration_since(t);
        }
        i.attempts += 1;
        i.lanes = count;
        i.decode += stats.decode;
        i.upload += stats.upload;
        self.direct += stats.direct;
        self.native += stats.native;
        self.uploads += count;
    }

    pub fn present(&mut self, a: Instant, b: Instant, c: Instant, d: Instant, e: Instant) {
        let i = &mut self.current;
        i.acquire = b - a;
        i.video = c - b;
        i.panel = d - c;
        i.present = e - d;
    }

    pub fn record(&mut self, frame: u32, previous: u32, now: Instant, at: Instant, due: Instant) {
        let i = std::mem::take(&mut self.current);
        let gap = now - at;
        let rest =
            gap.saturating_sub(i.wake + i.prepare + i.acquire + i.video + i.panel + i.present);
        self.rows.push(format!(
            "{frame},{},{},{},{:.6},{:.6},{:.6},{:.6},{:.6},{:.6},{:.6},{:.6},{:.6},{:.6},{:.6}",
            frame - previous - 1,
            i.lanes,
            i.attempts,
            ms(gap),
            ms(i.wake),
            ms(i.prepare),
            ms(i.decode),
            ms(i.upload),
            ms(rest),
            ms(i.acquire),
            ms(i.video),
            ms(i.panel),
            ms(i.present),
            ms(now.saturating_duration_since(due))
        ));
        self.last = Some(now);
    }

    pub fn print(&self) {
        eprintln!("Native imports={}", self.native);
        eprintln!("Direct uploads={} total={}", self.direct, self.uploads);
        println!(
            "frame,skipped,lanes,attempts,gap_ms,wake_ms,prepare_ms,decode_max_ms,upload_max_ms,other_ms,acquire_ms,video_ms,panel_ms,present_ms,late_ms"
        );
        for row in &self.rows {
            println!("{row}");
        }
    }
}

impl Editor {
    pub(super) fn complete(&self) -> bool {
        match self.mode {
            Mode::Preview => true,
            Mode::Smoke => self.times.len() == 151,
            Mode::Trace { through, .. } => self.frame >= through,
            Mode::Soak(n) | Mode::Resume { trials: n, .. } => self.trace.cycles == n,
        }
    }

    // Use the same paused presentation and Play path as a settled pointer seek.
    // Warm the window and the audio device once before timing any visits.
    pub(super) fn resume_trial(
        &mut self,
        el: &ActiveEventLoop,
        delay_ms: u64,
        trials: usize,
    ) -> Result<()> {
        self.pause();
        if let Some((seek, settled, play, hits)) = self.trace.seek.take() {
            let events = &self.times;
            let first = events[0];
            let next = events[1];
            let last = events[15];
            let max_later = events[1..]
                .windows(2)
                .map(|p| p[1].1 - p[0].1)
                .max()
                .unwrap();
            self.trace.cycles += 1;
            println!(
                "{},{hits},{:.6},{:.6},{:.6},{:.6},{:.6},{},{:.6},{:.6},{}",
                self.trace.cycles,
                ms(settled - seek),
                ms(play - settled),
                ms(first.1 - play),
                ms(next.1 - play),
                ms(next.1 - seek),
                next.0,
                ms(max_later),
                ms(last.1 - play),
                last.0 - first.0 - 15
            );
            if self.trace.cycles == trials {
                el.exit();
                return Ok(());
            }
        } else {
            println!(
                "trial,hits,seek_ms,dwell_ms,play_to_target_ms,play_to_motion_ms,seek_to_motion_ms,next_frame,later_max_ms,play_to_15_ms,skipped"
            );
        }
        // A sequential step forces the decoder to leave the target even
        // when frame 99 itself is already in the edit cache.
        for frame in [99, 100] {
            self.frame = frame;
            self.present()?;
        }
        let before = self.video.stats.hits;
        let seek = Instant::now();
        self.frame = 170;
        let settled = self.present()?;
        let hits = self.video.stats.hits - before;
        self.times.clear();
        std::thread::sleep(Duration::from_millis(delay_ms));
        let play = Instant::now();
        self.trace.seek = Some((seek, settled, play, hits));
        self.toggle()?;
        el.set_control_flow(ControlFlow::Poll);
        Ok(())
    }

    pub(super) fn cycle(&mut self, el: &ActiveEventLoop, cycles: usize) -> Result<()> {
        self.pause();
        let first = self.times[0];
        let last = *self.times.last().unwrap();
        let skipped = last.0 - first.0 - 90;
        let elapsed = ms(last.1 - first.1);
        // Sample before releasing the paused audio stream, outside presentation timing.
        let output = Command::new("/bin/ps")
            .args(["-o", "rss=", "-p", &std::process::id().to_string()])
            .output()?;
        ensure!(output.status.success(), "RSS sampling failed");
        let rss = std::str::from_utf8(&output.stdout)?.trim().parse::<u64>()?;
        if self.trace.cycles == 0 {
            println!("cycle,play_ms,skipped,rss_kib,cache_bytes,scratch_bytes");
        }
        let before = self.project.clone();
        self.lane = self.trace.cycles % self.project.tracks.len();
        self.frame = 60;
        self.edit(Edit::Split)?;
        self.edit(Edit::ToggleMute)?;
        self.edit(Edit::ToggleMute)?;
        self.frame = 0;
        self.edit(Edit::Join)?;
        ensure!(
            self.project == before,
            "Edit cycle failed to restore project"
        );
        self.trace.cycles += 1;
        println!(
            "{},{elapsed:.6},{skipped},{rss},{},{}",
            self.trace.cycles, self.video.stats.resident, self.video.stats.scratch
        );
        if self.trace.cycles == cycles {
            el.exit();
            return Ok(());
        }
        self.times.clear();
        self.frame = [0, 41, 125, 10, 170, 63][self.trace.cycles % 6];
        self.toggle()?;
        el.set_control_flow(ControlFlow::Poll);
        Ok(())
    }
}

// Serialize the phases deliberately. A queue submission alone does not time
// the work on the GPU, and pending writes usually ride on the video submit.
pub fn stages(path: &std::path::Path) -> Result<()> {
    use super::{Compositor, Gpu, HELP, gpu, panel};
    let p = Project::open(path)?;
    ensure!(p.info().frames >= 100, "Need at least 100 frames");
    let g = Gpu::new(&gpu::instance(), p.info(), None)?;
    let panel = panel::Panel::new(&g, 2.);
    let texture = g.target_size([2000, 1640]);
    let view = texture.create_view(&Default::default());
    let size = [2000, 1640 - (panel::height(p.tracks.len()) * 2.) as u32];
    let mut video = Compositor::new(g);
    video.measure = true;
    println!(
        "frame,lanes,decode_max_ms,upload_max_ms,prepare_ms,flush_ms,video_wait_ms,panel_wait_ms"
    );
    for frame in 0..100 {
        let a = Instant::now();
        let count = video.prepare(&p, frame)?;
        let b = Instant::now();
        ensure!(count == p.tracks.len(), "Missing visible lane");
        let g = &video.gpu;
        let submission = g.upload.queue.submit([]);
        g.device
            .poll(wgpu::PollType::WaitForSubmissionIndex(submission))?;
        let c = Instant::now();
        video.draw(&view, size, true)?;
        let d = Instant::now();
        panel.draw(
            g,
            &view,
            [1000., 820.],
            &p,
            panel::Status {
                scale_override: None,
                view: super::view::View::fit(),
                lane: 0,
                frame,
                playing: true,
                history: None,
                snap_enabled: true,
                captions_open: false,
                snap_guide: None,
                move_ghost: None,
                waveforms: None,
                missing: None,
                dialogue: None,
                cut_preview: None,
                note: HELP,
            },
        );
        g.device.poll(wgpu::PollType::Wait)?;
        let e = Instant::now();
        println!(
            "{frame},{count},{:.6},{:.6},{:.6},{:.6},{:.6},{:.6}",
            ms(video.stats.decode),
            ms(video.stats.upload),
            ms(b - a),
            ms(c - b),
            ms(d - c),
            ms(e - d)
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gap_accounting_includes_replaced_requests_and_idle_time() {
        let mut trace = Trace::default();
        let t = Instant::now();
        let at = |n| t + Duration::from_millis(n);
        trace.start(t);
        trace.current = Interval {
            attempts: 2,
            lanes: 8,
            wake: Duration::from_millis(9),
            prepare: Duration::from_millis(97),
            ..Default::default()
        };
        trace.present(at(109), at(110), at(115), at(118), at(119));
        trace.record(4, 0, at(119), t, at(100));
        let row: Vec<f64> = trace.rows[0]
            .split(',')
            .map(|field| field.parse().unwrap())
            .collect();
        assert_eq!(
            row,
            [
                4., 3., 8., 2., 119., 9., 97., 0., 0., 3., 1., 5., 3., 1., 19.
            ]
        );
        assert_eq!(trace.current.attempts, 0);
    }
}
