"""Summarize private local P4 runs without copying filenames or media."""
import csv
import filecmp
import math
import re
import sys
import wave
from array import array
from pathlib import Path
from statistics import median

out, work = map(Path, sys.argv[1:])
report = out / "report"
report.mkdir(exist_ok=True)
runs = range(1, 4)


def check(condition, message):
    if not condition:
        raise ValueError(message)


def capture(pattern, text):
    match = re.search(pattern, text)
    check(match, "Missing measurement: " + pattern)
    return [float(value) for value in match.groups()]


def resources(key):
    log = (out / f"{key}.log").read_text()
    wall, user, system = capture(r"([\d.]+) real\s+([\d.]+) user\s+([\d.]+) sys", log)
    rss, = capture(r"(\d+)\s+maximum resident set size", log)
    return log, [wall, user + system, rss / 2**20]


def setup(log, bed):
    values = capture(r"Audio rate=48000 frames=5288000 decode_ms=([\d.]+) peaks_ms=([\d.]+)", log)
    check(f"bed={str(bed).lower()}" in log, "Unexpected background track")
    return values


def pct(values, p):
    return sorted(values)[math.ceil(len(values) * p / 100) - 1]


def sound(name, size):
    with wave.open(str(work / name), "rb") as stream:
        if name == "bed.wav":
            # The cut at 20 s can round by one sample after resampling.
            check(abs(stream.getnframes() - size) <= 1, "Unexpected bed duration")
            size = stream.getnframes()
        check(stream.getparams()[:4] == (2, 2, 48000, size), "Unexpected WAV format")
        samples = array("h", stream.readframes(size))
        check(len(samples) == size * 2, "Incomplete WAV")
        return samples


def verify():
    check(sys.byteorder == "little", "Expected little-endian PCM")
    for kind in ("extract", "mix"):
        for i in (2, 3):
            check(filecmp.cmp(work / f"{kind}-1.wav", work / f"{kind}-{i}.wav",
                               shallow=False), "WAV changed between runs")
    frames = 5288000
    src = array("f", (work / "source.pcm").read_bytes())
    check(len(src) >= frames * 2, "Short reference decode")
    bed = sound("bed.wav", 12 * 48000)
    dry = sound("extract-1.wav", frames)
    wet = sound("mix-1.wav", frames)
    dry_error = wet_error = changed = 0
    for index, (s, a, b) in enumerate(zip(src, dry, wet)):
        ref = s * 32768
        added = bed[index] if index < len(bed) else 0
        mixed = ref * 0.6 + added * 0.2
        dry_error = max(dry_error, abs(a - max(-32768, min(32767, round(ref)))))
        wet_error = max(wet_error, abs(b - max(-32768, min(32767, round(mixed)))))
        changed += abs(b - round(ref * 0.6)) > 1 and index < len(bed)
    check(max(dry_error, wet_error) <= 1 and changed > 0, "PCM mismatch or silent bed")
    return (f"Compared all {frames * 2:,} channel samples per file. Maximum error in PCM16 "
            f"units was {dry_error} for extraction and {wet_error} for the mix. The {len(bed)//2:,}-frame background "
            f"changed {changed:,} channel samples by more than one unit relative to 60% "
            "source gain alone during the first 12 seconds. All three files for each "
            "operation were byte-identical.")


def table(title, labels, rows):
    lines = ["## " + title, "", "| Run | " + " | ".join(labels) + " |",
             "|---|" + "---:|" * len(labels)]
    for key, values in rows:
        check(len(values) == len(labels), "Column count mismatch")
        cells = [f"{v:.3f}" if isinstance(v, float) else str(v) for v in values]
        lines.append(f"| {key} | " + " | ".join(cells) + " |")
    return "\n".join(lines)


def summarize(rows):
    for mode in sorted({key.split("-")[0] for key, _ in rows}):
        values = [v for key, v in rows if key.startswith(mode + "-")]
        rows.append((mode + " median", [median(column) for column in zip(*values)]))


playback, sync, exports, trace = [], [], [], []
fields = "segment step frame rate drift_ms buffer_ms skipped origin_ms seek_ms".split()
for i in runs:
    for version in ("p33", "p4"):
        key = f"{version}-{i}"
        log, costs = resources(key)
        check("source 1985 restored" in log, "Incomplete playback")
        gaps = capture(r"fps=([\d.]+) gaps_p95=([\d.]+)ms gaps_max=([\d.]+)ms gaps_over_50ms=(\d+)", log)
        playback.append((key, gaps + costs + (setup(log, False) if version == "p4" else ["–", "–"])))
    for mode in ("source", "mix"):
        key = f"{mode}-{i}"
        log, costs = resources(key)
        with (out / f"{key}.csv").open() as file:
            reader = csv.DictReader(file)
            check(reader.fieldnames == fields, "Unexpected trace format")
            rows = list(reader)
        check(len(rows) == 360, "Incomplete sync trace")
        for j, row in enumerate(rows):
            segment, step = divmod(j, 90)
            check((int(row["segment"]), int(row["step"])) == (segment, step + 1), "Lost step")
            check(int(row["rate"]) == 48000 and all(math.isfinite(float(x)) for x in row.values()),
                  "Unexpected clock or invalid sample")
            trace.append([mode, i, *row.values()])
        drift = [abs(float(r["drift_ms"])) for r in rows]
        starts = [float(r["origin_ms"]) for r in rows[::90]]
        seeks = [float(r["seek_ms"]) for r in rows[90::90]]
        sync.append((key, [median(drift), pct(drift, 95), max(drift),
                           sum(d > 1000/30 for d in drift), sum(int(r["skipped"]) for r in rows),
                           median(starts), median(seeks), max(seeks)] + costs + setup(log, mode == "mix")))
    for kind in ("extract", "export"):
        key = f"{kind}-{i}"
        log, costs = resources(key)
        check("Stereo PCM rate=48000 frames=5288000" in log, "Incomplete audio export")
        exports.append((key, costs))
for series in (playback, sync, exports):
    summarize(series)
cost_labels = ["Wall s", "CPU s", "RSS MiB"]
audio_labels = cost_labels + ["Decode ms", "Peaks ms"]
sections = [
    "# P4 local measurements",
    "See the [method and limitations](../p4.md) and [individual submissions](sync.csv). "
    "Each median row takes the median of three run values per column. CPU includes user and system time. "
    "RSS is peak process resident memory. All gap, drift, start and seek columns use milliseconds.",
    table("Playback with two rotations and one paused seek",
          ["FPS", "Gap p95", "Max gap", "Over 50 ms"] + audio_labels, playback),
    table("Absolute A/V drift with three playing seeks",
          ["p50", "p95", "Max", "Over 1 frame", "Skipped", "Start p50", "Seek p50", "Max seek"]
          + audio_labels, sync),
    table("WAV extraction and mixed export", cost_labels, exports),
    verify(),
]
with (report / "sync.csv").open("w", newline="") as file:
    writer = csv.writer(file, lineterminator="\n")
    writer.writerow(["mode", "run", *fields])
    writer.writerows(trace)
(report / "measurements.md").write_text("\n\n".join(sections) + "\n")
print(f"Results written to {report}")
