"""Observe the full editor for 100 seconds without edits or repeated media."""

import json
import os
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from p52_report import LIVE, check, load, p95, values, write_csv


def run(source):
    env = dict(os.environ, RVE_DECODER="cpu", LC_ALL="C")
    subprocess.run(["cargo", "build", "--release", "--locked"], check=True)
    engine = "target/release/rust-video-engine"
    Path("bench").mkdir(exist_ok=True)
    root = Path(tempfile.mkdtemp(prefix="continuous-", dir="bench"))
    print(root, flush=True)
    project = root / "long.rvt"
    subprocess.run([engine, "timeline", "demo", project, source, "8", "stack"],
                   check=True, env=env)
    data = json.loads(project.read_text())
    check(data["rate"] == [30, 1], "Use the 30 FPS reference clip")
    # The demo places the final lane at the last possible 300-frame start.
    available = data["tracks"][-1][0]["source"] + 300
    check(available >= 3037, "Need 101 seconds plus seven frames")
    for lane, clips in enumerate(data["tracks"]):
        clips[0].update(source=lane * (available - 3030) // 7, length=3030)
    project.write_text(json.dumps(data))
    memory = []
    with (root / "long.csv").open("w") as csv, (root / "long.log").open("w") as log:
        start = time.monotonic()
        with subprocess.Popen([engine, "timeline", "trace", project, "ui", "3000"],
                              env=env, stdout=csv, stderr=log) as process:
            while True:
                try:
                    code = process.wait(timeout=2)
                    check(code == 0, "Playback failed")
                    break
                except subprocess.TimeoutExpired:
                    ps = subprocess.run(["/bin/ps", "-o", "rss=", "-p", str(process.pid)],
                                        capture_output=True, check=False)
                    if ps.returncode == 0:
                        memory.append(dict(elapsed_s=time.monotonic() - start,
                                           rss_kib=int(ps.stdout)))
    rows, log = load(root / "long", LIVE)
    check("Audio rate=48000" in log and "Metal / Bgra8Unorm" in log, "Wrong output")
    check(len(memory) >= 45, "Missing memory samples")
    prev = 0
    for r in rows:
        check(int(r["lanes"]) == 8 and int(r["frame"]) == prev + int(r["skipped"]) + 1,
              "Missing lane or interval")
        prev = int(r["frame"])
    check(prev >= 3000, "Incomplete playback")
    gaps = values(rows, "gap_ms")
    print(f"FPS {len(rows) * 1000 / sum(gaps):.2f}, skipped {prev - len(rows)}, "
          f"p95 {p95(gaps):.2f} ms, max {max(gaps):.2f} ms")
    print("RSS MiB first / last / max", *(round(v / 1024, 2) for v in
          (memory[0]["rss_kib"], memory[-1]["rss_kib"], max(values(memory, "rss_kib")))))
    write_csv(root / "continuous.csv", rows)
    write_csv(root / "memory.csv", memory)


if __name__ == "__main__":
    run(Path(sys.argv[1]).resolve(strict=True))
