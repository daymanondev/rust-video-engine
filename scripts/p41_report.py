"""Publish only validated timing and resource numbers from local P4.1 runs."""
import csv
import math
import re
import sys
from pathlib import Path
from statistics import median

out = Path(sys.argv[1])
report = out / "report"
report.mkdir(exist_ok=True)
versions = ("p4", "p41")
names = {"p4": "P4", "p41": "P4.1"}


def check(ok, message):
    if not ok:
        raise ValueError(message)


def numbers(log, pattern):
    match = re.search(pattern, log)
    check(match, f"Missing measurement for {pattern}")
    return [float(x) for x in match.groups()]


def process(key):
    log = (out / f"{key}.log").read_text()
    check("Audio rate=48000 frames=5288000" in log and "Audio disabled" not in log,
          "Expected 48 kHz playback for the full project")
    check(("bed=true" if key.endswith("-mix") else "bed=false") in log,
          "Wrong number of tracks")
    setup, video, audio = numbers(log, r"Startup audio_setup_ms=([\d.]+) first_video_ms=([\d.]+) first_audio_ms=([\d.]+)")
    wall, user, system = numbers(log, r"([\d.]+) real\s+([\d.]+) user\s+([\d.]+) sys")
    rss, = numbers(log, r"(\d+)\s+maximum resident set size")
    data = dict(audio_setup_ms=setup, first_video_ms=video, first_audio_ms=audio,
                rss_mib=rss/2**20, cpu_s=user+system, wall_s=wall)
    if key.startswith("p41-"):
        prime, = numbers(log, r"prebuffer_ms=([\d.]+)")
        scratch, worker = numbers(log, r"scratch_bytes=(\d+) longest_decode_ms=([\d.]+)")
        waits, underruns = numbers(log, r"initial_wait_buffers=(\d+) underrun_buffers=(\d+)")
        data.update(prebuffer_ms=prime, worker_ms=worker, scratch_bytes=int(scratch),
                    wait_buffers=int(waits), underrun_buffers=int(underruns))
    else:
        decode, peaks = numbers(log, r"decode_ms=([\d.]+) peaks_ms=([\d.]+)")
        data.update(decode_ms=decode, peaks_ms=peaks)
    return data, log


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


playback = []
for i in range(1, 7):
    for order, version in enumerate(versions if i % 2 else versions[::-1], 1):
        metrics, text = process(f"{version}-{i}")
        check("source 1985 restored" in text, "Missing exact seek after proxy")
        fps, gap, worst, slow = numbers(text, r"present calls=151 .*fps=([\d.]+) gaps_p95=([\d.]+)ms gaps_max=([\d.]+)ms gaps_over_50ms=(\d+)")
        playback.append(dict(round=i, order=order, version=names[version], **metrics,
                             fps=fps, gap_p95_ms=gap, max_gap_ms=worst, gaps_over_50=int(slow)))

summary = []
for key, label in [("first_video_ms", "First picture (ms)"), ("first_audio_ms", "First audio estimate (ms)"),
                   ("audio_setup_ms", "Audio setup (ms)"), ("rss_mib", "Peak RSS (MiB)"),
                   ("cpu_s", "Process CPU (s)"), ("fps", "FPS"), ("gap_p95_ms", "Gap p95 (ms)")]:
    a, b = [[r[key] for r in playback if r["version"] == version] for version in names.values()]
    old, new = median(a), median(b)
    summary.append([label, old, new, new-old, f"{(new/old-1)*100:+.2f}%", sum(y < x for x, y in zip(a, b))])

raw, sync = [], []
fields = "segment step frame rate drift_ms buffer_ms skipped origin_ms seek_ms".split()
for key in ("p4-source", "p41-source", "p41-mix", "p4-mix",
            "p41-source-2", "p4-source-2", "p4-source-3", "p41-source-3"):
    version, mode, *repeat = key.split("-")
    run = int(repeat[0]) if repeat else 1
    metrics, _ = process(key)
    with (out / f"{key}.csv").open() as file:
        reader = csv.DictReader(file)
        check(reader.fieldnames == fields, "Unexpected sync columns")
        rows = list(reader)
    check(len(rows) == 360, "Incomplete timing trace")
    for j, row in enumerate(rows):
        check(int(row["segment"]) == j//90 and int(row["step"]) == j%90+1 and
              int(row["rate"]) == 48000 and all(math.isfinite(float(x)) for x in row.values()),
              "Invalid clock sample")
        raw.append(dict(version=names[version], mode=mode, run=run, **row))
    offsets = sorted(abs(float(r["drift_ms"])) for r in rows)
    seeks = [float(r["seek_ms"]) for r in rows[90::90]]
    sync.append(dict(version=names[version], mode=mode, run=run, **metrics, drift_p95_ms=offsets[341],
                     max_drift_ms=max(offsets), over_one_frame=sum(x > 1000/30 for x in offsets),
                     skipped=sum(int(r["skipped"]) for r in rows), median_seek_ms=median(seeks)))
save_csv("playback.csv", playback)
save_csv("seeks.csv", sync)
save_csv("sync.csv", raw)
sections = [
    "# P4.1 local measurements",
    "See [method and limitations](../p41.md), [playback data](playback.csv), "
    "[seek processes](seeks.csv) and [individual submissions](sync.csv).",
    "## Median across six fresh launches per version",
    "Changes are P4.1 minus P4, relative to P4. The final column counts the pairs with "
    "a smaller P4.1 value. Higher FPS is preferable up to the 30 fps target.",
    table(["Metric", "P4", "P4.1", "Change", "Relative", "Lower in pairs"], summary),
    "## Playback in execution order",
    "First video and first audio are measured from player launch. Audio setup is a component of startup. "
    "All three times and the frame interval p95 are in milliseconds.",
    table(["Round", "Version", "First video", "First audio", "Audio setup", "Peak RSS MiB", "CPU s", "FPS", "Gap p95"],
          [[r[k] for k in "round version first_video_ms first_audio_ms audio_setup_ms rss_mib cpu_s fps gap_p95_ms".split()] for r in playback]),
    "## Playing seeks",
    "One process per row with 360 offset samples and three seeks. Time columns are in milliseconds. "
    "P4 has no rolling buffer counters. The final two columns count callback buffers waiting for "
    "the initial sample after a start or seek and buffers missed during ongoing playback.",
    table(["Run", "Peak RSS MiB", "Seek p50", "Offset p95", "Max offset", "Over 1 frame", "Skipped", "Waits", "Underruns"],
          [[r["version"] + " " + r["mode"] + " " + str(r["run"])] + [r.get(k, "–") for k in
            "rss_mib median_seek_ms drift_p95_ms max_drift_ms over_one_frame skipped wait_buffers underrun_buffers".split()] for r in sync])
]
(report / "measurements.md").write_text("\n\n".join(sections)+"\n")
print(f"Results written to {report}")
