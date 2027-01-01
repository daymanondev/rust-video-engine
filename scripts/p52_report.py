"""Validate numeric evidence before writing any public timeline measurements."""

import re
import sys
from pathlib import Path
from statistics import median

from p5_report import check, load, p95, resources, write_csv

LIVE = ("frame,skipped,lanes,attempts,gap_ms,wake_ms,prepare_ms,decode_max_ms,"
        "upload_max_ms,other_ms,acquire_ms,video_ms,panel_ms,present_ms,late_ms")
STAGES = ("frame,lanes,decode_max_ms,upload_max_ms,prepare_ms,flush_ms,"
          "video_wait_ms,panel_wait_ms")
SOAK = "cycle,play_ms,skipped,rss_kib,cache_bytes,scratch_bytes"
VERSIONS = ("before", "after")
SETS = ("ref", "hd30", "hd60", "uhd30", "uhd60")
PARTS = ("wake", "prepare", "other", "acquire", "video", "panel", "present")


def cases():
    for kind in SETS:
        for n in (2, 4, 8):
            repetitions = 3 if kind == "ref" or (kind == "uhd60" and n == 8) else 1
            for i in range(1, repetitions + 1):
                for version in VERSIONS:
                    yield kind, n, i, version, "ui"
                if n == 8 and (kind == "ref" or (i == 1 and kind in ("hd30", "uhd60"))):
                    yield kind, n, i, "after", "video"


def values(rows, key):
    return [float(r[key]) for r in rows]


def live(folder, case):
    kind, n, i, version, mode = case
    stem = f"{version}-{kind}-{n}-{mode}-{i}"
    label = dict(source=kind, tracks=n, trial=i, build=version, mode=mode)
    fps = 60 if kind.endswith("60") else 30
    end = 150 if kind == "ref" else fps * 3
    rows, log = load(folder / stem, LIVE)
    config = re.search(r"Window pixels=(\d+x\d+ scale=[.\d]+)", log)
    check(config and "Audio rate=48000" in log and "Metal / Bgra8Unorm" in log, stem)
    prev = 0
    for r in rows:
        check(prev < end and int(r["frame"]) == prev + int(r["skipped"]) + 1, stem)
        check(int(r["lanes"]) == n and int(r["attempts"]) >= 1, stem)
        accounted = sum(float(r[k + "_ms"]) for k in PARTS)
        check(abs(accounted - float(r["gap_ms"])) < 0.00002, stem)
        prev = int(r["frame"])
    check(prev >= end and len(rows) >= 2, stem)
    gaps = values(rows, "gap_ms")
    skips = sum(int(r["skipped"]) for r in rows)
    check(prev == skips + len(rows), stem)
    run = dict(label, intervals=len(rows), last_frame=prev,
               fps=1000 * len(rows) / sum(gaps), skipped=skips,
               first_skipped=int(rows[0]["skipped"]), first_ms=gaps[0],
               first_wake_ms=float(rows[0]["wake_ms"]),
               p95_ms=p95(gaps), max_ms=max(gaps),
               later_max_ms=max(gaps[1:]), over_1_5x=sum(g > 1500 / fps for g in gaps),
               later_over_1_5x=sum(g > 1500 / fps for g in gaps[1:]),
               **resources(log, "process"))
    for key in ("prepare", "decode_max", "upload_max", "video", "panel", "late"):
        samples = values(rows, key + "_ms")
        run[key + "_p50_ms"] = median(samples)
        run[key + "_p95_ms"] = p95(samples)
    return run, [dict(label, **r) for r in rows], config[1]


def stages(folder):
    raw, summary = [], []
    for kind, n in (("ref", 2), ("ref", 4), ("ref", 8), ("hd30", 8), ("uhd60", 8)):
        for version in VERSIONS:
            stem = f"{version}-{kind}-{n}-stages"
            rows, log = load(folder / stem, STAGES)
            check(len(rows) == 100 and "Metal / Rgba8Unorm" in log, stem)
            label = dict(source=kind, tracks=n, build=version)
            for i, r in enumerate(rows):
                check(int(r["lanes"]) == n and int(r["frame"]) == i, stem)
                raw.append(dict(label, **r))
            kept = rows[10:]
            result = dict(label)
            for key in STAGES.split(",")[2:]:
                result[key] = median(values(kept, key))
            # Flush includes an additional submit and a forced completion.
            result["ready_ms"] = median(float(r["prepare_ms"]) + float(r["flush_ms"]) for r in kept)
            summary.append(result)
    return raw, summary


def soak(folder):
    rows, log = load(folder / "soak", SOAK)
    check(len(rows) == 40 and "Audio rate=48000" in log, "Incomplete edit soak")
    for i, r in enumerate(rows, 1):
        check(int(r["cycle"]) == i and int(r["rss_kib"]) > 0, "Missing RSS")
        check(int(r["cache_bytes"]) <= 32 << 20, "Excess history")
        check(int(r["scratch_bytes"]) <= 192 << 20, "Excess scratch")
    result = re.search(r"(\d+) leaks for (\d+) total leaked bytes", log)
    check(result, "Missing leaks result")
    return rows, result.groups(), "not debuggable" in log


