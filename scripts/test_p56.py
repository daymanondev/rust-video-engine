"""Fast checks for interrupted traces and audio-rate pairing without media or a GPU."""

import csv
import json
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import p56_run as runner


class PlaybackTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.folder = Path(tmp.name)

    def opened(self, name, rate):
        (self.folder / f'{name}.log').write_text(f'Audio rate={rate}\n')
        (self.folder / f'{name}.csv').touch()

    def test_first_match_uses_nearest_opposite_build(self):
        self.opened('before-4', 24000)
        self.opened('after-4', 48000)
        self.opened('repeat-before-4', 24000)
        self.assertFalse(runner.pair(self.folder, 4))
        self.opened('check1-after-4', 24000)
        self.assertEqual(runner.pair(self.folder, 4),
                         dict(before='repeat-before-4', after='check1-after-4'))

    @patch('p56_run.subprocess.run')
    def test_restart_only_partial_process(self, command):
        def finish(*args, stdout, stderr, **kwargs):
            stdout.write('frame\n1\n')
            stderr.write('1 peak memory footprint\n')

        args = (Path(__file__), self.folder / 'project.rvt', self.folder, 'before-4', 0, 1)
        command.side_effect = KeyboardInterrupt
        with self.assertRaises(KeyboardInterrupt):
            runner.trace(*args)
        self.assertFalse((self.folder / 'before-4.csv').exists())
        command.side_effect = finish
        runner.trace(*args)
        runner.trace(*args)
        self.assertEqual(command.call_count, 2)

    @patch('p56_run.project')
    @patch('p56_run.trace')
    @patch('p56_report.process')
    @patch('p56_run.inputs', return_value={})
    def test_mixed_quick8_preserves_labels_when_reversed(self, inputs, process, trace, project):
        args = SimpleNamespace(folder=self.folder, mode='quick8', native=4, media=self.folder,
                               mixed_reference=True, candidate_first=True,
                               baseline='old', binary='new')
        def measurement(folder, stem, lanes, end, expected):
            return dict(cpu_pct=50 if 'after' in stem else 100, process_rss_mib=30,
                        footprint_mib=50, fps=60, skipped=0, audio_hz=48000,
                        native_tracks=expected, tracks=lanes), []
        process.side_effect = measurement
        runner.run(args)
        calls = [(c.args[0], *c.args[3:]) for c in trace.call_args_list]
        self.assertEqual(calls, [('new', 'quick-after-8', 4, 900), ('old', 'quick-before-8', 4, 900)])
        with (self.folder / 'screen-changes.csv').open() as stream:
            result, = csv.DictReader(stream)
        self.assertEqual(float(result['cpu_reduction_pct']), 50)

    def test_inputs_must_match(self):
        clip = self.folder / 'source.mp4'
        clip.write_bytes(b'original')
        template = {'tracks': [[{'path': clip.name}]]}
        (self.folder / 'uhd60-8.rvt').write_text(json.dumps(template))
        args = SimpleNamespace(folder=self.folder, media=self.folder, native=4,
                               mode='full', baseline=Path(__file__), binary=Path(__file__))
        manifest = self.folder / 'inputs.json'
        manifest.write_text(json.dumps(runner.inputs(args)))
        clip.write_bytes(b'changed')
        with self.assertRaisesRegex(ValueError, 'Inputs changed'):
            runner.run(args)
        clip.write_bytes(b'original')
        args.mode = 'quick8'
        with self.assertRaisesRegex(ValueError, 'Inputs changed'):
            runner.run(args)


if __name__ == '__main__':
    unittest.main()
