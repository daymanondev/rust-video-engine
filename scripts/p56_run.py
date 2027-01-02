"""Run five-minute macOS playback traces in separate desktop processes."""

import argparse
import fcntl
import hashlib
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
    # A final CSV is the completion marker. An interruption leaves only
    # temporary files, even if the engine never flushed its first interval.
    result = folder / (name + '.csv')
    log_path = folder / (name + '.log')
    if result.exists():
        if not result.stat().st_size or 'peak memory footprint' not in log_path.read_text():
            raise ValueError(f'Invalid completed trace {name}')
        print(f'Reusing {name}', flush=True)
        return
    pending = folder / (name + '.csv.partial')
    env = dict(os.environ, LC_ALL='C')
    env.pop('RVE_TIMELINE_NATIVE', None)
    env.pop('RVE_DECODER', None)
    if native == 0:
        env['RVE_DECODER'] = 'cpu'
    else:
        env['RVE_TIMELINE_NATIVE'] = str(native)
    print(f'Starting {name} with {native} native lanes', flush=True)
    with pending.open('w') as csv, log_path.open('w') as log:
        start = time.monotonic()
        subprocess.run(['/usr/bin/time', '-l', str(binary.resolve(strict=True)), 'timeline',
                        'trace', str(path), 'ui', str(end)], stdout=csv, stderr=log,
                       env=env, check=True)
    if not pending.stat().st_size or 'peak memory footprint' not in log_path.read_text():
        raise ValueError(f'Incomplete trace {name}')
    pending.replace(result)
    print(f'Finished {name} in {time.monotonic() - start:.1f} seconds', flush=True)


PROBE_END = 360
PROBES = [(n, k) for n in TRACKS for k in (0, 1, 2, 4, 8) if k <= n]


def rate(folder, name):
    log = (folder / (name + '.log')).read_text()
    rates = re.findall(r'^Audio rate=(\d+)$', log, re.M)
    if len(rates) != 1:
        raise ValueError(f'Expected one output sample rate for {name}')
    return int(rates[0])


def attempts(folder, n):
    """List both originals, the immediate repeat and any final rate checks in order."""
    names = [f'before-{n}', f'after-{n}']
    if (folder / f'repeat-before-{n}.csv').exists():
        names.append(f'repeat-before-{n}')
    for i in range(1, 4):
        files = [f'check{i}-{b}-{n}' for b in ('before', 'after')
                 if (folder / f'check{i}-{b}-{n}.csv').exists()]
        if len(files) > 1:
            raise ValueError('Ambiguous repeat order')
        names.extend(files)
    return names


def build_of(name):
    return name.split('-')[-2]


def pair(folder, n):
    """Stop at the first matching pair, using the nearest earlier opposite build."""
    seen = {}
    for name in attempts(folder, n):
        hz = rate(folder, name)
        build = build_of(name)
        other = 'before' if build == 'after' else 'after'
        if (other, hz) in seen:
            return {build: name, other: seen[other, hz]}
        seen[build, hz] = name
    return {}


def match(args):
    limit = int((args.folder / 'native-limit').read_text())
    for n in TRACKS:
        path = project(args.media, args.folder, n)
        for i in range(1, 4):
            if pair(args.folder, n):
                break
            # Read the current rate without changing the user's audio settings.
            devices = json.loads(subprocess.check_output(
                ['system_profiler', 'SPAudioDataType', '-json']))['SPAudioDataType']
            output, = [d for group in devices for d in group.get('_items', [])
                       if d.get('coreaudio_default_audio_output_device') == 'spaudio_yes']
            hz = int(output['coreaudio_device_srate'])
            names = attempts(args.folder, n)
            if any(name.startswith(f'check{i}-') for name in names):
                continue
            before = any(build_of(s) == 'after' and rate(args.folder, s) == hz for s in names)
            build = 'before' if before else 'after'
            binary = args.baseline if before else args.binary
            trace(binary, path, args.folder, f'check{i}-{build}-{n}',
                  0 if before else min(n, limit), END)
        if not pair(args.folder, n):
            raise ValueError(f'Unstable audio output rate at {n} tracks')


