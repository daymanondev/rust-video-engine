"""Check interval classification, including playback clock corrections."""

import unittest

from p58_report import region


class RegionTests(unittest.TestCase):
    def test_first_interval_is_startup(self):
        self.assertEqual(region({'frame': '5', 'skipped': '4'}, True), 'start')

    def test_cut_window_is_inclusive(self):
        for frame in range(717, 724):
            expected = 'cut' if 718 <= frame <= 722 else 'steady'
            self.assertEqual(region({'frame': str(frame), 'skipped': '0'}, False), expected)

    def test_jump_across_cut_stays_in_cut_statistics(self):
        self.assertEqual(region({'frame': '730', 'skipped': '12'}, False), 'cut')
        self.assertEqual(region({'frame': '730', 'skipped': '7'}, False), 'steady')


if __name__ == '__main__':
    unittest.main()
