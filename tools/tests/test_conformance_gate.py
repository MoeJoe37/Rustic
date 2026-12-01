"""Unit tests for tools/conformance_gate.py (`release.compatibility`)."""

from __future__ import annotations

import json
from pathlib import Path
import sys
import tempfile
import unittest

TOOLS_DIR = Path(__file__).resolve().parents[1]
REPO_ROOT = TOOLS_DIR.parent
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

import conformance_gate  # noqa: E402


class ConformanceGateTest(unittest.TestCase):
    def test_repository_manifests_pass_all_conformance_gates(self) -> None:
        results = conformance_gate.evaluate_all(REPO_ROOT)
        self.assertEqual(len(results), 7)
        for result in results:
            self.assertTrue(
                result.ok,
                f"suite {result.suite_id} failed unexpectedly: {result.errors}",
            )
            self.assertGreaterEqual(result.passing, result.floor)

        json_report = json.loads(conformance_gate.render_json(results))
        self.assertTrue(json_report["ok"])
        self.assertEqual(len(json_report["suites"]), 7)

        md_report = conformance_gate.render_markdown(results)
        self.assertIn("# Rustic Conformance Gate Report", md_report)
        self.assertIn("`wpt-web`", md_report)
        self.assertIn("`test262`", md_report)
        self.assertIn("`site-corpus`", md_report)
        self.assertNotIn("## Failures", md_report)

    def test_floor_breach_causes_gate_failure(self) -> None:
        results = conformance_gate.evaluate_all(
            REPO_ROOT,
            floors={"wpt-web": 999_999_999},
        )
        by_id = {r.suite_id: r for r in results}
        self.assertFalse(by_id["wpt-web"].ok)
        self.assertTrue(any("below floor" in err for err in by_id["wpt-web"].errors))

        md = conformance_gate.render_markdown(results)
        self.assertIn("## Failures", md)
        self.assertIn("`wpt-web`", md)

    def test_missing_manifests_fail_explicitly(self) -> None:
        import contextlib
        import io

        with tempfile.TemporaryDirectory() as empty_repo:
            results = conformance_gate.evaluate_all(Path(empty_repo))
            self.assertTrue(all(not r.ok for r in results))
            buf = io.StringIO()
            with contextlib.redirect_stdout(buf):
                rc = conformance_gate.main(["--repo-root", empty_repo, "--json", "--check"])
            self.assertEqual(rc, 1)
            payload = json.loads(buf.getvalue())
            self.assertFalse(payload["ok"])

    def test_malformed_json_manifest_fails_explicitly(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            target = root / "crates/rustic-cli/tests/fixtures/wpt-web/expectations.json"
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_text("{not valid json", encoding="utf-8")
            result = conformance_gate.check_wpt_web(root, floor=1)
            self.assertFalse(result.ok)
            self.assertTrue(any("failed to parse" in err for err in result.errors))


if __name__ == "__main__":
    unittest.main()
