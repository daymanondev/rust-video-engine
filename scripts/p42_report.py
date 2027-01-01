"""Publish only validated timing and resource numbers from local P4.2 runs."""
import csv
import math
import re
import sys
from pathlib import Path
from statistics import median

out = Path(sys.argv[1])
report = out / "report"
report.mkdir(exist_ok=True)
versions = ("p41", "p42")
names = {"p41": "P4.1", "p42": "P4.2"}


def check(ok, message):
    if not ok:
        raise ValueError(message)


def numbers(log, pattern):
    match = re.search(pattern, log)
    check(match, f"Missing measurement for {pattern}")
    return [float(x) for x in match.groups()]


def save_csv(name, rows):
    fields = list(dict.fromkeys(k for row in rows for k in row))
    with (report / name).open("w", newline="") as file:
        writer = csv.DictWriter(file, fields, lineterminator="\n")
        writer.writeheader()
        for row in rows:
            writer.writerow({k: f"{v:.6f}" if isinstance(v, float) else v for k, v in row.items()})


def table(labels, rows):
    lines = ["| " + " | ".join(labels) + " |", "|---|" + "---:|" * (len(labels)-1)]
    for row in rows:
        check(len(row) == len(labels), "Table width changed")
        values = [f"{v:.3f}" if isinstance(v, float) else str(v) for v in row]
        lines.append("| " + " | ".join(values) + " |")
    return "\n".join(lines)


def process(key):
    log = (out / f"{key}.log").read_text()
    wall, user, system = numbers(log, r"([\d.]+) real\s+([\d.]+) user\s+([\d.]+) sys")
    rss, = numbers(log, r"(\d+)\s+maximum resident set size")
    return log, dict(wall_s=wall, user_s=user, system_s=system, cpu_s=user+system, rss_mib=rss/2**20)


def playback(key):
    log, data = process(key)
    check("Audio rate=48000 frames=5288000" in log and "Audio disabled" not in log,
          "Expected 48 kHz playback for the full project")
    check(("bed=true" if key.endswith("-mix") else "bed=false") in log, "Track mismatch")
    setup, video, audio = numbers(log, r"Startup audio_setup_ms=([\d.]+) first_video_ms=([\d.]+) first_audio_ms=([\d.]+)")
    scratch, worker = numbers(log, r"scratch_bytes=(\d+) longest_decode_ms=([\d.]+)")
    waits, underruns = numbers(log, r"initial_wait_buffers=(\d+) underrun_buffers=(\d+)")
    data.update(audio_setup_ms=setup, first_video_ms=video, first_audio_ms=audio,
                scratch_bytes=int(scratch), worker_ms=worker,
                wait_buffers=int(waits), underrun_buffers=int(underruns))
    return log, data


def compare(rows, key, label):
    a, b = [[r[key] for r in rows if r["version"] == version] for version in names.values()]
    check(len(a) == len(b) == 6, "Expected six pairs")
    old, new = median(a), median(b)
    return [label, old, new, f"{(new/old-1)*100:+.2f}%", sum(y < x for x, y in zip(a, b))]


def cells(rows, keys):
    return [[r[k] for k in keys.split()] for r in rows]


window, work, traces, seeks = [], [], [], []
for i in range(1, 7):
    for order, version in enumerate(versions if i % 2 else versions[::-1], 1):
        identity = dict(round=i, order=order, version=names[version])
        text, metrics = playback(f"{version}-{i}")
        check("source 1985 restored" in text, "Incomplete seek")
        fps, gap, worst, slow = numbers(text, r"present calls=151 .*fps=([\d.]+) gaps_p95=([\d.]+)ms gaps_max=([\d.]+)ms gaps_over_50ms=(\d+)")
        window.append(dict(**identity, **metrics, fps=fps, gap_p95_ms=gap, max_gap_ms=worst,
                           gaps_over_50=int(slow), scratch_mib=metrics["scratch_bytes"]/2**20))
        for job in ("probe", "extract", "export"):
            log, data = process(f"{version}-{job}-{i}")
            if job == "probe":
                sizes = re.findall(r"scratch_bytes=(\d+)", log)
                check(sizes == [str(metrics["scratch_bytes"])]*5, "Preview cache size changed")
            else:
                check("Stereo PCM rate=48000 frames=5288000" in log, "Incomplete WAV")
            work.append(dict(**identity, job=job, **data))

