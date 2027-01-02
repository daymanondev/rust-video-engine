"""Validate the paired P5.3 traces and export path-free Markdown and CSV."""

import re
import sys
from pathlib import Path
from statistics import median

from p5_report import check, load, p95, resources, write_csv
from p52_report import LIVE, PARTS, SOAK, VERSIONS, show, values

RESUME = ("trial,hits,seek_ms,dwell_ms,play_to_target_ms,play_to_motion_ms,"
          "seek_to_motion_ms,next_frame,later_max_ms,play_to_15_ms,skipped")


def read(folder, stem, header):
    rows, log = load(folder / stem, header)
    check("Metal / Bgra8Unorm" in log and "Audio rate=48000" in log, stem)
    check("Window pixels=2000x1640 scale=2" in log, stem)
    return rows, log, resources(log, "process")


def resume(folder, source, delay, trial, version):
    stem = f"{version}-{source}-{delay}-{trial}"
    label = dict(source=source, delay_ms=delay, pair=trial, build=version)
    rows, _, usage = read(folder, stem, RESUME)
    check(len(rows) == 5, stem)
    for i, r in enumerate(rows):
        check(int(r["trial"]) == i + 1 and int(r["hits"]) == (8 if i else 0), stem)
        check(int(r["next_frame"]) >= 171 and int(r["skipped"]) >= int(r["next_frame"]) - 171, stem)
        check(float(r["dwell_ms"]) + 0.1 >= delay, stem)
        total = sum(float(r[k]) for k in ("seek_ms", "dwell_ms", "play_to_motion_ms"))
        check(abs(total - float(r["seek_to_motion_ms"])) < 0.00001, stem)
        check(float(r["play_to_target_ms"]) <= float(r["play_to_motion_ms"])
              <= float(r["play_to_15_ms"]), stem)
    repeated = rows[1:]
    summary = dict(label, first_seek_ms=float(rows[0]["seek_ms"]),
                   first_motion_ms=float(rows[0]["play_to_motion_ms"]),
                   first_skipped=int(rows[0]["skipped"]), **usage)
    for key in ("seek_ms", "play_to_target_ms", "play_to_motion_ms",
                "seek_to_motion_ms", "play_to_15_ms"):
        summary[key] = median(values(repeated, key))
    summary["later_max_ms"] = max(values(repeated, "later_max_ms"))
    summary["skipped"] = sum(int(r["skipped"]) for r in repeated)
    return summary, [dict(label, **r) for r in rows]


def uhd(folder, trial, version, *, through=360, stem=None):
    stem = stem or f"{version}-uhd-{trial}"
    label = dict(pair=trial, build=version)
    rows, log, usage = read(folder, stem, LIVE)
    prev, attempts = 0, 1  # Includes the initial frame-zero upload.
    for r in rows:
        check(int(r["lanes"]) == 8 and int(r["attempts"]) >= 1, stem)
        check(prev < through and int(r["frame"]) == prev + int(r["skipped"]) + 1, stem)
        gap = sum(float(r[k + "_ms"]) for k in PARTS)
        check(abs(gap - float(r["gap_ms"])) < 0.00002, stem)
        attempts += int(r["attempts"])
        prev = int(r["frame"])
    check(prev >= through, stem)
    match = re.search(r"Direct uploads=(\d+) total=(\d+)", log)
    check(match, stem)
    direct, uploads = map(int, match.groups())
    check(0 <= direct <= uploads == attempts * 8, stem)
    gaps = values(rows, "gap_ms")
    summary = dict(label, intervals=len(rows), last_frame=prev, skipped=prev-len(rows),
                   fps=1000 * len(rows) / sum(gaps), gap_p95_ms=p95(gaps), max_ms=max(gaps),
                   long_after_first=sum(g > 25 for g in gaps[1:]), first_ms=gaps[0],
                   direct=direct, uploads=uploads, direct_pct=100 * direct / uploads, **usage)
    for key in ("prepare", "decode_max", "upload_max", "late"):
        data = values(rows, key + "_ms")
        summary[key + "_p50_ms"] = median(data)
        summary[key + "_p95_ms"] = p95(data)
    return summary, [dict(label, **r) for r in rows]


def edits(folder, version):
    rows, _, usage = read(folder, version + "-edits", SOAK)
    check(len(rows) == 12, "Incomplete edit run")
    data = []
    for i, r in enumerate(rows):
        check(int(r["cycle"]) == i+1 and int(r["rss_kib"]) > 0, "RSS sample")
        check(int(r["cache_bytes"]) <= 32 << 20 and int(r["scratch_bytes"]) <= 192 << 20,
              "Edit cache budget")
        data.append(dict(build=version, start=[0, 41, 125, 10, 170, 63][i % 6], **r))
    return data, dict(build=version, skipped=sum(int(r["skipped"]) for r in rows), **usage)


def table(lines, header, data, fields):
    show(lines, header.split("|"), ([r[k] for k in fields.split()] for r in data))