def show(lines, headers, rows):
    lines.append("| " + " | ".join(headers) + " |")
    lines.append("| " + " | ".join(["---"] + ["---:"] * (len(headers) - 1)) + " |")
    for row in rows:
        lines.append("| " + " | ".join(f"{v:.2f}" if isinstance(v, float) else str(v)
                                       for v in row) + " |")
    lines.append("")


def summaries(runs):
    for kind in SETS:
        for n in (2, 4, 8):
            groups = [[r for r in runs if r["source"] == kind and r["tracks"] == n
                       and r["mode"] == "ui" and r["build"] == ver] for ver in VERSIONS]
            row = [kind, n, len(groups[0])]
            for key in ("fps", "skipped", "prepare_p50_ms", "p95_ms", "process_rss_mib"):
                compare = sum if key == "skipped" else median
                pair = [compare(r[key] for r in g) for g in groups]
                row.append(" → ".join(f"{v:.2f}" if isinstance(v, float) else str(v) for v in pair))
            yield row


def report(folder):
    runs, frames, configs = [], [], set()
    for case in cases():
        run, data, config = live(folder, case)
        configs.add(config)
        runs.append(run)
        frames.extend(data)
    check(len(configs) == 1, "Inconsistent window dimensions")
    raw, isolated = stages(folder)
    cycles, (leaks, leaked), restricted = soak(folder)
    lines = ["# P5.2 measurements", "", "[Methods and limitations](../p52.md) · "
             "[Runs](runs.csv) · [Window intervals](frames.csv) · "
             "[Serialized passes](stages.csv) · [Edit cycles](soak.csv)", "",
             f"Window {configs.pop()}. All {len(runs)} window runs and {len(frames):,} "
             "presentation intervals are included. Before uses the P5.1 playback path "
             "with tracing. After uses P5.2.", "", "## Full editor", "",
             "Before → after. Values are medians of per-run statistics, except skipped "
             "pictures, which are summed. Each pair uses the same project. "
             "The first presentation interval counts toward every figure below.", ""]
    show(lines, ["Source", "Tracks", "Pairs", "FPS", "Skipped", "Prepare p50 ms",
                 "Gap p95 ms", "Peak RSS MiB"], summaries(runs))
    lines.extend(["## Window runs", "", "Video mode omits panel drawing while reserving "
                  "the same viewport. Later max excludes just the first interval. "
                  "Long gaps exceed 1.5 frame periods, including startup.", ""])
    show(lines, ["Source", "Tracks", "Run", "Build", "Mode", "FPS", "First ms", "Later max ms",
                 "Long gaps", "Skipped", "CPU s", "Peak MiB"],
         ([r[k] for k in ("source", "tracks", "trial", "build", "mode", "fps", "first_ms",
                          "later_max_ms", "over_1_5x", "skipped", "process_cpu_s", "process_rss_mib")]
          for r in runs))
    lines.extend(["## Serialized phases", "", "Medians in milliseconds over frames 10–99. "
                  "Decode and upload are per-frame worker maxima. Ready combines prepare "
                  "and flush before taking the median. Each render pass waits for completion.", ""])
    show(lines, ["Source", "Tracks", "Build", "Decode", "Upload", "Prepare", "Flush",
                 "Video", "Panel", "Ready"], (r.values() for r in isolated))
    lines.extend(["## Repeated edits", "", "One eight-file HD30 session. "
                  f"The exit scan reported {leaks} leaks and {leaked} leaked bytes. "
                  + ("macOS restricted process inspection. " if restricted else "")
                  + "A short scan cannot rule out longer-term growth.", ""])
    show(lines, ["Cycles", "Median RSS MiB", "Max RSS MiB", "Max YUV MiB", "Max scratch MiB", "Skipped"],
         ([f"{i+1}–{i+10}", median(values(part, "rss_kib")) / 1024,
           max(values(part, "rss_kib")) / 1024, max(values(part, "cache_bytes")) / 2**20,
           max(values(part, "scratch_bytes")) / 2**20, sum(int(r["skipped"]) for r in part)]
          for i in range(0, 40, 10) for part in [cycles[i:i+10]]))
    dest = folder / "report"
    dest.mkdir(exist_ok=True)
    for name, data in (("runs", runs), ("frames", frames), ("stages", raw), ("soak", cycles)):
        write_csv(dest / f"{name}.csv", data)
    (dest / "measurements.md").write_text("\n".join(lines), encoding="utf-8")
    print(dest)


if __name__ == "__main__":
    report(Path(sys.argv[1]))
