"""Rules of the M12 performance-leadership gate (PERF-13)."""

import copy
import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

import leadership_gate as gate  # noqa: E402


def cell(median, spread=0.01):
    return {"median": median, "low": median * (1 - spread), "high": median * (1 + spread)}


def leading_device():
    """A device where Rustic leads every metric by 20%."""
    metrics = {}
    for metric, (direction, _) in gate.METRICS.items():
        best = 100.0
        rustic = best * 1.25 if direction == "higher" else best * 0.8
        metrics[metric] = {"engines": {"rustic": cell(rustic), "chrome": cell(best),
                                       "firefox": cell(best * 1.1 if direction == "lower" else best * 0.9),
                                       "webkit": cell(best * 1.2 if direction == "lower" else best * 0.8)}}
    return {"settings": "default", "metrics": metrics}


def leading_results():
    return {"devices": {label: leading_device() for label in gate.REQUIRED_DEVICES}}


class GateTest(unittest.TestCase):
    def test_leading_everywhere_passes(self):
        rows, failures = gate.evaluate(leading_results(), set())
        self.assertEqual(failures, [])
        self.assertTrue(all(row["pass"] for row in rows))

    def test_empty_results_fail_for_every_device(self):
        _, failures = gate.evaluate({"devices": {}}, set())
        self.assertEqual(len(failures), len(gate.REQUIRED_DEVICES))

    def test_nine_percent_lead_is_not_enough(self):
        results = leading_results()
        engines = results["devices"]["linux-x64"]["metrics"]["page_load"]["engines"]
        engines["rustic"] = cell(91.0)
        _, failures = gate.evaluate(results, set())
        self.assertEqual(len(failures), 1)
        self.assertIn("linux-x64/page_load", failures[0])

    def test_overlapping_intervals_fail_even_with_a_lead(self):
        results = leading_results()
        engines = results["devices"]["macos-arm64"]["metrics"]["speedometer3"]["engines"]
        engines["rustic"] = {"median": 125.0, "low": 95.0, "high": 130.0}
        _, failures = gate.evaluate(results, set())
        self.assertTrue(any("intervals overlap" in failure for failure in failures))

    def test_score_direction_is_respected(self):
        results = leading_results()
        engines = results["devices"]["linux-x64"]["metrics"]["jetstream2"]["engines"]
        engines["rustic"] = cell(80.0)  # a lower score is worse
        _, failures = gate.evaluate(results, set())
        self.assertTrue(any("jetstream2" in failure for failure in failures))

    def test_missing_competitor_fails_but_webkit_may_be_absent_on_windows(self):
        results = leading_results()
        del results["devices"]["windows-x64"]["metrics"]["energy"]["engines"]["webkit"]
        self.assertEqual(gate.evaluate(results, set())[1], [])
        del results["devices"]["linux-x64"]["metrics"]["energy"]["engines"]["webkit"]
        _, failures = gate.evaluate(results, set())
        self.assertEqual(failures, ["linux-x64/energy/webkit: not measured (missing)"])

    def test_responsiveness_must_not_be_worse_and_must_lead_in_aggregate(self):
        results = leading_results()
        metrics = results["devices"]["linux-x64"]["metrics"]
        metrics["interaction_p95"]["engines"]["rustic"] = cell(99.0)
        metrics["scroll_dropped_frames"]["engines"]["rustic"] = cell(95.0)
        _, failures = gate.evaluate(results, set())
        self.assertEqual(len(failures), 1)
        self.assertIn("responsiveness: aggregate", failures[0])
        metrics["interaction_p95"]["engines"]["rustic"] = cell(101.0)
        _, failures = gate.evaluate(results, set())
        self.assertTrue(any("interaction_p95: worse" in failure for failure in failures))

    def test_subtest_more_than_five_percent_worse_needs_a_reviewed_exception(self):
        results = leading_results()
        metric = results["devices"]["linux-x64"]["metrics"]["speedometer3"]
        metric["subtests"] = {"TodoMVC-React": {"rustic": cell(90.0), "chrome": cell(100.0)}}
        _, failures = gate.evaluate(results, set())
        self.assertEqual(len(failures), 1)
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "exceptions.json"
            entry = {"device": "linux-x64", "metric": "speedometer3", "subtest": "TodoMVC-React"}
            path.write_text(json.dumps([dict(entry, reviewed=False, published="https://x")]), encoding="utf-8")
            self.assertEqual(len(gate.evaluate(results, gate.load_exceptions(path))[1]), 1)
            path.write_text(json.dumps([dict(entry, reviewed=True, published="https://example.org/e")]),
                            encoding="utf-8")
            self.assertEqual(gate.evaluate(results, gate.load_exceptions(path))[1], [])

    def test_weakened_settings_fail(self):
        results = leading_results()
        results["devices"]["linux-x64"]["settings"] = "shields-off"
        _, failures = gate.evaluate(results, set())
        self.assertEqual(len(failures), 1)

    def test_malformed_interval_fails(self):
        results = copy.deepcopy(leading_results())
        results["devices"]["linux-x64"]["metrics"]["energy"]["engines"]["rustic"] = {"median": 50.0}
        _, failures = gate.evaluate(results, set())
        self.assertIn("no 95% interval", failures[0])

    def test_render_states_the_result(self):
        rows, failures = gate.evaluate({"devices": {}}, set())
        self.assertIn("**Result: FAIL**", gate.render(rows, failures))


if __name__ == "__main__":
    unittest.main()
