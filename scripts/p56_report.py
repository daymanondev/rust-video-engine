"""Check lane counts, native handoffs, macOS process counters and timing evidence."""

from pathlib import Path
import re
import sys

from p5_report import check, load, p95, resources, write_csv
from p52_report import LIVE, PARTS, show, values
from p54_report import memory
from p56_chart import chart
from p56_run import END, PROBE_END, PROBES, TRACKS, attempts, build_of, pair


def timings(rows):
    gaps = values(rows, 'gap_ms')
    elapsed = sum(gaps) / 1000
    return dict(intervals=len(rows), elapsed_s=elapsed, fps=len(rows) / elapsed,
                skipped=sum(int(row['skipped']) for row in rows),
                gap_p95_ms=p95(gaps), max_ms=max(gaps),
                prepare_p95_ms=p95(values(rows, 'prepare_ms')))


def process(folder, stem, lanes, end, expected=None):
    rows, log = load(folder / stem, LIVE)
    check(rows and "Metal / Bgra8Unorm" in log, stem)
    check("Window pixels=2000x1640 scale=2" in log, stem)
    rates = re.findall(r'^Audio rate=(\d+)$', log, re.M)
    check(len(rates) == 1 and 8000 <= int(rates[0]) <= 192000, stem)
    cost = resources(log, 'process')
    memory(folder, stem, cost)
    before = build_of(stem) == 'before'
    previous, attempts = 0, 1
    for r in rows:
        index = int(r['frame'])
        check(int(r['lanes']) == lanes and int(r['attempts']) >= 1, stem)
        check(previous < end and index == previous + int(r['skipped']) + 1, stem)
        gap = sum(float(r[k + '_ms']) for k in PARTS)
        check(abs(gap - float(r['gap_ms'])) < 0.00002, stem)
        previous = index
        attempts += int(r['attempts'])
    check(previous >= end, stem)
    uploads = re.findall(r'^Direct uploads=(\d+) total=(\d+)$', log, re.M)
    check(len(uploads) == 1, stem)
    direct, total = map(int, uploads[0])
    imports = re.findall(r'^Native imports=(\d+)$', log, re.M)
    # P5.5 has no import counter. A native reference must prove its imports.
    check(len(imports) == int(not before or bool(expected)), stem)
    native = int(imports[0]) if imports else 0
    check(total == attempts * lanes and 0 <= direct <= total - native, stem)
    check(native % attempts == 0, stem)
    count = native // attempts
    if expected is not None:
        check(count == expected, f'Unexpected native frame count in {stem}')
    label = dict(build='before' if before else 'after', tracks=lanes, native_tracks=count, audio_hz=int(rates[0]))
    stats = timings(rows)
    check(stats['elapsed_s'] >= end / 60 - 0.1, stem)
    check(cost['process_real_s'] + 0.01 >= stats['elapsed_s'], stem)
    cpu = cost['process_cpu_s']
    run = dict(label, **stats, last_frame=previous, first_ms=float(rows[0]['gap_ms']),
               long_gaps=sum(g > 25 for g in values(rows, 'gap_ms')[1:]),
               decode_p95_ms=p95(values(rows, 'decode_max_ms')),
               upload_p95_ms=p95(values(rows, 'upload_max_ms')),
               cpu_pct=100 * cpu / cost['process_real_s'],
               cpu_ms_per_interval=1000 * cpu / len(rows),
               direct=direct, native_imports=native, total=total, **cost)
    return run, rows


def comparison(before, after):
    check(before['audio_hz'] == after['audio_hz'], 'Pair requires matching output sample rates')

    def saved(key):
        return 100 * (1 - after[key] / before[key])
    return dict(tracks=after['tracks'], native_tracks=after['native_tracks'],
                cpu_reduction_pct=saved('cpu_pct'), rss_reduction_pct=saved('process_rss_mib'),
                footprint_reduction_pct=saved('footprint_mib'),
                fps_change=after['fps'] - before['fps'],
                skipped_change=after['skipped'] - before['skipped'])


