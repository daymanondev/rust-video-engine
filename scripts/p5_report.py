"""Validate timeline runs and produce shareable, path-free benchmark tables."""

import csv
import math
import re
import sys
from pathlib import Path
from statistics import mean, median

TRACKS = (2, 4, 8)
TARGETS = [233, 41, 260, 10, 183, 63]
FRAMES = "phase,frame,layers,voices,decode_upload_ms,mix_ms,submit_wait_ms,total_ms"
LIVE = "step,frame,gap_ms,skipped"


def check(ok, message):
    if not ok:
        raise ValueError(message)


def p95(values):
    return sorted(values)[math.ceil(0.95 * len(values)) - 1]


def load(prefix, header):
    with prefix.with_suffix(".csv").open() as f:
        reader = csv.DictReader(f)
        check(reader.fieldnames == header.split(","), "Unexpected timing columns")
        rows = list(reader)
    for row in rows:
        for key, value in row.items():
            if key != "phase":
                check(re.fullmatch(r"[0-9]+(?:\.[0-9]+)?", value), "Non-numeric data")
    return rows, prefix.with_suffix(".log").read_text()


def resources(text, name):
    wall, user, system = re.search(
        r"([.\d]+) real\s+([.\d]+) user\s+([.\d]+) sys", text
    ).groups()
    rss = int(re.search(r"(\d+)\s+maximum resident set size", text)[1])
    return {name + "_rss_mib": rss / 2**20, name + "_real_s": float(wall),
            name + "_user_s": float(user), name + "_sys_s": float(system),
            name + "_cpu_s": round(float(user) + float(system), 2)}


def measure(folder, tracks, iteration, fps, frames, live):
    key = {"tracks": tracks, "round": iteration}
    batch, log = load(folder / f"{tracks}-{iteration}", FRAMES)
    window, output = load(folder / f"{tracks}-{iteration}-live", LIVE)
    sequence = ["first"] + ["warmup"] * 14 + ["play"] * 180 + ["seek"] * 6 + ["repeat"] * 6
    check([r["phase"] for r in batch] == sequence, "Wrong phase sequence")
    check([int(r["frame"]) for r in batch] == list(range(195)) + TARGETS * 2,
          "Wrong frame sequence")
    for row in batch:
        check(int(row["voices"]) == int(row["layers"]) == tracks, "Missing track")
        parts = sum(float(row[k]) for k in ("decode_upload_ms", "mix_ms", "submit_wait_ms"))
        check(abs(parts - float(row["total_ms"])) < 0.000003, "Timing mismatch")
        frames.append({**key, **row})

    def series(phase, column="total_ms"):
        return [float(r[column]) for r in batch if r["phase"] == phase]

    times = series("play")
    check(len(window) == 150, "Incomplete preview")
    previous = 0
    gaps = []
    for step, row in enumerate(window, 1):
        frame = int(row["frame"])
        check(int(row["step"]) == step and frame == previous + int(row["skipped"]) + 1,
              "Unexpected preview sequence")
        previous = frame
        gaps.append(float(row["gap_ms"]))
        live.append({**key, **row})
    width, height, scale = re.search(r"Window pixels=(\d+)x(\d+) scale=([.\d]+)", output).groups()
    return {
        **key, "source_fps": fps, "window_width": int(width), "window_height": int(height),
        "scale": float(scale), "device_hz": int(re.search(r"Audio rate=(\d+)", output)[1]),
        "first_ms": float(re.search(r"First composite ms=([.\d]+)", log)[1]),
        "composite_fps": 1000 / mean(times), "play_p50_ms": median(times),
        "play_p95_ms": p95(times), "play_max_ms": max(times),
        "over_budget": sum(t > 1000 / fps for t in times),
        **{name + "_mean_ms": mean(series("play", name + "_ms"))
           for name in ("decode_upload", "mix", "submit_wait")},
        "seek_p50_ms": median(series("seek")), "seek_max_ms": max(series("seek")),
        "repeat_p50_ms": median(series("repeat")), "repeat_max_ms": max(series("repeat")),
        "live_fps": 1000 / mean(gaps), "live_p95_ms": p95(gaps), "live_max_ms": max(gaps),
        "gaps_over_50_ms": sum(t > 50 for t in gaps), "skipped": previous - 150,
        **resources(log, "batch"), **resources(output, "live"),
    }


