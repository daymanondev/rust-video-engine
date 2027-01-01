"""Instrument private git archives only, after saving the unmodified binaries."""
from pathlib import Path
import sys

root = Path(sys.argv[1])
if root.resolve().parent.parent != Path(".local").resolve() or (root / ".git").exists():
    raise SystemExit("Expected a disposable archive under .local")
player = root / "src/player.rs"
code = player.read_text()
marker = "        self.previous = frame;"
if code.count(marker) != 1:
    raise SystemExit("Expected one sync trace insertion point")
player.write_text(code.replace(marker, """
        if self.segment == 2 && self.count == 71 {
            std::thread::sleep(std::time::Duration::from_millis(72));
            eprintln!("Injected stall after frame {frame}");
        }
""" + marker))
# Give the benchmark binary access to the same internal preview cache.
audio = root / "src/audio/mod.rs"
audio.write_text(audio.read_text() + "\npub use stream::Preview;\n")
stream = root / "src/audio/stream.rs"
stream.write_text(stream.read_text().replace("pub(super) struct Preview", "pub struct Preview"))
binary = root / "src/bin/audio_probe.rs"
binary.parent.mkdir(exist_ok=True)
binary.write_text("""
use rust_video_engine::audio::{BINS, Preview};
use std::{path::Path, time::{Duration, Instant}};

fn main() -> anyhow::Result<()> {
    let path=std::env::args_os().nth(1).unwrap();
    for _ in 0..5 {
        let mut bins=vec![[0.;2];BINS];
        let start=Instant::now();
        let track=Preview::open(Path::new(&path),None,48000,5288000)?.unwrap();
        while !track.peaks(&mut bins) {
            anyhow::ensure!(!track.failed() && start.elapsed()<Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(1));
        }
        std::hint::black_box(&bins);
    }
    Ok(())
}
""")
