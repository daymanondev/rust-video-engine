"""Validate matched quick8 traces and publish only numeric timing data."""

import json
import math
from pathlib import Path
from statistics import median
import sys

from p5_report import check, write_csv
from p52_report import show, values
from p56_report import comparison, process
from p56_run import fingerprint


def in_cut_window(row):
    # Include an interval that jumps across the cut on a clock correction.
    end = int(row['frame'])
    return end >= 718 and end - int(row['skipped']) <= 722


def collect(folder):
    runs, intervals, changes = [], [], []
    reference = None
    for n in (1, 2, 3):
        path = folder / f'pair-{n}'
        spec = json.loads((path / 'inputs.json').read_text())
        check(spec.pop('candidate_first', False) == (n == 2), 'Wrong execution order')
        check(spec['mode'] == 'quick8' and spec['native'] == 4 and spec['mixed_reference'],
              'Expected a matched four-native quick8 pair')
        identity = spec, fingerprint(path / 'project-8.rvt')
        if reference is None:
            reference = identity
        check(identity == reference, 'Builds, media or project changed between pairs')
        for build in ('before', 'after'):
            stats, rows = process(path, f'quick-{build}-8', 8, 900, 4)
            gaps = values(rows, 'gap_ms')
            cut = next(row for row in rows if int(row['frame']) >= 720)
            window = [row for row in rows if in_cut_window(row)]
            check(window, 'Missing cut window')
            runs.append(dict(pair=n, **stats, max_after_start_ms=max(gaps[1:]),
                             first_prepare_ms=float(rows[0]['prepare_ms']),
                             cut_prepare_ms=float(cut['prepare_ms']),
                             window_max_ms=max(values(window, 'gap_ms')),
                             gap_p99_ms=p99(gaps), cut_index=int(cut['frame']),
                             cut_gap_ms=float(cut['gap_ms'])))
            intervals.extend(dict(pair=n, build=build, **row) for row in rows)
        changes.append(dict(pair=n, **comparison(*runs[-2:])))
    check(len({r['audio_hz'] for r in runs}) == 1, 'Output rate changed across pairs')
    return runs, intervals, changes


def report(folder):
    dest = folder / 'report'
    dest.mkdir(exist_ok=True)
    runs, intervals, changes = collect(folder)
    write_csv(dest / 'runs.csv', runs)
    write_csv(dest / 'frames.csv', intervals)
    write_csv(dest / 'changes.csv', changes)
    lines = ['# P5.7 quick8 measurements', '',
             '[Method and interpretation](../p57.md) · [Processes](runs.csv) · '
             '[Intervals](frames.csv) · [Paired changes](changes.csv)', '',
             'Before is P5.6 and after is P5.7. Pairs 1 and 3 started with P5.6. '
             'Pair 2 started with P5.7. Every process used four native and four software lanes.', '',
             'CPU uses 100% per core. RSS and footprint are process peaks in MiB. All times '
             'are milliseconds. Long gaps exceed 25 ms after the first interval. Max also '
             'excludes the first interval. The cut column uses the first index at or past 720. '
             'Percentiles and FPS include startup of playback.', '']
    fields = ('pair build audio_hz cpu_pct process_rss_mib footprint_mib fps skipped long_gaps '
              'first_ms max_after_start_ms gap_p99_ms prepare_p95_ms cut_gap_ms').split()
    titles = ('Pair|Build|Hz|CPU %|RSS|Footprint|FPS|Skips|Long|First|Max|Gap p99|Prepare p95|Cut').split('|')
    show(lines, titles, ([r[k] for k in fields] for r in runs))
    lines.extend(['## Median of three process measurements per build', ''])
    show(lines, titles[1:], ([build, *(median(r[k] for r in runs if r['build'] == build)
                                       for k in fields[2:])] for build in ('before', 'after')))
    lines.extend(['## Start and synchronized cut', '',
                  'Each row shows preparation time for the first interval and the cut, '
                  'then the largest gap among indices 718 through 722. The window includes '
                  'the frames immediately before and after the cut to catch a displaced stall.', ''])
    fields = 'pair build first_prepare_ms cut_index cut_prepare_ms cut_gap_ms window_max_ms'.split()
    show(lines, ['Pair', 'Build', 'First prepare', 'Index', 'Cut prepare', 'Cut gap', 'Window max'],
         ([r[k] for k in fields] for r in runs))
    (dest / 'measurements.md').write_text('\n'.join(lines))
    print(dest)


def p99(gaps):
    return sorted(gaps)[math.ceil(0.99 * len(gaps)) - 1]


if __name__ == '__main__':
    report(Path(sys.argv[1]))
