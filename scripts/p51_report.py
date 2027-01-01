"""Validate paired timeline measurements and export numerical evidence only."""

import re
import sys
from pathlib import Path
from statistics import median

from p5_report import FRAMES, LIVE, TARGETS, TRACKS, check, load, measure, resources, write_csv

VERSIONS = ("P5", "P5.1")


def paired(folder):
    fps = float((folder / "fps.txt").read_text())
    check(1 <= fps <= 240, "Invalid source FPS")
    runs, frames, live = [], [], []
    configs = set()
    for n in TRACKS:
        for i in range(1, 4):
            for v in VERSIONS:
                samples, window = [], []
                row = measure(folder / v, n, i, fps, samples, window)
                configs.add(tuple(row[k] for k in ("window_width", "window_height", "scale", "device_hz")))
                hits, ram, disk = 0, 0, 0
                if v == "P5.1":
                    log = (folder / v / f"{n}-{i}.log").read_text()
                    counts = re.search(r"Seek cache hits=(\d+) resident_bytes=(\d+) scratch_bytes=(\d+)", log)
                    check(counts, "Missing seek history counters")
                    hits, ram, disk = map(int, counts.groups())
                    check(ram <= 32 << 20 and disk <= 192 << 20, "Cache exceeds budget")
                runs.append({"version": v, **row, "cache_hits": hits,
                             "cache_yuv_bytes": ram, "cache_disk_bytes": disk})
                frames.extend({"version": v, **sample} for sample in samples)
                live.extend({"version": v, **sample} for sample in window)
    check(len(configs) == 1, "Window or audio settings changed between runs")
    return runs, frames, live


def dragging(folder):
    summary, samples = [], []
    for n in TRACKS:
        for mode in ("source", "proxy"):
            key = {"tracks": n, "mode": mode}
            data, log = load(folder / f"{mode}-{n}", "phase,frame,layers,proxy_clips,total_ms")
            check([r["phase"] for r in data] == ["first"] + ["drag"] * 5 + ["burst", "release"],
                  "Invalid scrub sequence")
            check([int(r["frame"]) for r in data] == TARGETS + [127, 127], "Stale scrub frame")
            for row in data:
                expected = n if mode == "proxy" and row["phase"] != "release" else 0
                check(int(row["layers"]) == n and int(row["proxy_clips"]) == expected,
                      "Wrong scrub layer count or media type")
                samples.append({**key, **row})
            times = [float(r["total_ms"]) for r in data]
            summary.append({**key, "first_ms": times[0], "drag_p50_ms": median(times[1:6]),
                            "burst_ms": times[6], "release_ms": times[7], **resources(log, "scrub")})
    return summary, samples