def minutes(run, rows):
    buckets = [[] for _ in range(5)]
    for row in rows:
        minute = min(4, (int(row['frame']) - 1) // 3600)
        buckets[minute].append(row)
    for n, block in enumerate(buckets, 1):
        check(block, f'Missing minute {n}')
        yield dict(build=run['build'], tracks=run['tracks'], minute=n, **timings(block))


def screen(folder):
    probes, raw = [], []
    for n, k in PROBES:
        run, rows = process(folder, f'probe-{n}-{k}', n, PROBE_END, k)
        probes.append(run)
        raw.extend(dict(tracks=n, native_tracks=k, **row) for row in rows)
    return probes, raw


def report(folder):
    dest = folder / 'report'
    raw = dest / 'frames'
    raw.mkdir(parents=True, exist_ok=True)
    limit = int((folder / 'native-limit').read_text())
    check(0 <= limit <= max(TRACKS), 'Invalid native lane limit')
    probes, probe_rows = screen(folder)
    runs, bins, changes, extras = [], [], [], []
    for n in TRACKS:
        selected = pair(folder, n)
        names = attempts(folder, n)
        check(selected and names[-1] in selected.values(), f'Expected a matched pair for {n} tracks')
        for i, name in enumerate(names, 1):
            if name in selected.values():
                continue
            expected = 0 if build_of(name) == 'before' else min(n, limit)
            original, data = process(folder, name, n, END, expected)
            extras.append(dict(attempt=i, **original))
            write_csv(raw / f'extra-{i}-{build_of(name)}-{n}.csv', data)
        for build in ('before', 'after'):
            stem = f'{build}-{n}'
            expected = 0 if build == 'before' else min(n, limit)
            run, rows = process(folder, selected[build], n, END, expected)
            run['attempt'] = names.index(selected[build]) + 1
            runs.append(run)
            bins.extend(minutes(run, rows))
            write_csv(raw / f'{stem}.csv', rows)
        changes.append(comparison(*runs[-2:]))
    for name, data in dict(runs=runs, minutes=bins, changes=changes,
                           probes=probes, probe_frames=probe_rows).items():
        write_csv(dest / f'{name}.csv', data)

    chart(runs, dest / 'results.svg')
    lines = ['# P5.6 measurements', '', '[Method and limitations](../p56.md) · '
             '[Processes](runs.csv) · [Changes](changes.csv) · [Minutes](minutes.csv)', '',
             'Before is P5.5 and after is P5.6. Native counts the tracks using VideoToolbox '
             'surfaces. All other tracks use software decoding. CPU is process time as a '
             'percentage of wall time, with 100% equal to one core. Both memory peaks are in MiB. '
             'Gap p95 and maximum gap are in milliseconds. Skips count missing source indices.', '',
             '## Five minutes per run', '', '![CPU, memory and FPS by track count](results.svg)', '']
    fields = ('tracks build native_tracks audio_hz cpu_pct process_rss_mib footprint_mib fps skipped '
              'gap_p95_ms max_ms')
    headers = 'Tracks|Build|Native|Audio Hz|CPU %|RSS|Footprint|FPS|Skipped|Gap p95|Max gap'
    show(lines, headers.split('|'), ([r[k] for k in fields.split()] for r in runs))
    lines += ['## Change from P5.5', '',
              'Resource savings are relative to P5.5. Negative savings mean higher usage. '
              'FPS and skip deltas are P5.6 minus P5.5.', '']
    show(lines, ['Tracks', 'Native', 'CPU saved (%)', 'RSS saved (%)', 'Footprint saved (%)',
                 'FPS delta', 'Skip delta'], (c.values() for c in changes))
    lines += ['## Every presentation interval', '']
    show(lines, ['Tracks', 'P5.5', 'P5.6'],
         ([n, f'[Before](frames/before-{n}.csv)', f'[After](frames/after-{n}.csv)'] for n in TRACKS))
    if extras:
        write_csv(dest / 'extra.csv', extras)
        lines += ['## Additional runs', '',
                  'Audio output rates changed between processes. For each track count, we used '
                  'the first run with a matching earlier rate on the other build and paired it '
                  'with the closest such run. Attempt numbers follow execution order within '
                  'each track count. The [extra processes](extra.csv) are excluded from the '
                  'paired results above.', '']
        show(lines, ['Attempt', *headers.split('|')],
             ([r['attempt'], *(r[k] for k in fields.split())] for r in extras))
        for r in extras:
            stem = f"extra-{r['attempt']}-{r['build']}-{r['tracks']}"
            lines.append(f'- [{stem} at {r["audio_hz"]} Hz](frames/{stem}.csv)')
        lines.append('')
    lines += ['## Short selection runs', '', '[Processes](probes.csv) · [Intervals](probe_frames.csv)', '',
              'These P5.6 runs stop at or past frame 360. They are separate from the sustained '
              'measurements above. A late clock correction can jump beyond the requested end.', '']
    show(lines, headers.split('|'), ([r[k] for k in fields.split()] for r in probes))
    (dest / 'measurements.md').write_text('\n'.join(lines), encoding='utf-8')
    print(dest)


if __name__ == '__main__':
    report(Path(sys.argv[1]))
