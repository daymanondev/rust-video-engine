"""Validate P3.1 traces and export a shareable Markdown report and numeric CSVs."""
import csv
import math
import re
import sys
from pathlib import Path
from statistics import median

root = Path(sys.argv[1])
out = root / "report"
out.mkdir(exist_ok=True)
runs = (1, 2, 3)
report = ["# P3.1 benchmark measurements", "",
          "All times are milliseconds except preparation. Each aggregate is the median of three per-run values. "
          "Percentiles use the nearest rank. CSVs contain group labels, indices and measurements.", ""]


def check(value, message):
    if not value:
        raise ValueError(message)


def table(title, header, rows):
    report.extend([f"## {title}", "", "| " + " | ".join(header) + " |",
                   "| " + " | ".join(["---"] + ["---:"] * (len(header) - 1)) + " |"])
    for row in rows:
        report.append("| " + " | ".join(f"{x:.2f}" if isinstance(x, float) else str(x)
                                       for x in row) + " |")
    report.append("")


def read(path):
    with path.open() as file:
        return list(csv.DictReader(file))


def quantile(values, pct=95):
    return sorted(values)[math.ceil(len(values) * pct / 100) - 1]


def timing(rows):
    values = [float(r["total_ms"]) for r in rows]
    check(all(math.isfinite(v) and v > 0 for v in values), "Invalid timing")
    return quantile(values, 50), quantile(values), sum(x > 50 for x in values)


def medians(rows):
    return [median(col) for col in zip(*rows)]


def export(name, fields, rows):
    with (out / name).open("w", newline="") as file:
        writer = csv.writer(file, lineterminator="\n")
        writer.writerow(fields)
        writer.writerows(rows)


preparation = []
for mode, name in [("GOP 8", "prepare"), ("All-intra", "intra")]:
    text = (root / f"{name}.txt").read_text()
    check("Verified 3305 frames" in text, "Missing full validation")
    preparation.append([mode, int(re.search(r"edit_bytes=(\d+)", text)[1]),
                        float(re.search(r"([\d.]+) real", text)[1])])
table("One-time preparation", ["Mode", "Bytes", "Seconds"], preparation)

interactions, windows, detail, trace, opening = [], [], [], [], []
modes = ("drag", "release", "cache")
targets = [(1217 * i + 173) % 3300 for i in range(5, 105)]
for key, label in [("before", "P3 original"), ("plain", "P3.1 original"), ("after", "P3.1 GOP 8"), ("final", "P3.1 all-intra")]:
    stats = []
    player = []
    for i in runs:
        path = root / f"{key}-{i}"
        samples = read(path / "samples.csv")
        log = (path / "resource.log").read_text()
        window = (path / "window.txt").read_text()
        check("source 1985 restored" in window and "proxy 1985 presented" in window, "Incomplete smoke test")
        if key in ("after", "final"):
            check(all("Verified lossless edit media" in s for s in [log, window]), "Unexpected fallback")
        else:
            check("Verified lossless edit media" not in log + window, "Unexpected prepared input")
        if key == "final":
            opening.append(float(re.search(r"open_ms=([\d.]+)", log)[1]))
        groups = [[r for r in samples if r["mode"] == mode] for mode in modes]
        check(all(len(g) == 100 for g in groups), "Missing interaction samples")
        check(all([int(r["frame"]) for r in g] == targets for g in groups[:2]), "Unexpected seek order")
        for j, (drag, release, cache) in enumerate(zip(*groups)):
            trace.append([key, i, j + 1, int(drag["frame"]), float(drag["total_ms"]),
                          float(release["total_ms"]), int(cache["frame"]),
                          float(cache["total_ms"]), int(cache["hit"])])
        drag, release, cache = map(timing, groups)
        hits = sum(int(r["hit"]) for r in groups[2])
        stats.append([drag[1], *release, cache[1], hits])
        fields = dict(re.findall(r"(\w+)=([\d.]+)", window))
        rss = int(re.search(r"(\d+)\s+maximum resident set size", window)[1]) / 2**20
        player.append([float(fields["fps"]), float(fields["gaps_p95"]), int(fields["gaps_over_50ms"]), rss])
        detail.append([label, i, *stats[-1][:5], rss])
    interactions.append([label, *medians(stats)])
    fps, gap, _, rss = medians(player)
    windows.append([label, f"{fps:.3f}", gap, sum(p[2] for p in player), rss])
table("Interaction latency", ["Mode", "Drag p95", "Release p50", "Release p95", "Release >50 / 100",
      "Local steps p95", "Hits / 100"], interactions)
table("Windowed playback", ["Mode", "Present calls/s", "Gap p95", "Gaps >50 / 450", "Peak RSS MiB"], windows)
table("Individual runs", ["Mode", "Run", "Drag p95", "Release p50", "Release p95", "Release >50 / 100",
      "Local steps p95", "Peak RSS MiB"], detail)
report.extend([f"Median all-intra open time including integrity checks was {median(opening):.2f} ms. "
               "Preparation and opening are excluded from frame timings.", ""])
export("interactions.csv", ["group", "run", "request", "seek_frame", "drag_ms", "release_ms",
       "step_frame", "step_ms", "step_hit"], trace)
gpu, pairs = [], []
for key, label in [("h264", "H.264"), ("hevc", "HEVC 4K")]:
    stats = []
    for i in runs:
        samples = read(root / f"{key}-{i}" / "surfaces.csv")
        check("maximum RGBA error 0/255" in (root / f"final-{i}/{key}.txt").read_text(), "Check GPU parity")
        groups = [[r for r in samples if r["mode"] == mode] for mode in ("mapped", "native")]
        check(all([int(r["frame"]) for r in g] == list(range(30, 330)) for g in groups), "Unpaired frames")
        for a, b in zip(*groups):
            pairs.append([key, i, int(a["frame"]), float(a["total_ms"]), float(b["total_ms"])])
        stats.append([v for g in groups for v in timing(g)[:2]])
    gpu.append([label, *medians(stats)])
table("VideoToolbox with two Metal input paths", ["Input", "Mapped p50", "Mapped p95",
      "Native p50", "Native p95"], gpu)
export("surfaces.csv", ["input", "run", "frame", "mapped_ms", "native_ms"], pairs)
report.extend(["[Interaction data](interactions.csv) · [Paired Metal timings](surfaces.csv)", "",
               "CSV groups before, plain, after and final correspond to P3 original, P3.1 original, P3.1 GOP 8 and P3.1 all-intra. "
               "Each interaction row combines a far seek and an independent local step at the same ordinal position.", ""])
(out / "measurements.md").write_text("\n".join(report), encoding="utf-8")
print(out / "measurements.md")
