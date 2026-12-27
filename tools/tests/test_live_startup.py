import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from live_startup import summarize


class LiveStartupTests(unittest.TestCase):
    def test_failed_trials_stay_in_denominator(self):
        summary = summarize([
            dict(case="fast", first_action_ms=12, edit_ms=[5, 2, 3]),
            dict(case="fast", first_action_ms=16, edit_ms=[9, 9, 9]),
            dict(case="slow", error="timeout"),
            dict(case="slow", checks={"input_handler": False}),
        ], 2)
        self.assertEqual(summary["fast"]["median_first_action_ms"], 14)
        self.assertEqual(summary["slow"]["failed"], 2)
        self.assertIsNone(summary["slow"]["median_first_action_ms"])
        self.assertEqual(summary["slow"]["edit_samples"], 0)

    def test_percentile_needs_a_hundred_verified_samples(self):
        rows = [dict(case="fast", first_action_ms=1, edit_ms=list(range(100, 0, -1))),
                dict(case="slow", first_action_ms=1, edit_ms=list(range(99)))]
        summary = summarize(rows, 1)
        self.assertEqual(summary["fast"]["p95_edit_ms"], 95)
        self.assertNotIn("p95_edit_ms", summary["slow"])