def write_csv(path, rows):
    with path.open("w", newline="") as f:
        writer = csv.DictWriter(f, fieldnames=list(rows[0]), lineterminator="\n")
        writer.writeheader()
        for row in rows:
            writer.writerow({k: round(v, 6) if isinstance(v, float) else v
                             for k, v in row.items()})


def report(folder, fps):
    check(1 <= fps <= 240, "Invalid frame rate")
    frames, live, runs = [], [], []
    for n in TRACKS:
        for i in range(1, 4):
            runs.append(measure(folder, n, i, fps, frames, live))
    dest = folder / "report"
    dest.mkdir(exist_ok=True)
    for name, rows in [("runs", runs), ("frames", frames), ("live", live)]:
        write_csv(dest / (name + ".csv"), rows)
    summary = []
    for n in TRACKS:
        group = [row for row in runs if row["tracks"] == n]
        summary.append({k: median(r[k] for r in group) for k in runs[0]})
    lines = ["# Timeline measurements", "",
             "Each summary cell is the median of three run values for that track count. "
             "The individual runs below retain spikes and skipped frames.", "",
             "[Run metrics](runs.csv) · [Offscreen frames](frames.csv) · [Window intervals](live.csv)", ""]

    def table(title, rows, headings, keys):
        labels, fields = headings.split("|"), keys.split()
        check(len(labels) == len(fields), "Incorrect table header")
        lines.extend(["## " + title, "", "| " + " | ".join(labels) + " |",
                      "|" + " ---: |" * len(fields)])
        for row in rows:
            cells = [str(row[k]) if isinstance(row[k], int) else f"{row[k]:.3f}" for k in fields]
            lines.append("| " + " | ".join(cells) + " |")
        lines.append("")

    table("Full-canvas playback", summary,
          "Tracks|First composite ms|FPS|p50 ms|p95 ms|Peak RSS MiB",
          "tracks first_ms composite_fps play_p50_ms play_p95_ms batch_rss_mib")
    table("Mean time per composite", summary,
          "Tracks|Decode and queue uploads ms|Mix ms|Submit and wait ms",
          "tracks decode_upload_mean_ms mix_mean_ms submit_wait_mean_ms")
    table("Audio-paced preview", summary,
          "Tracks|FPS|Gap p95 ms|Peak RSS MiB|CPU seconds",
          "tracks live_fps live_p95_ms live_rss_mib live_cpu_s")
    table("Offscreen runs", runs,
          "Tracks|Run|First ms|FPS|p95 ms|Max ms|Over budget|RSS MiB",
          "tracks round first_ms composite_fps play_p95_ms play_max_ms over_budget batch_rss_mib")
    table("Six seeks per pass, in milliseconds", runs,
          "Tracks|Run|First p50|First max|Repeat p50|Repeat max",
          "tracks round seek_p50_ms seek_max_ms repeat_p50_ms repeat_max_ms")
    table("Window runs", runs,
          "Tracks|Run|FPS|Gap p95 ms|Max ms|Gaps >50 ms|Skipped|RSS MiB|CPU seconds",
          "tracks round live_fps live_p95_ms live_max_ms gaps_over_50_ms skipped live_rss_mib live_cpu_s")
    lines.append(f"Each run measures 180 steady composites against a {1000 / fps:.3f} ms "
                 "source frame budget and 150 window presentation intervals. RSS is the "
                 "process peak. CPU seconds include startup and shutdown.")
    (dest / "measurements.md").write_text("\n".join(lines) + "\n")
    print(dest)


if __name__ == "__main__":
    root = Path(sys.argv[1])
    report(root, float((root / "fps.txt").read_text()))
