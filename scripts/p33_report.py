"""Check locally collected P3.2 and P3.3 traces and publish only measurements."""
import csv
import math
import re
import sys
from pathlib import Path
from statistics import median

root = Path(sys.argv[1])
out = root / "report"
out.mkdir(exist_ok=True)
phases = {"first": 24, "return": 96, "unique": 100}
trace, seeks, playback = [], [], []
order = None


def check(ok, message):
    if not ok:
        raise ValueError(message)


def resources(text):
    cpu = re.search(r"([\d.]+) user\s+([\d.]+) sys", text)
    rss = int(re.search(r"(\d+)\s+maximum resident set size", text)[1])
    return sum(map(float, cpu.groups())), rss / 2**20


def pct(values, q):
    return sorted(values)[math.ceil(len(values) * q / 100) - 1]


def export(filename, headers, data):
    with (out / filename).open("w", newline="") as file:
        writer = csv.writer(file, lineterminator="\n")
        writer.writerow(headers)
        writer.writerows(data)


for version in ("p32", "p33"):
    for run in range(1, 4):
        base = root / f"{version}-{run}"
        log = (base / "resources.log").read_text()
        summary = (base / "summary.txt").read_text()
        check("mode=adaptive " in summary and "checked=220 " in summary, "Incomplete validation")
        threads = int(re.search(r"threads=(\d+)", log)[1]) if version == "p33" else 4
        with (base / "regions.csv").open() as f:
            rows = list(csv.DictReader(f))
        check(len(rows) == 220, "Incomplete trace")
        sequence = [(r["phase"], int(r["group"]), int(r["pass"]), int(r["frame"])) for r in rows]
        if order is None:
            order = sequence
        check(order == sequence, "Mismatched target sequence")
        for row, key in zip(rows, sequence):
            check(row["mode"] == "adaptive" and key[0] in phases, "Unexpected configuration")
            check(row["hit"] in ("decode", "ram", "disk"), "Unknown hit type")
            elapsed, idle = float(row["total_ms"]), float(row["idle_ms"])
            check(math.isfinite(elapsed) and elapsed > 0 and math.isfinite(idle) and idle >= 0, "Invalid timing")
            trace.append([version, run, *key, elapsed, idle, row["hit"]])
        times = []
        for phase, count in phases.items():
            group = [r for r in rows if r["phase"] == phase]
            check(len(group) == count, "Wrong phase count")
            if phase != "return":
                check(all(r["hit"] == "decode" for r in group), "Unexpected cache hit")
            values = [float(r["total_ms"]) for r in group]
            times.extend([pct(values, 50), pct(values, 95)])
        seeks.append([version, run, threads, *times, *resources(log)])
    for run in range(1, 7):
        text = (root / f"{version}-{run}.txt").read_text()
        check(all(x in text for x in ("present calls=151", "proxy 1985 presented", "source 1985 restored")),
              "Incomplete window run")
        fields = dict(re.findall(r"(\w+)=([\d.]+)", text))
        playback.append([version, run, float(fields["fps"]), float(fields["gaps_p95"]),
                         float(fields["gaps_max"]), int(fields["gaps_over_50ms"]), *resources(text)])

export("requests.csv", ["version", "run", "phase", "group", "pass", "frame", "total_ms", "idle_ms", "hit"], trace)
export("windows.csv", ["version", "run", "fps", "gap_p95_ms", "gap_max_ms", "gaps_over_50_ms",
                       "cpu_seconds", "peak_rss_mib"], playback)
lines = ["# P3.3 local performance measurements", "",
         "All latency and gap columns are milliseconds. CPU is process user plus system time in seconds. "
         "RSS is the peak resident set in MiB. Each summary cell uses the median of the per-run results "
         "except the worst presentation gap and the total number of long intervals.", ""]


def table(title, headers, rows, decimals=2):
    lines.extend([f"## {title}", "", "| " + " | ".join(headers) + " |",
                  "| --- |" + " ---: |" * (len(headers) - 1)])
    for row in rows:
        lines.append("| " + " | ".join(f"{x:.{decimals}f}" if isinstance(x, float) else str(x) for x in row) + " |")
    lines.append("")


seek_summary, window_summary = [], []
for version in ("p32", "p33"):
    seq = [r[2:] for r in seeks if r[0] == version]
    seek_summary.append([version, *map(median, zip(*seq))])
    seq = [r[2:] for r in playback if r[0] == version]
    fps, gap, worst, long, cpu, rss = zip(*seq)
    window_summary.append([version, median(fps), median(gap), max(worst), sum(long), median(cpu), median(rss)])
cols = ["Threads", "First p50", "First p95", "Return p50", "Return p95", "Scattered p50", "Scattered p95", "CPU", "RSS"]
table("Seeks across three runs", ["Version", *cols], seek_summary)
table("Seeks by run", ["Version", "Run", *cols], seeks)
table("Window playback across six runs", ["Version", "Calls/s", "Gap p95", "Worst gap", "Gaps >50 / 900",
      "CPU", "RSS"], window_summary, 3)
table("Window playback by run", ["Version", "Run", "Calls/s", "Gap p95", "Worst gap", "Gaps >50 / 150",
      "CPU", "RSS"], playback, 3)
long_runs, long_trace = [], []
for early in (0, 1):
    with (root / f"pace-{early}.csv").open() as f:
        rows = list(csv.DictReader(f))
    check([int(r["frame"]) for r in rows] == list(range(1, 901)), "Missing playback frame")
    gaps = []
    for row in rows:
        timings = [float(row[k]) for k in ("gap_ms", "request_to_ready_ms", "late_start_ms", "present_ms")]
        check(all(math.isfinite(x) and x >= 0 for x in timings), "Invalid window timing")
        gaps.append(timings[0])
        long_trace.append([early, int(row["frame"]), *timings])
    long_runs.append([early, 900000 / sum(gaps), pct(gaps, 95), pct(gaps, 99), max(gaps), sum(g > 50 for g in gaps)])
table("Continuous playback with P3.3", ["Early frame", "Calls/s", "Gap p95", "Gap p99", "Worst gap", "Gaps >50 / 900"],
      long_runs, 3)
export("pacing.csv", ["early_frame", "frame", "gap_ms", "request_to_ready_ms", "late_start_ms", "present_ms"], long_trace)
lines.extend(["[Continuous playback timings](pacing.csv)", ""])
lines.extend(["[All seek requests](requests.csv) · [Window measurements](windows.csv)", ""])
(out / "measurements.md").write_text("\n".join(lines), encoding="utf-8")
