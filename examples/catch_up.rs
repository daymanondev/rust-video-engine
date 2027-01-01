//! Reproduce a forward correction seen in the live eight-track UHD trace.
use anyhow::{Context, Result, ensure};
use rust_video_engine::{
    gpu::{self, Gpu},
    timeline::{Project, video::Compositor},
};
use std::{path::Path, time::Instant};

fn main() -> Result<()> {
    let input = std::env::args_os()
        .nth(1)
        .context("Expected the UHD60 project")?;
    let project = Project::open(Path::new(&input))?;
    ensure!(
        project.tracks.len() == 8 && project.info().frames > 96,
        "Expected eight tracks"
    );
    let g = Gpu::new(&gpu::instance(), project.info(), None)?;
    let target = g.target(0);
    let view = target.create_view(&Default::default());
    let mut video = Compositor::new(g);
    println!("pair,lookahead,from,to,prepare_ms,complete_ms");
    for pair in 1..=3 {
        let order = if pair == 2 {
            [true, false]
        } else {
            [false, true]
        };
        let mut first = None;
        for ahead in order {
            // Start each sample on a fresh set of decoders and caches.
            video = Compositor::new(video.gpu);
            let mut render = |frame| -> Result<(f64, f64)> {
                let start = Instant::now();
                let count = if ahead {
                    video.prepare_playback(&project, frame)?
                } else {
                    video.prepare(&project, frame)?
                };
                let ready = start.elapsed();
                ensure!(count == 8, "Missing visible lane");
                video.draw(&view, project.size, true)?;
                Ok((
                    ready.as_secs_f64() * 1000.,
                    start.elapsed().as_secs_f64() * 1000.,
                ))
            };
            render(59)?;
            let (prepare, total) = render(96)?;
            let pixels = video.gpu.readback(&target)?;
            if let Some(reference) = first {
                ensure!(pixels == reference, "Frame 96 pixels differ");
            }
            first = Some(pixels);
            println!("{pair},{},59,96,{prepare:.6},{total:.6}", u8::from(ahead));
        }
    }
    Ok(())
}
