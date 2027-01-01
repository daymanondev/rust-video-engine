mod bench;
mod controls;
use rust_video_engine::{decode, gpu};
mod player;
use anyhow::{Result, bail};
use std::path::Path;

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.as_slice() {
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
        [cmd, file] if cmd == "play" || cmd == "smoke" => {
            player::run(Path::new(file), cmd == "smoke")
        }
        [cmd, file, out] if cmd == "bench" => bench::bench(Path::new(file), Path::new(out)),
        [cmd, file, out] if cmd == "verify" => bench::verify(Path::new(file), Path::new(out)),
        [cmd, file, first, n, turn] if cmd == "stream" => {
            bench::stream(Path::new(file), first.parse()?, n.parse()?, turn.parse()?)
        }
        _ => bail!(
            "Usage: rust-video-engine play|smoke INPUT  or  bench|verify INPUT OUT_DIR  or  stream INPUT FIRST COUNT QUARTER_TURNS"
        ),
    }
}