def fingerprint(path):
    digest = hashlib.sha256()
    with path.open('rb') as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b''):
            digest.update(block)
    return digest.hexdigest()


def inputs(args):
    files = [args.baseline, args.binary, args.media / 'uhd60-8.rvt']
    template = json.loads(files[-1].read_text())
    files.extend(args.media / lane[0]['path'] for lane in template['tracks'])
    config = dict(mode=args.mode, native=args.native, files=[fingerprint(p) for p in files])
    # Preserve compatibility with existing P5.6 manifests.
    for flag in ('mixed_reference', 'candidate_first'):
        if getattr(args, flag, False):
            config[flag] = True
    return config


def run(args):
    # Pin both binaries and all streams before reusing any completed process.
    manifest = args.folder / 'inputs.json'
    current = inputs(args)
    if manifest.exists():
        if json.loads(manifest.read_text()) != current:
            raise ValueError('Inputs changed. Start a new benchmark directory.')
    else:
        if any(args.folder.glob('*.csv')):
            raise ValueError('Missing input manifest for existing traces')
        manifest.write_text(json.dumps(current))
    (args.folder / 'native-limit').write_text(f'{args.native}\n')
    if args.mode != 'full':
        from p56_report import comparison, process
        from p5_report import write_csv

        end = 900  # 15 seconds includes one synchronized cut at index 720.
        runs, changes = [], []
        for n in TRACKS if args.mode == 'quick' else (8,):
            path = project(args.media, args.folder, n)
            count = min(args.native, n)
            pair = [('before', args.baseline, count if args.mixed_reference else 0),
                    ('after', args.binary, count)]
            if args.candidate_first:
                pair.reverse()
            for label, binary, count in pair:
                name = f'quick-{label}-{n}'
                trace(binary, path, args.folder, name, count, end)
                stats, _ = process(args.folder, name, n, end, count)
                runs.append(stats)
                print(f"{label} {n} tracks, {stats['cpu_pct']:.1f}% CPU, "
                      f"{stats['process_rss_mib']:.1f} MiB, {stats['fps']:.2f} FPS, "
                      f"{stats['skipped']} skipped", flush=True)
            if args.candidate_first:
                runs[-2:] = runs[-2:][::-1]
            changes.append(comparison(*runs[-2:]))
        write_csv(args.folder / 'screen.csv', runs)
        write_csv(args.folder / 'screen-changes.csv', changes)
        return

    for n in TRACKS:
        path = project(args.media, args.folder, n)
        trace(args.baseline, path, args.folder, f'before-{n}', 0, END)
    for n, k in PROBES:
        path = project(args.media, args.folder, n)
        trace(args.binary, path, args.folder, f'probe-{n}-{k}', k, PROBE_END)
    for n in reversed(TRACKS):
        path = project(args.media, args.folder, n)
        trace(args.binary, path, args.folder, f'after-{n}', min(n, args.native), END)
    match(args)
    from p56_report import report
    report(args.folder)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('folder', type=Path)
    parser.add_argument('media', type=Path)
    parser.add_argument('baseline', type=Path)
    parser.add_argument('binary', type=Path)
    parser.add_argument('native', type=int, choices=range(9))
    parser.add_argument('mode', choices=('full', 'quick', 'quick8'))
    parser.add_argument('--mixed-reference', action='store_true',
                        help='Use the candidate native lane limit on a P5.6 reference')
    parser.add_argument('--candidate-first', action='store_true',
                        help='Reverse execution order within quick pairs')
    args = parser.parse_args()
    if (args.mixed_reference or args.candidate_first) and args.mode == 'full':
        parser.error('Quick comparison flags require quick or quick8')
    if args.mixed_reference and not args.native:
        parser.error('A mixed reference requires native lanes')
    args.folder.mkdir(parents=True, exist_ok=True)
    with (args.folder / '.lock').open('a') as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        run(args)