fields = "segment step frame rate drift_ms buffer_ms skipped origin_ms seek_ms".split()
for key in ("p41-source", "p42-source", "p42-mix", "p41-mix", "p41-stall", "p42-stall"):
    version, mode = key.split("-")
    log, metrics = playback(key)
    if mode == "stall":
        check("Injected stall after frame 112" in log, "Unexpected stall position")
    with (out / f"{key}.csv").open() as file:
        reader = csv.DictReader(file)
        check(reader.fieldnames == fields, "Unexpected sync columns")
        rows = list(reader)
    check(len(rows) == 360, "Incomplete trace")
    for j, row in enumerate(rows):
        check(int(row["segment"]) == j//90 and int(row["step"]) == j%90+1 and
              int(row["rate"]) == 48000 and all(math.isfinite(float(x)) for x in row.values()),
              "Invalid clock sample")
        traces.append(dict(version=names[version], mode=mode, **row))
    offsets = sorted(abs(float(r["drift_ms"])) for r in rows)
    seek = [float(r["seek_ms"]) for r in rows[90::90]]
    seeks.append(dict(version=names[version], mode=mode, **metrics, drift_p95_ms=offsets[341],
                      max_drift_ms=max(offsets), over_frame=sum(x > 1000/30 for x in offsets),
                      skipped=sum(int(r["skipped"]) for r in rows), median_seek_ms=median(seek)))

save_csv("playback.csv", window)
save_csv("audio.csv", work)
save_csv("seeks.csv", seeks)
save_csv("sync.csv", traces)
summary = [compare(window, key, label) for key, label in [
    ("cpu_s", "Player CPU (s)"), ("rss_mib", "Player peak RSS (MiB)"),
    ("first_video_ms", "First picture (ms)"), ("first_audio_ms", "First audio estimate (ms)"),
    ("worker_ms", "Audio worker (ms)"), ("scratch_mib", "Preview scratch (MiB)"),
    ("fps", "FPS"), ("gap_p95_ms", "Frame interval p95 (ms)")]]
for job, name in [("probe", "Five cache builds"), ("extract", "Extract"), ("export", "Mix")]:
    subset = [r for r in work if r["job"] == job]
    for key, unit in [("cpu_s", "CPU (s)"), ("wall_s", "wall (s)"), ("rss_mib", "peak RSS (MiB)")]:
        summary.append(compare(subset, key, f"{name} {unit}"))
sections = [
    "# P4.2 local measurements",
    "See [method and caveats](../p42.md), [paired launches](playback.csv), [audio processes](audio.csv), "
    "[seek processes](seeks.csv) and [all 2,160 offsets](sync.csv).",
    "## Six paired processes per workload",
    "Change compares medians relative to P4.1. The last column counts pairs where P4.2 was lower. "
    "FPS targets 30. CPU sums user and system time. RSS is the process peak. Cache builds run "
    "without a window or device. Each probe process builds the complete cache five times. "
    "The extract and mix processes each export one project-length WAV.",
    table(["Metric", "P4.1", "P4.2", "Change", "Lower in pairs"], summary),
    "## Player launches in measurement order",
    table(["Round", "Version", "CPU s", "Peak MiB", "First picture ms", "Worker ms", "FPS", "Gap p95 ms", "Underruns"],
          cells(window, "round version cpu_s rss_mib first_video_ms worker_ms fps gap_p95_ms underrun_buffers")),
    "## Playback through seeks",
    "Each row represents one fresh process and 360 offset measurements. The two stall rows "
    "include an intentional 72 ms delay after frame 112. Time columns are in milliseconds. "
    "Waits count callback buffers pending the initial sample after starting or seeking. "
    "Underruns count later callback buffers that could not read PCM.",
    table(["Version", "Mode", "Seek p50", "Offset p95", "Max offset", "Over 1 frame", "Skipped", "Waits", "Underruns"],
          cells(seeks, "version mode median_seek_ms drift_p95_ms max_drift_ms over_frame skipped wait_buffers underrun_buffers")),
]
(report / "measurements.md").write_text("\n\n".join(sections)+"\n")
print(f"Results written to {report}")
