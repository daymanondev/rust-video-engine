//! Compare a cached seek and the following decode with identical lead-in frames.
use anyhow::{Context, Result, ensure};
use rust_video_engine::{
    gpu::{self, Gpu},
    timeline::{Project, video::Compositor},
};
use std::{path::Path, time::Instant};

fn main() -> Result<()> {
    let input = std::env::args_os()
        .nth(1)
        .context("Expected the eight-file HD30 project")?;
    let project = Project::open(Path::new(&input))?;
    ensure!(
        project.tracks.len() == 8 && project.info().frames >= 172,
        "Expected a stack of eight lanes with at least 172 frames"
    );
    let g = Gpu::new(&gpu::instance(), project.info(), None)?;
    let target = g.target(0);
    let view = target.create_view(&Default::default());
    let mut video = Compositor::new(g);
    video.measure = true;
    println!("trial,frame,lanes,cache_hits,prepare_ms,decode_max_ms,upload_max_ms,total_ms");
    for trial in 1..=6 {
        // Match the cycle immediately before the jump to frame 170.
        for frame in (10..=100).chain([170, 171]) {
            let before = video.stats.hits;
            let start = Instant::now();
            let lanes = video.prepare(&project, frame)?;
            let prepare = start.elapsed();
            ensure!(lanes == 8, "Missing visible layer");
            video.draw(&view, project.size, true)?;
            if frame >= 170 {
                let total = start.elapsed();
                let hits = video.stats.hits - before;
                println!(
                    "{trial},{frame},{lanes},{hits},{:.6},{:.6},{:.6},{:.6}",
                    prepare.as_secs_f64() * 1000.,
                    video.stats.decode.as_secs_f64() * 1000.,
                    video.stats.upload.as_secs_f64() * 1000.,
                    total.as_secs_f64() * 1000.
                );
            }
        }
    }
    Ok(())
}
