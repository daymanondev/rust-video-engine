"""Check matching traces before exporting measurements without local file paths."""
import csv
import math
import re
import sys
from pathlib import Path
from statistics import median

root = Path(sys.argv[1])
out = root / "report"
out.mkdir(exist_ok=True)
sizes = {"first": 24, "return": 96, "unique": 100}
media_bytes = int((root / "prepared-bytes.txt").read_text())
trace, runs, summary = [], [], []
order = None


def require(condition, description):
    if not condition:
        raise ValueError(description)


def quantile(rows, phase, field="total_ms", q=95):
    values = sorted(float(row[field]) for row in rows if row["phase"] == phase)
    require(len(values) == sizes[phase], "Wrong sample count")
    require(all(math.isfinite(x) and x >= 0 for x in values), "Invalid duration")
    return values[math.ceil(len(values) * q / 100) - 1]


for mode in ("original", "adaptive", "prepared"):
    measurements = []
    for i in range(1, 4):
        base = root / f"{mode}-{i}"
        raw = (base / "summary.txt").read_text()
        require(f"mode={mode} " in raw and "checked=220 " in raw, "Missing validation")
        opened = float(re.search(r"open_ms=([\d.]+)", raw)[1])
        with (base / "regions.csv").open() as file:
            rows = list(csv.DictReader(file))
        require(len(rows) == 220, "Incomplete run")
        sequence = [(r["phase"], int(r["group"]), int(r["pass"]), int(r["frame"])) for r in rows]
        if order is None:
            order = sequence
        require(order == sequence, "Mismatched requests")
        for row, request in zip(rows, sequence):
            require(row["mode"] == mode and request[0] in sizes, "Unexpected group")
            require(row["hit"] in ("decode", "ram", "disk"), "Unexpected source")
            require(0 <= int(row["ram_bytes"]) <= 48 << 20, "RAM budget exceeded")
            require(0 <= int(row["disk_bytes"]) <= 128 << 20, "Disk budget exceeded")
            trace.append([mode, i, *request, float(row["total_ms"]), float(row["idle_ms"]),
                          row["hit"], int(row["ram_bytes"]), int(row["disk_bytes"])])
        disk = max(int(r["disk_bytes"]) for r in rows)
        require((disk > 0) == (mode == "adaptive"), "Wrong cache configuration")
        returning = [r for r in rows if r["phase"] == "return"]
        hits = [sum(r["hit"] == kind for r in returning) for kind in ("ram", "disk")]
        extra = media_bytes if mode == "prepared" else disk
        data = [opened, quantile(rows, "first"), quantile(rows, "return", q=50),
                quantile(rows, "return"), quantile(rows, "unique"),
                quantile(rows, "first", "idle_ms"), *hits, extra]
        measurements.append(data)
        runs.append([mode, i, *data])
    summary.append([mode, *map(median, zip(*measurements))])

with (out / "requests.csv").open("w", newline="") as file:
    writer = csv.writer(file, lineterminator="\n")
    writer.writerow(["mode", "run", "phase", "group", "pass", "frame", "total_ms", "idle_ms",
                     "hit", "ram_bytes", "disk_bytes"])
    writer.writerows(trace)

headers = ["Open", "First p95", "Return p50", "Return p95", "Scattered p95",
           "First idle p95", "RAM hits", "File hits", "Extra bytes"]
lines = ["# P3.2 measurements", "",
         "Times are in milliseconds. Each run contains 24 first visits, 96 returns and "
         "100 scattered requests. Hits count only returns. Extra bytes measure the maximum "
         "logical scratch file length or the prepared video file, excluding the shared proxy, "
         "filesystem overhead and the source. Idle work is timed separately from the frame request.", ""]
for name, cols, table in [("Median of three runs", ["Mode"], summary),
                          ("Per-run results", ["Mode", "Run"], runs)]:
    lines += [f"## {name}", "", "| " + " | ".join(cols + headers) + " |",
              "| --- |" + " ---: |" * (len(cols) + len(headers) - 1)]
    for row in table:
        lines.append("| " + " | ".join(f"{x:.2f}" if isinstance(x, float) else str(x)
                                       for x in row) + " |")
    lines.append("")
lines += ["[All request timings](requests.csv)", ""]
(out / "measurements.md").write_text("\n".join(lines), encoding="utf-8")
