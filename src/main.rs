mod bench;
mod controls;
mod editor;
mod timeline_cli;
use rust_video_engine::{decode, gpu};
mod player;
use anyhow::{Result, bail};
use std::path::Path;

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [cmd, rest @ ..] if cmd == "dialogue-worker" => {
            rust_video_engine::dialogue::run_worker(rest)
        }
        [cmd] if cmd == "mcp" => rust_video_engine::mcp::serve_stdio(),
        [cmd, rest @ ..] if cmd == "timeline" => timeline_cli::run(rest),
        [cmd, file, out] if cmd == "extract" => {
            export(Path::new(file), None, Path::new(out), [1., 0.])
        }
        [cmd, file, bed, out] if cmd == "mix" => export(
            Path::new(file),
            Some(Path::new(bed)),
            Path::new(out),
            [0.8, 0.2],
        ),
        [cmd, file, bed, out, voice, music] if cmd == "mix" => export(
            Path::new(file),
            Some(Path::new(bed)),
            Path::new(out),
            [voice.parse()?, music.parse()?],
        ),
        [] if std::env::current_exe()?
            .file_name()
            .is_some_and(|n| n == "RustTimeline") =>
        {
            let path = std::env::current_exe()?.with_file_name("../../../demo.rvt");
            editor::run(&path, false)
        }
        [] => {
            let sample = std::env::current_exe()?.with_file_name("../Resources/sample.mp4");
            anyhow::ensure!(
                sample.is_file(),
                "Pass play INPUT, or run the local macOS app"
            );
            player::run(&sample, false)
        }
        [cmd] if cmd == "smoke-bundle" => {
            let sample = std::env::current_exe()?.with_file_name("../Resources/sample.mp4");
            player::run(&sample, true)
        }
        [cmd, file, bed] if cmd == "play" => player::with_bed(Path::new(file), Path::new(bed)),
        [cmd, file] if cmd == "avsync" => player::avsync(Path::new(file), None),
        [cmd, file, bed] if cmd == "avsync" => {
            player::avsync(Path::new(file), Some(Path::new(bed)))
        }
        [cmd, file] if cmd == "play" || cmd == "smoke" => {
            player::run(Path::new(file), cmd == "smoke")
        }
        [cmd, file] if cmd == "pace" => player::pace(Path::new(file)),
        [cmd, file] if cmd == "prepare-compact" => {
            rust_video_engine::exact::prepare_compact(Path::new(file))
        }
        [cmd, file] if cmd == "prepare" => rust_video_engine::exact::prepare(Path::new(file)),
        [cmd, file] if cmd == "gpu" => {
            let mut decoder = decode::Decoder::open(Path::new(file))?;
            let g = gpu::Gpu::new(&gpu::instance(), decoder.info(), None)?;
            let samples = g.profile_render(&decoder.read(0)?)?;
            println!("render_ms");
            for ms in samples {
                println!("{ms:.6}");
            }
            Ok(())
        }
        [cmd, file, out, mode] if cmd == "regions" => {
            bench::regions(Path::new(file), Path::new(out), mode)
        }
        [cmd, file, out] if cmd == "surfaces" => bench::surfaces(Path::new(file), Path::new(out)),
        [cmd, file, out] if cmd == "bench" => bench::bench(Path::new(file), Path::new(out)),
        [cmd, file, out] if cmd == "interaction" => {
            bench::interaction(Path::new(file), Path::new(out))
        }
        [cmd, file, out] if cmd == "verify" => bench::verify(Path::new(file), Path::new(out)),
        [cmd, file, first, n, turn] if cmd == "stream" => {
            bench::stream(Path::new(file), first.parse()?, n.parse()?, turn.parse()?)
        }
        _ => bail!(
            "Usage: rust-video-engine mcp  or  timeline ...  or  extract INPUT OUT.wav  or  mix INPUT BED OUT.wav [SOURCE_GAIN BED_GAIN]  or  regions INPUT OUT_DIR MODE  or  play|avsync INPUT [BED]  or  smoke|pace|gpu|prepare|prepare-compact INPUT  or  bench|verify|interaction|surfaces INPUT OUT_DIR  or  stream INPUT FIRST COUNT QUARTER_TURNS"
        ),
    }
}

fn export(path: &Path, bed: Option<&Path>, out: &Path, gain: [f32; 2]) -> Result<()> {
    use rust_video_engine::audio::{EXPORT_RATE, export_wav};
    let info = decode::Decoder::open(path)?.info();
    let (frames, source) = export_wav(path, bed, info, out, gain)?;
    println!("Stereo PCM rate={EXPORT_RATE} frames={frames} source_frames={source}");
    Ok(())
}
