"""Separate non-cut pacing from startup and the existing five-frame cut window."""

from collections import defaultdict
from pathlib import Path
from statistics import median
import sys

from p5_report import check, p95, write_csv
from p52_report import show, values
from p57_report import collect, in_cut_window, p99


def region(row, first):
    if first:
        return 'start'
    return 'cut' if in_cut_window(row) else 'steady'


def report(folder):
    runs, intervals, changes = collect(folder)
    dest = folder / 'report'
    dest.mkdir(exist_ok=True)
    groups = defaultdict(list)
    for row in intervals:
        group = groups[row['pair'], row['build']]
        row['region'] = region(row, not group)
        group.append(row)
    for run in runs:
        all_rows = groups[run['pair'], run['build']]
        rows = [r for r in all_rows if r['region'] == 'steady']
        gaps = values(rows, 'gap_ms')
        check(len(all_rows) == run['intervals'] and gaps, 'Unexpected interval count')
        slow = max(rows, key=lambda r: float(r['gap_ms']))
        run.update(steady_count=len(rows), steady_long=sum(g > 25 for g in gaps),
                   steady_over_50=sum(g > 50 for g in gaps),
                   steady_skips=sum(int(r['skipped']) for r in rows),
                   steady_gap_p99_ms=p99(gaps), steady_max_ms=max(gaps),
                   steady_prepare_p95_ms=p95(values(rows, 'prepare_ms')),
                   steady_prepare_p99_ms=p99(values(rows, 'prepare_ms')),
                   slow_frame=int(slow['frame']), slow_prepare_ms=float(slow['prepare_ms']))
    for name, rows in [('runs', runs), ('frames', intervals), ('changes', changes)]:
        write_csv(dest / f'{name}.csv', rows)

    lines = ['# P5.8 quick8 measurements', '',
             '[Method and limitations](../p58.md) · [Processes](runs.csv) · '
             '[Intervals](frames.csv) · [Paired changes](changes.csv)', '',
             'Before is P5.7 and after is P5.8. Pair 2 starts with P5.8. The other pairs '
             'start with P5.7. Each process uses four VideoToolbox and four software layers. '
             'All times are milliseconds. CPU uses 100% per core. Peak RSS is in MiB.', '',
             '## Outside the cut', '',
             'Steady intervals exclude the first presentation interval and any interval '
             'spanning timeline indices 718–722. Long means over 25 ms. The last two columns '
             'identify the slowest steady interval and time spent preparing that picture.', '']
    fields = ('pair build steady_count steady_long steady_over_50 steady_skips steady_gap_p99_ms '
              'steady_max_ms steady_prepare_p95_ms steady_prepare_p99_ms slow_frame slow_prepare_ms')
    titles = 'Pair|Build|Count|Long|Over 50|Skips|Gap p99|Max|Prepare p95|Prepare p99|Index|Prepare'
    show(lines, titles.split('|'), ([r[k] for k in fields.split()] for r in runs))
    lines += ['## Complete runs', '',
              'FPS and skips include startup and the cut. Cut is the interval ending at or '
              'immediately after index 720. Window max covers indices 718–722.', '']
    fields = 'pair build audio_hz cpu_pct process_rss_mib footprint_mib fps skipped first_ms cut_gap_ms window_max_ms'
    titles = 'Pair|Build|Hz|CPU %|RSS|Footprint|FPS|Skips|First|Cut|Window max'
    show(lines, titles.split('|'), ([r[k] for k in fields.split()] for r in runs))
    lines += ['## Medians across three processes', '']
    fields = ('cpu_pct process_rss_mib footprint_mib fps steady_gap_p99_ms steady_max_ms '
              'steady_prepare_p95_ms steady_prepare_p99_ms cut_gap_ms')
    titles = 'Build|CPU %|RSS|Footprint|FPS|Gap p99|Max|Prepare p95|Prepare p99|Cut'
    show(lines, titles.split('|'), ([build, *(median(r[k] for r in runs if r['build'] == build)
                                              for k in fields.split())] for build in ('before', 'after')))
    (dest / 'measurements.md').write_text('\n'.join(lines))
    print(dest)


if __name__ == '__main__':
    report(Path(sys.argv[1]))
