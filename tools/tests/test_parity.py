"""Unit tests for tools/parity_inventory.py (PAR-01) and tools/wpt_parity.py (PAR-02)."""

from __future__ import annotations

import contextlib
import io
import json
from pathlib import Path
import sys
import tempfile
import unittest

TOOLS_DIR = Path(__file__).resolve().parents[1]
REPO_ROOT = TOOLS_DIR.parent
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

import parity_inventory  # noqa: E402
import wpt_parity  # noqa: E402


def _write_json(path: Path, payload: object) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")
    return path


class ParityInventoryTest(unittest.TestCase):
    def _minimal_catalog(self, root: Path) -> Path:
        return _write_json(
            root / "progress/catalog.json",
            {
                "groups": [
                    {
                        "id": "web",
                        "features": [
                            {"id": "web.window", "milestone": "M5", "status": "complete"},
                            {"id": "web.performance", "milestone": "M11", "status": "planned"},
                        ],
                    },
                    {
                        "id": "devices",
                        "features": [
                            {"id": "devices.hardware", "milestone": "M11", "status": "planned"},
                        ],
                    },
                    {
                        "id": "security",
                        "features": [
                            {"id": "security.privacy", "milestone": "M10", "status": "complete"},
                        ],
                    },
                ]
            },
        )

    def test_repo_bcd_snapshot_passes_inventory_check(self) -> None:
        snapshot_path = REPO_ROOT / parity_inventory.DEFAULT_SNAPSHOT_REL
        catalog_path = REPO_ROOT / parity_inventory.DEFAULT_CATALOG_REL

        report = parity_inventory.evaluate_inventory(
            snapshot_path=snapshot_path,
            catalog_path=catalog_path,
            strict_catalog=True,
        )
        self.assertTrue(report.ok, f"inventory check failed unexpectedly: {report.errors}")
        self.assertGreaterEqual(report.total_features, 80)
        self.assertGreater(report.decision_counts["implemented"], 0)
        self.assertGreater(report.decision_counts["planned"], 0)
        self.assertGreater(report.decision_counts["declined"], 0)
        self.assertGreater(report.engine_tier_counts["all_three"], 0)
        self.assertGreater(report.engine_tier_counts["one_engine"], 0)
        self.assertEqual(report.catalog_drift, [])

        summary = parity_inventory.render_summary(report)
        self.assertIn("release.inventory", summary)
        self.assertIn("**PASS**", summary)

        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = parity_inventory.main(["--repo-root", str(REPO_ROOT), "--json", "--check"])
        self.assertEqual(rc, 0)
        payload = json.loads(buf.getvalue())
        self.assertTrue(payload["ok"])
        self.assertEqual(payload["total_features"], report.total_features)

    def test_unknown_catalog_id_fails(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            catalog = self._minimal_catalog(root)
            snapshot = _write_json(
                root / "tests/parity/bcd_snapshot.json",
                {
                    "bcd_version": "5.6.24",
                    "pinned_date": "2026-12-01",
                    "engines": ["chrome", "firefox", "safari"],
                    "features": [
                        {
                            "bcd_path": "api.FakeFeature",
                            "shipped_in": ["chrome", "firefox", "safari"],
                            "catalog_id": "nonexistent.capability",
                            "decision": "planned",
                        }
                    ],
                },
            )
            report = parity_inventory.evaluate_inventory(snapshot, catalog)
            self.assertFalse(report.ok)
            self.assertTrue(any("unknown catalog_id" in err for err in report.errors))

            buf = io.StringIO()
            with contextlib.redirect_stdout(buf):
                rc = parity_inventory.main(
                    ["--snapshot", str(snapshot), "--catalog", str(catalog), "--check"]
                )
            self.assertEqual(rc, 1)

    def test_unmapped_feature_fails(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            catalog = self._minimal_catalog(root)
            snapshot = _write_json(
                root / "tests/parity/bcd_snapshot.json",
                {
                    "bcd_version": "5.6.24",
                    "pinned_date": "2026-12-01",
                    "engines": ["chrome", "firefox", "safari"],
                    "features": [
                        {
                            "bcd_path": "api.Unmapped",
                            "shipped_in": ["chrome", "firefox"],
                            "catalog_id": "",
                            "decision": "planned",
                        }
                    ],
                },
            )
            report = parity_inventory.evaluate_inventory(snapshot, catalog)
            self.assertFalse(report.ok)
            self.assertTrue(any("unmapped feature" in err for err in report.errors))

    def test_three_engine_declined_without_adr_fails(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            catalog = self._minimal_catalog(root)
            snapshot = _write_json(
                root / "tests/parity/bcd_snapshot.json",
                {
                    "bcd_version": "5.6.24",
                    "pinned_date": "2026-12-01",
                    "engines": ["chrome", "firefox", "safari"],
                    "features": [
                        {
                            "bcd_path": "api.Navigator.plugins",
                            "shipped_in": ["chrome", "firefox", "safari"],
                            "catalog_id": "security.privacy",
                            "decision": "declined",
                            "reason": "Fingerprinting risk.",
                        }
                    ],
                },
            )
            report = parity_inventory.evaluate_inventory(snapshot, catalog)
            self.assertFalse(report.ok)
            self.assertTrue(any("3-engine declined" in err for err in report.errors))

    def test_one_engine_declined_without_reason_fails(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            catalog = self._minimal_catalog(root)
            snapshot = _write_json(
                root / "tests/parity/bcd_snapshot.json",
                {
                    "bcd_version": "5.6.24",
                    "pinned_date": "2026-12-01",
                    "engines": ["chrome", "firefox", "safari"],
                    "features": [
                        {
                            "bcd_path": "api.USB",
                            "shipped_in": ["chrome"],
                            "catalog_id": "devices.hardware",
                            "decision": "declined",
                            "adr": "docs/adr/0115-hardware-device-apis-privacy.md",
                        }
                    ],
                },
            )
            report = parity_inventory.evaluate_inventory(snapshot, catalog)
            self.assertFalse(report.ok)
            self.assertTrue(any("non-empty reviewed 'reason'" in err for err in report.errors))

    def test_duplicate_bcd_path_fails(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            catalog = self._minimal_catalog(root)
            snapshot = _write_json(
                root / "tests/parity/bcd_snapshot.json",
                {
                    "bcd_version": "5.6.24",
                    "pinned_date": "2026-12-01",
                    "engines": ["chrome", "firefox", "safari"],
                    "features": [
                        {
                            "bcd_path": "api.Document",
                            "shipped_in": ["chrome", "firefox", "safari"],
                            "catalog_id": "web.window",
                            "decision": "implemented",
                        },
                        {
                            "bcd_path": "api.Document",
                            "shipped_in": ["chrome", "firefox", "safari"],
                            "catalog_id": "web.window",
                            "decision": "implemented",
                        },
                    ],
                },
            )
            report = parity_inventory.evaluate_inventory(snapshot, catalog)
            self.assertFalse(report.ok)
            self.assertTrue(any("duplicate bcd_path" in err for err in report.errors))

    def test_catalog_drift_reported_and_strict_mode_fails(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            catalog = self._minimal_catalog(root)
            snapshot = _write_json(
                root / "tests/parity/bcd_snapshot.json",
                {
                    "bcd_version": "5.6.24",
                    "pinned_date": "2026-12-01",
                    "engines": ["chrome", "firefox", "safari"],
                    "features": [
                        {
                            "bcd_path": "api.PerformanceObserver",
                            "shipped_in": ["chrome", "firefox", "safari"],
                            "catalog_id": "web.performance",
                            "decision": "implemented",
                        }
                    ],
                },
            )
            default_report = parity_inventory.evaluate_inventory(snapshot, catalog, strict_catalog=False)
            self.assertTrue(default_report.ok)
            self.assertEqual(len(default_report.catalog_drift), 1)

            strict_report = parity_inventory.evaluate_inventory(snapshot, catalog, strict_catalog=True)
            self.assertFalse(strict_report.ok)
            self.assertTrue(any("catalog drift" in err for err in strict_report.errors))


class WptParityTest(unittest.TestCase):
    def test_repo_wpt_reference_passes_parity_check(self) -> None:
        report = wpt_parity.evaluate_wpt_parity(REPO_ROOT)
        self.assertTrue(report.ok, f"WPT parity failed unexpectedly: {report.errors}")
        self.assertEqual(len(report.directories), 11)
        self.assertGreater(report.total_subtests, 8000)
        self.assertGreaterEqual(report.overall_rustic_rate, 98.0)
        self.assertGreater(report.interop_focus_total, 0)

        for entry in report.directories:
            self.assertTrue(entry.ok, f"directory {entry.directory} failed: {entry.errors}")
            self.assertGreaterEqual(entry.rustic_pass_rate, entry.best_engine_rate)
            self.assertGreaterEqual(entry.delta, 0.0)

        summary = wpt_parity.render_summary(report)
        self.assertIn("release.interop", summary)
        self.assertIn("Interop focus areas", summary)
        self.assertNotIn("## Parity Failures", summary)

        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = wpt_parity.main(["--repo-root", str(REPO_ROOT), "--json", "--check"])
        self.assertEqual(rc, 0)
        payload = json.loads(buf.getvalue())
        self.assertTrue(payload["ok"])
        self.assertEqual(len(payload["directories"]), 11)

    def test_wpt_directory_below_best_engine_fails_check(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            ref = _write_json(
                root / "tests/parity/wpt_reference.json",
                {
                    "upstream_repository": "web-platform-tests/wpt",
                    "upstream_revision": "deadbeef",
                    "pinned_date": "2026-12-01",
                    "engines": ["blink", "gecko", "webkit"],
                    "directories": {
                        "dom": {
                            "focus_area": "DOM",
                            "interop_focus": True,
                            "reference_pass_rates": {
                                "blink": 90.0,
                                "gecko": 95.0,
                                "webkit": 88.0,
                            },
                        }
                    },
                },
            )
            exp = _write_json(
                root / "tests/wpt-web/expectations.json",
                {
                    "dom/test.html": [
                        {"name": "t1", "status": "PASS"},
                        {"name": "t2", "status": "PASS"},
                        {"name": "t3", "status": "FAIL"},
                        {"name": "t4", "status": "FAIL"},
                    ]
                },
            )
            report = wpt_parity.evaluate_wpt_parity(root, reference_path=ref, expectations_path=exp)
            self.assertFalse(report.ok)
            self.assertEqual(report.directories[0].rustic_pass_rate, 50.0)
            self.assertEqual(report.directories[0].best_engine, "gecko")
            self.assertEqual(report.directories[0].best_engine_rate, 95.0)
            self.assertEqual(report.directories[0].delta, -45.0)
            self.assertTrue(any("below best engine gecko" in err for err in report.directories[0].errors))

            buf = io.StringIO()
            with contextlib.redirect_stdout(buf):
                rc = wpt_parity.main(
                    ["--repo-root", str(root), "--reference", str(ref), "--expectations", str(exp), "--check"]
                )
            self.assertEqual(rc, 1)
            self.assertIn("## Parity Failures", buf.getvalue())

    def test_missing_required_wpt_directory_fails(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            ref = _write_json(
                root / "tests/parity/wpt_reference.json",
                {
                    "upstream_repository": "web-platform-tests/wpt",
                    "upstream_revision": "deadbeef",
                    "pinned_date": "2026-12-01",
                    "engines": ["blink", "gecko", "webkit"],
                    "directories": {
                        "missing-dir": {
                            "focus_area": "Missing",
                            "interop_focus": False,
                            "reference_pass_rates": {"blink": 90.0, "gecko": 85.0, "webkit": 80.0},
                        }
                    },
                },
            )
            exp = _write_json(
                root / "tests/wpt-web/expectations.json",
                {"dom/test.html": [{"name": "t1", "status": "PASS"}]},
            )
            report = wpt_parity.evaluate_wpt_parity(root, reference_path=ref, expectations_path=exp)
            self.assertFalse(report.ok)
            self.assertTrue(
                any("no measured subtests found" in err for err in report.directories[0].errors)
            )

    def test_wpt_revision_mismatch_fails(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            ref = _write_json(
                root / "tests/parity/wpt_reference.json",
                {
                    "upstream_repository": "web-platform-tests/wpt",
                    "upstream_revision": "rev-a",
                    "pinned_date": "2026-12-01",
                    "engines": ["blink", "gecko", "webkit"],
                    "directories": {
                        "dom": {
                            "focus_area": "DOM",
                            "interop_focus": True,
                            "reference_pass_rates": {"blink": 100.0, "gecko": 100.0, "webkit": 100.0},
                        }
                    },
                },
            )
            _write_json(
                root / "tests/wpt-web/manifest.json",
                {"upstream_revision": "rev-b"},
            )
            exp = _write_json(
                root / "tests/wpt-web/expectations.json",
                {"dom/test.html": [{"name": "t1", "status": "PASS"}]},
            )
            report = wpt_parity.evaluate_wpt_parity(root, reference_path=ref, expectations_path=exp)
            self.assertFalse(report.ok)
            self.assertTrue(any("WPT revision mismatch" in err for err in report.errors))

    def test_wpt_preaggregated_results_format_supported(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            ref = _write_json(
                root / "tests/parity/wpt_reference.json",
                {
                    "upstream_repository": "web-platform-tests/wpt",
                    "upstream_revision": "abc123",
                    "pinned_date": "2026-12-01",
                    "engines": ["blink", "gecko", "webkit"],
                    "directories": {
                        "fetch": {
                            "focus_area": "Fetch",
                            "interop_focus": True,
                            "reference_pass_rates": {"blink": 95.0, "gecko": 94.0, "webkit": 92.0},
                        }
                    },
                },
            )
            exp = _write_json(
                root / "results.json",
                {"fetch": {"files": 12, "passed": 96, "total": 100}},
            )
            report = wpt_parity.evaluate_wpt_parity(root, reference_path=ref, expectations_path=exp)
            self.assertTrue(report.ok)
            self.assertEqual(report.directories[0].rustic_pass_rate, 96.0)
            self.assertEqual(report.directories[0].delta, 1.0)


if __name__ == "__main__":
    unittest.main()
