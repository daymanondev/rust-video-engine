"""Run five-minute macOS playback traces in separate desktop processes."""

import argparse
import json
import os
import re
from pathlib import Path
import subprocess
import time

TRACKS = (1, 2, 4, 8)
END = 18000


def project(media, output, lanes):
    template = json.loads((media / 'uhd60-8.rvt').read_text())
    if template['rate'] != [60, 1] or template['size'] != [2160, 3840]:
        raise ValueError('Expected the P5.5 UHD60 encodes')
    if len(template['tracks']) != 8:
        raise ValueError('Expected eight independent tracks')
    template['tracks'] = template['tracks'][:lanes]
    for i, lane in enumerate(template['tracks']):
        clip, = lane
        if clip['length'] != 720 or clip['source'] != 0 or clip['muted']:
            raise ValueError('Expected 12-second clips with audio')
        clip.update(path=str((media / clip['path']).resolve(strict=True)),
                    opacity=1 / (i + 1), gain=1 / lanes)
        # Keep one tail clip so the trace can present index 18000.
        lane[:] = [dict(clip, at=k * 720) for k in range(26)]
    path = output / f'project-{lanes}.rvt'
    contents = json.dumps(template, indent=2)
    if path.exists() and path.read_text() != contents:
        raise ValueError('The project changed between builds')
    path.write_text(contents)
    return path


def trace(binary, path, folder, name, native, end):
    env = dict(os.environ, LC_ALL='C')
    env.pop('RVE_TIMELINE_NATIVE', None)
    env.pop('RVE_DECODER', None)
    if native == 0:
        env['RVE_DECODER'] = 'cpu'
    else:
        env['RVE_TIMELINE_NATIVE'] = str(native)
    print(f'Starting {name} with {native} native lanes', flush=True)
    with (folder / (name + '.csv')).open('x') as csv, (folder / (name + '.log')).open('x') as log:
        start = time.monotonic()
        subprocess.run(['/usr/bin/time', '-l', str(binary.resolve(strict=True)), 'timeline',
                        'trace', str(path), 'ui', str(end)], stdout=csv, stderr=log,
                       env=env, check=True)
        print(f'Finished {name} in {time.monotonic() - start:.1f} seconds', flush=True)


PROBE_END = 360
PROBES = [(n, k) for n in TRACKS for k in (0, 1, 2, 4, 8) if k <= n]


def rate(folder, name):
    log = (folder / (name + '.log')).read_text()
    rates = re.findall(r'^Audio rate=(\d+)$', log, re.M)
    if len(rates) != 1:
        raise ValueError(f'Expected one output sample rate for {name}')
    return int(rates[0])


def run(args):
    args.folder.mkdir(parents=True, exist_ok=True)
    if args.build == 'probe':
        for n, k in PROBES:
            path = project(args.media, args.folder, n)
            trace(args.binary, path, args.folder, f'probe-{n}-{k}', k, PROBE_END)
        return
    if args.build == 'after':
        with (args.folder / 'native-limit').open('x') as limit:
            print(args.native, file=limit)
    order = TRACKS if args.build == 'before' else reversed(TRACKS)
    for n in order:
        path = project(args.media, args.folder, n)
        native = 0 if args.build == 'before' else min(n, args.native)
        trace(args.binary, path, args.folder, f'{args.build}-{n}', native, END)
        if args.build == 'after' and args.baseline is not None:
            before, after = f'before-{n}', f'after-{n}'
            if rate(args.folder, before) != rate(args.folder, after):
                print(f'Audio output rate changed for {n} tracks. Repeating the baseline.', flush=True)
                trace(args.baseline, path, args.folder, 'repeat-' + before, 0, END)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('folder', type=Path)
    parser.add_argument('media', type=Path)
    parser.add_argument('binary', type=Path)
    parser.add_argument('build', choices=('before', 'probe', 'after'))
    parser.add_argument('--native', type=int, choices=range(9))
    parser.add_argument('--baseline', type=Path, help='Repeat unmatched output rates with this binary')
    args = parser.parse_args()
    if args.build == 'after' and args.native is None:
        parser.error('Specify the native track limit for the candidate')
    run(args)