def playback(lines, frames, stacks):
    lines.extend(["## UHD60", "", f"All {len(frames):,} presentation intervals are included. "
                  "Long gaps exceed 25 ms after the initial interval. Direct is the percentage of "
                  "lane uploads using direct texture writes. Both p95 columns use milliseconds.", ""])
    table(lines, "Pair|Build|FPS|Skipped|Gap p95|Prepare p95|Max gap ms|Long gaps|Direct %|Peak MiB|CPU s",
          stacks, "pair build fps skipped gap_p95_ms prepare_p95_ms max_ms long_after_first "
          "direct_pct process_rss_mib process_cpu_s")


def recovery(folder):
    frames, stacks = [], []
    for trial in range(1, 6):
        for version in VERSIONS:
            run, raw = uhd(folder, trial, version)
            stacks.append(run)
            frames.extend(raw)
    jumps, _ = load(folder / "catch_up", "pair,lookahead,from,to,prepare_ms,complete_ms")
    check(len(jumps) == 6, "Missing correction samples")
    check(sorted((int(r["pair"]), int(r["lookahead"])) for r in jumps)
          == [(i, j) for i in range(1, 4) for j in (0, 1)], "Invalid pair")
    check(all(int(r["from"]) == 59 and int(r["to"]) == 96 and
              float(r["prepare_ms"]) <= float(r["complete_ms"]) for r in jumps), "Wrong jump")
    lines = ["# P5.3 recovery measurements", "", "[Study and limitations](../p53.md) · "
             "[All intervals](recovery_frames.csv) · [Runs](recovery_runs.csv) · "
             "[Controlled jumps](catch_up.csv)", "", "Before uses P5.2 with measurement "
             "hooks. After includes the indexed forward recovery change. These ten runs "
             "are independent of the [initial series](measurements.md).", ""]
    playback(lines, frames, stacks)
    lines.extend(["## Controlled jump", "", "Both paths use the final binary. "
                  "Lookahead 0 uses ordinary preparation and 1 uses the live playback path. "
                  "Each pair checks the complete output for identical pixels.", ""])
    table(lines, "Pair|Lookahead|From|To|Prepare ms|Complete ms",
          [dict(r, prepare_ms=float(r["prepare_ms"]), complete_ms=float(r["complete_ms"]))
           for r in jumps], "pair lookahead from to prepare_ms complete_ms")
    dest = folder / "report"
    dest.mkdir(exist_ok=True)
    write_csv(dest / "recovery_frames.csv", frames)
    write_csv(dest / "recovery_runs.csv", stacks)
    write_csv(dest / "catch_up.csv", jumps)
    (dest / "recovery.md").write_text("\n".join(lines), encoding="utf-8")
    print(dest)


def report(folder):
    visits, processes, frames, stacks, cycles, sessions = [], [], [], [], [], []
    for source in ("ref", "hd30"):
        for delay in (0, 250):
            for trial in range(1, 4):
                for v in VERSIONS:
                    run, raw = resume(folder, source, delay, trial, v)
                    processes.append(run)
                    visits.extend(raw)
    for trial in range(1, 6):
        for v in VERSIONS:
            run, raw = uhd(folder, trial, v)
            stacks.append(run)
            frames.extend(raw)
    for v in VERSIONS:
        rows, summary = edits(folder, v)
        cycles.extend(rows)
        sessions.append(summary)
    lines = ["# P5.3 measurements", "", "[Study and limitations](../p53.md) · "
             "[Visits](resume.csv) · [Resume runs](resume_runs.csv) · "
             "[UHD60 intervals](frames.csv) · [UHD60 runs](uhd_runs.csv) · "
             "[Edit cycles](cycles.csv) · [Edit runs](edit_runs.csv)", "",
             "Before uses the P5.2 playback path with measurement hooks. After uses P5.3. "
             "All runs use eight tracks, full controls and the same audio clock.", "",
             "## Play after a seek", "", "Each row is a separate process. First measures Play to "
             "motion on the initial visit. Seek, motion, combined and 15th are medians of four "
             "later visits. Combined includes the actual dwell. Skips cover all four repeats. "
             "Times are milliseconds. Process peaks include first use and shutdown.", ""]
    table(lines, "Source|Dwell|Pair|Build|First|Seek|Motion|Combined|15th|Skips|Peak MiB",
          processes, "source delay_ms pair build first_motion_ms seek_ms play_to_motion_ms "
          "seek_to_motion_ms play_to_15_ms skipped process_rss_mib")
    playback(lines, frames, stacks)
    lines.extend(["## Twelve edit cycles", "", "One process per build with alternating "
                  "start positions. The CSV records sampled RSS separately from the process peak.", ""])
    table(lines, "Build|Skipped|Peak MiB|CPU s", sessions, "build skipped process_rss_mib process_cpu_s")
    dest = folder / "report"
    dest.mkdir(exist_ok=True)
    for name, rows in (("resume", visits), ("resume_runs", processes), ("frames", frames),
                       ("uhd_runs", stacks), ("cycles", cycles), ("edit_runs", sessions)):
        write_csv(dest / (name + ".csv"), rows)
    (dest / "measurements.md").write_text("\n".join(lines), encoding="utf-8")
    print(dest)


if __name__ == "__main__":
    if sys.argv[2:] == ["--recovery"]:
        recovery(Path(sys.argv[1]))
    else:
        report(Path(sys.argv[1]))