def report(folder):
    runs, frames, live = paired(folder)
    scrub, samples = dragging(folder)
    dest = folder / "report"
    dest.mkdir(exist_ok=True)
    proxy_seconds = resources((folder / "proxy.log").read_text(), "build")["build_real_s"]
    proxy_bytes = int((folder / "proxy_bytes.txt").read_text())
    for name, rows in [("runs", runs), ("frames", frames), ("live", live),
                       ("scrub", samples), ("scrub_runs", scrub)]:
        write_csv(dest / (name + ".csv"), rows)
    if (folder / "grid.csv").exists():
        data, _ = load(folder / "grid", LIVE)
        check(len(data) == 150, "Incomplete grid run")
        previous = 0
        for step, row in enumerate(data, 1):
            check(int(row["step"]) == step and int(row["frame"]) == previous + int(row["skipped"]) + 1,
                  "Unexpected grid sequence")
            previous = int(row["frame"])
        write_csv(dest / "grid.csv", data)
    # An optional separate diagnostic, excluded from the paired comparison.
    if (folder / "8-vt.csv").exists():
        pilot = []
        for n in TRACKS:
            data, _ = load(folder / f"{n}-vt", FRAMES)
            check([r["phase"] for r in data] == ["first"] + ["warmup"] * 14 +
                  ["play"] * 180 + ["seek"] * 6 + ["repeat"] * 6, "Invalid pilot")
            check([int(r["frame"]) for r in data] == list(range(195)) + TARGETS * 2,
                  "Unexpected pilot sequence")
            for r in data:
                check(int(r["layers"]) == int(r["voices"]) == n, "Missing pilot track")
                pilot.append({"tracks": n, **r})
        write_csv(dest / "vt_pilot.csv", pilot)
    summary = []
    changes = []
    for n in TRACKS:
        for v in VERSIONS:
            group = [r for r in runs if r["tracks"] == n and r["version"] == v]
            row = {"version": v, "tracks": n}
            for k in group[0]:
                if k not in ("version", "tracks", "round"):
                    agg = sum if k in ("skipped", "over_budget", "gaps_over_50_ms") else median
                    if k.endswith("_max_ms"):
                        agg = max
                    row[k] = agg(r[k] for r in group)
            summary.append(row)
        base, current = summary[-2:]
        fields = ("first_ms", "seek_p50_ms", "repeat_p50_ms", "composite_fps",
                  "live_fps", "live_rss_mib", "batch_rss_mib", "live_cpu_s")
        changes.append({"tracks": n, **{k: (current[k] / base[k] - 1) * 100 for k in fields}})

    lines = [
        "# P5.1 paired measurements", "",
        "[Processes](runs.csv) · [Full-resolution frames](frames.csv) · [Window intervals](live.csv) · "
        "[Scrub samples](scrub.csv) · [Scrub processes](scrub_runs.csv)", "",
        "For each version and track count, the summary uses the median of three run values. "
        "Skipped frames and over-budget counts are totals. Maxima cover all three runs. "
        "A seek value is the median of the three within-run medians.", "",
    ]

    def table(title, rows, labels, keys):
        columns = labels.split("|")
        fields = keys.split()
        check(len(columns) == len(fields), "Incorrect header")
        lines.extend(["## " + title, "", "| " + " | ".join(columns) + " |",
                      "|" + " ---: |" * len(columns)])
        for row in rows:
            cells = [f"{row[k]:.3f}" if isinstance(row[k], float) else str(row[k]) for k in fields]
            lines.append("| " + " | ".join(cells) + " |")
        lines.append("")

    table("Relative change in percent, P5.1 versus P5", changes,
          "Tracks|First|Seek|Repeat|Offscreen FPS|Preview FPS|Preview RSS|Batch RSS|Preview CPU",
          "tracks first_ms seek_p50_ms repeat_p50_ms composite_fps live_fps live_rss_mib batch_rss_mib live_cpu_s")
    lines.extend(["Each percentage is 100 × (P5.1 / P5 − 1). Negative times and memory changes "
                  "indicate reductions. Positive FPS changes indicate higher throughput.", ""])
    table("Offscreen summary", summary,
          "Version|Tracks|First ms|Seek ms|Repeat ms|FPS|Frame p95 ms|Over budget|Peak RSS MiB",
          "version tracks first_ms seek_p50_ms repeat_p50_ms composite_fps play_p95_ms over_budget batch_rss_mib")
    table("Window summary", summary,
          "Version|Tracks|FPS|Gap p95 ms|Max ms|Gaps >50 ms|Skipped|Peak RSS MiB|CPU seconds",
          "version tracks live_fps live_p95_ms live_max_ms gaps_over_50_ms skipped live_rss_mib live_cpu_s")
    table("Scrub sessions on P5.1", scrub,
          "Tracks|Input|First ms|Drag p50 ms|Burst ms|Release ms|Peak RSS MiB",
          "tracks mode first_ms drag_p50_ms burst_ms release_ms scrub_rss_mib")
    lines.extend([f"Proxy preparation took {proxy_seconds:.2f} seconds and produced {proxy_bytes:,} bytes. "
                  "One session per mode and track count. Each drag median covers five requests. "
                  "The final request always uses the original file.", ""])
    table("Individual offscreen runs", runs,
          "Tracks|Round|Version|First ms|Seek ms|Repeat ms|FPS|Max play ms|Cache hits|Scratch bytes",
          "tracks round version first_ms seek_p50_ms repeat_p50_ms composite_fps play_max_ms cache_hits cache_disk_bytes")
    table("Individual preview runs", runs,
          "Tracks|Round|Version|FPS|Gap p95 ms|Max gap ms|Skipped|Peak RSS MiB|CPU seconds",
          "tracks round version live_fps live_p95_ms live_max_ms skipped live_rss_mib live_cpu_s")
    lines.append("A cache hit counts one source lane. Process RSS includes initialization and teardown. "
                 "Scratch bytes measure packed seek history at the end of the offscreen run.")
    (dest / "measurements.md").write_text("\n".join(lines) + "\n")
    print(dest)


if __name__ == "__main__":
    report(Path(sys.argv[1]))
