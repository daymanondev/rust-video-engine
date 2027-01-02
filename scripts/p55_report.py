"""Validate macOS UHD playback, replay and VideoToolbox comparisons."""

import csv
from math import isfinite
from pathlib import Path
import re
from statistics import median
import sys

from p5_report import check, p95, write_csv
from p52_report import VERSIONS
from p53_report import resume, table, uhd
from p54_report import memory
from p55_gaps import plot

SERIES = (("derived", 660, 3), ("eclipse", 360, 3),
          ("loop", 1800, 1), ("continuous", 1800, 1))


def trace(folder, source, pair, version, through, backend="cpu"):
    stem = f"{version}-{source}-{pair}" if backend == "cpu" else f"after-vt-{source}"
    run, frames = uhd(folder, pair, version, through=through, stem=stem)
    memory(folder, stem, run)
    log = (folder / (stem + ".log")).read_text()
    packed = re.findall(r"^Prepacked uploads=(\d+)$", log, re.M)
    initial = (folder / "prepack").exists()
    check(len(packed) == int(initial and version == "after"), stem)
    count = int(packed[0]) if packed else 0
    check(count + run["direct"] <= run["uploads"], stem)
    if backend == "vt":
        check(count == 0, stem)
    label = dict(source=source, backend=backend)
    run.update(prepacked=count, prepacked_pct=100 * count / run["uploads"])
    return dict(label, **run), [dict(label, **r) for r in frames]


def group(runs, field, metrics, counts):
    for source in dict.fromkeys(r[field] for r in runs):
        for version in VERSIONS:
            subset = [r for r in runs if r[field] == source and r["build"] == version]
            row = dict(source=source, build=version, runs=len(subset))
            for k in metrics.split():
                row[k] = median(r[k] for r in subset)
            for k in counts.split():
                row[k] = sum(r[k] for r in subset)
            yield row


def replay(folder):
    processes, visits = [], []
    for pair in range(1, 4):
        for version in VERSIONS:
            run, rows = resume(folder, "ref", 0, pair, version)
            stem = f"{version}-ref-0-{pair}"
            memory(folder, stem, run)
            counts = re.findall(r"^Rendered replay frames=(\d+)$",
                                (folder / (stem + ".log")).read_text(), re.M)
            check(len(counts) == 6 and counts[:2] == ["0", "0"], stem)
            for row, count in zip(rows, counts[1:]):
                row["restored"] = int(count)
                check(row["restored"] <= 14, stem)
            run["restored"] = sum(row["restored"] for row in rows)
            processes.append(run)
            visits.extend(rows)
    return processes, visits


def surfaces(folder):
    samples, summary = [], []
    for source in ("derived", "eclipse"):
        log = (folder / (source + ".log")).read_text()
        match = re.search(r"4 frames x 4 rotations, maximum RGBA error ([01])/255", log)
        check(match, source)
        with (folder / source / "surfaces.csv").open() as handle:
            rows = list(csv.DictReader(handle))
        check(len(rows) == 600, source)
        for mode in ("mapped", "native"):
            subset = [r for r in rows if r["mode"] == mode]
            check([int(r["frame"]) for r in subset] == list(range(30, 330)), source)
            times = [float(r["total_ms"]) for r in subset]
            check(all(isfinite(t) and t > 0 for t in times), source)
            samples.extend(dict(source=source, mode=mode, frame=i, total_ms=t)
                           for i, t in enumerate(times, 30))
            summary.append(dict(source=source, mode=mode, median_ms=median(times),
                                p95_ms=p95(times), max_rgba_error=int(match[1])))
    return summary, samples


def report(folder):
    dest = folder / "report"
    dest.mkdir(exist_ok=True)
    runs, frames, vt = [], [], []
    for source, end, pairs in SERIES:
        for pair in range(1, pairs + 1):
            for version in VERSIONS:
                run, data = trace(folder, source, pair, version, end)
                runs.append(run)
                frames.extend(data)
    for source in ("derived", "eclipse"):
        run, data = trace(folder, source, 1, "after", 360, "vt")
        vt.append(run)
        frames.extend(data)
    metrics = ("fps gap_p95_ms prepare_p95_ms decode_max_p95_ms upload_max_p95_ms "
               "direct_pct prepacked_pct process_rss_mib footprint_mib process_cpu_s")
    grouped = list(group(runs, "source", metrics, "skipped long_after_first"))
    sessions, visits = replay(folder)
    resume_summary = list(group(sessions, "source",
                                "first_seek_ms first_motion_ms play_to_motion_ms seek_to_motion_ms "
                                "play_to_15_ms process_rss_mib footprint_mib",
                                "first_skipped skipped restored"))
    transfers, samples = surfaces(folder)
    for name, rows in dict(runs=runs + vt, frames=frames, summary=grouped, resume_runs=sessions,
                           resume=visits, resume_summary=resume_summary,
                           handoff=transfers, handoff_frames=samples).items():
        write_csv(dest / f"{name}.csv", rows)

    series = "initial prepacking" if (folder / "prepack").exists() else "transfer synchronization"
    plot(frames, dest / "gaps.svg", "P5.5 prepack" if (folder / "prepack").exists() else "P5.5")
    lines = [f"# P5.5 measurements · {series}", "", "[Method and limitations](../../p55.md) · "
             "[Process data](runs.csv) · [All intervals](frames.csv) · [Summary](summary.csv)", "",
             "Before is P5.4 and after is P5.5. Times are milliseconds, RSS is the peak in MiB "
             "and CPU is user plus system seconds. Packed and direct are percentages of lane uploads. "
             "Long gaps exceed 25 ms after the first interval.", "",
             "## Eight-track CPU playback", "",
             "The summary uses medians across processes and totals for skips and long gaps.", ""]
    header = "Source|Build|FPS|Skips|Gap p95|Prep p95|Long gaps|Direct %|Packed %|RSS|CPU"
    fields = ("source build fps skipped gap_p95_ms prepare_p95_ms long_after_first "
              "direct_pct prepacked_pct process_rss_mib process_cpu_s")
    table(lines, header, grouped, fields)
    lines += ["![Maximum gaps by timeline second](gaps.svg)", "",
              "Each bar covers 60 source indices, grouped by the index that ended the gap. "
              "An overshoot goes into the last bin. Empty bins have no presentation.", "",
              "### Individual processes", ""]
    table(lines, "Pair|" + header, runs, "pair " + fields)
    lines += ["## Immediate replay on eight HD tracks", "",
              "[Visits](resume.csv) · [Processes](resume_runs.csv) · [Summary](resume_summary.csv)", "",
              "Skips and restored frames cover repeat visits. First Play and repeat Play "
              "measure time to the next picture.", ""]
    table(lines, "Build|First seek|First Play|Repeat Play|Seek to motion|15th|Restored|Skips|RSS",
          resume_summary, "build first_seek_ms first_motion_ms play_to_motion_ms seek_to_motion_ms "
          "play_to_15_ms restored skipped process_rss_mib")
    lines += ["## Eight-track mapped VideoToolbox playback", "",
              "One trace per source through frame 360. The native path below is a separate test.", ""]
    table(lines, header, vt, fields)
    lines += ["## Single-stream VideoToolbox handoff", "",
              "[All paired samples](handoff_frames.csv) · [Summary](handoff.csv)", ""]
    table(lines, "Source|Mode|Median|p95|Max RGBA error out of 255", transfers,
          "source mode median_ms p95_ms max_rgba_error")
    (dest / "measurements.md").write_text("\n".join(lines), encoding="utf-8")
    print(dest)


if __name__ == "__main__":
    report(Path(sys.argv[1]))
