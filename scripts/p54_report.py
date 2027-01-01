"""Share validated numeric P5.4 results using the P5.3 metric definitions."""

import argparse
import re
from pathlib import Path
from statistics import median

from p5_report import check, write_csv
from p52_report import VERSIONS
from p53_report import edits, resume, table, uhd


def memory(folder, name, run, visits=()):
    log = (folder / (name + ".log")).read_text()
    footprint = re.search(r"(\d+)\s+peak memory footprint", log)
    check(footprint and int(footprint[1]) > 0, "Missing macOS memory footprint")
    run["footprint_mib"] = int(footprint[1]) / 2**20
    if visits:
        counts = [int(c) for c in re.findall(r"^Rendered replay frames=(\d+)$", log, re.M)]
        if run["build"] == "after":
            if len(visits) == 5:
                check(counts and counts.pop(0) == 0, "Unexpected warm-up replay")
            check(len(counts) == len(visits) and counts[0] == 0, "Incomplete replay counts")
        else:
            check(not counts, "Unexpected baseline counter")
            counts = [0] * len(visits)
        for r, count in zip(visits, counts):
            check(0 <= count <= 14, "Replay exceeds the frame budget")
            r["restored"] = count
        run["restored"] = sum(counts)


def replay_runs(folder):
    processes, visits = [], []
    for source in ("ref", "hd30"):
        for delay in (0, 250):
            for pair in range(1, 4):
                for version in VERSIONS:
                    run, rows = resume(folder, source, delay, pair, version)
                    memory(folder, f"{version}-{source}-{delay}-{pair}", run, rows)
                    processes.append(run)
                    visits.extend(rows)
    return processes, visits


def summary(processes):
    for source in ("ref", "hd30"):
        for delay in (0, 250):
            for version in VERSIONS:
                group = [r for r in processes if r["source"] == source and
                         r["delay_ms"] == delay and r["build"] == version]
                check(len(group) == 3, "Missing a process")
                row = dict(source=source, delay_ms=delay, build=version)
                for k in ("first_seek_ms", "first_motion_ms", "seek_ms", "play_to_motion_ms",
                          "seek_to_motion_ms", "play_to_15_ms", "process_rss_mib",
                          "footprint_mib", "process_cpu_s"):
                    row[k] = median(r[k] for r in group)
                for k in ("first_skipped", "skipped", "restored"):
                    row[k] = sum(r[k] for r in group)
                yield row


def high_rate(folder):
    frames, runs = [], []
    for pair in range(1, 4):
        for version in VERSIONS:
            run, rows = uhd(folder, pair, version)
            memory(folder, f"{version}-uhd-{pair}", run)
            runs.append(run)
            frames.extend(rows)
    return runs, frames


def report(folder, name):
    title = {"uhd": "Replay and memory", "control": "Derived UHD60 follow-up",
             "eclipse": "NASA eclipse control", "surface": "Surface copy diagnostic"}[name]
    builds = ("Before is P5.4 and after is the experimental build without surface copy flags."
              if name == "surface" else "Before is P5.3 and after is P5.4.")
    lines = [f"# P5.4 measurements · {title}", "",
             "[Method and limitations](../p54.md) · "
             f"[UHD60 runs]({name}_runs.csv) · [Intervals]({name}_frames.csv)", "",
             f"{builds} All runs use eight tracks. RSS and "
             "macOS footprint are separate process peaks in MiB. CPU time is in seconds.", ""]
    runs, frames = high_rate(folder)
    files = {name + "_runs": runs, name + "_frames": frames}
    if name == "uhd":
        processes, visits = replay_runs(folder)
        groups = list(summary(processes))
        files.update(resume=visits, resume_runs=processes, summary=groups)
        lines.extend(["## Replay", "", "[All visits](resume.csv) · [Processes](resume_runs.csv) · "
                      "[Median results](summary.csv)", "",
                      "Dwell, first Play, repeated Play and the 15th presentation are in milliseconds. "
                      "Play measures time until the next picture. Restored counts exact cached "
                      "composites. Skips cover the four repeated visits per process.", ""])
        fields = ("source delay_ms build first_motion_ms play_to_motion_ms play_to_15_ms "
                  "restored skipped process_rss_mib footprint_mib process_cpu_s")
        columns = "Source|Dwell|Build|First Play|Repeat Play|15th|Restored|Skipped|RSS|Footprint|CPU"
        table(lines, columns, groups, fields)
        lines.extend(["### Individual processes", ""])
        table(lines, "Pair|" + columns, processes, "pair " + fields)
        sessions, cycles = [], []
        for version in VERSIONS:
            rows, run = edits(folder, version)
            memory(folder, version + "-edits", run, rows)
            sessions.append(run)
            cycles.extend(rows)
        files.update(cycles=cycles, edit_runs=sessions)
        lines.extend(["## Twelve editing cycles", "", "[Cycles](cycles.csv) · [Process data](edit_runs.csv)", ""])
        table(lines, "Build|Restored|Skipped|RSS|Footprint|CPU", sessions,
              "build restored skipped process_rss_mib footprint_mib process_cpu_s")
    lines.extend(["## UHD60", "", f"All {len(frames):,} presentation intervals are included. "
                  "The p95 and maximum gap are in milliseconds.", ""])
    table(lines, "Pair|Build|FPS|Skipped|Gap p95|Max gap|RSS|Footprint|CPU", runs,
          "pair build fps skipped gap_p95_ms max_ms process_rss_mib footprint_mib process_cpu_s")
    dest = folder / "report"
    dest.mkdir(exist_ok=True)
    for key, data in files.items():
        write_csv(dest / (key + ".csv"), data)
    page = "measurements.md" if name == "uhd" else name + ".md"
    (dest / page).write_text("\n".join(lines), encoding="utf-8")
    print(dest)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("folder", type=Path)
    mode = parser.add_mutually_exclusive_group()
    for series in ("eclipse", "control", "surface"):
        mode.add_argument("--" + series, dest="name", action="store_const", const=series)
    args = parser.parse_args()
    report(args.folder, args.name or "uhd")
