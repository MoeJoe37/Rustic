import copy
import io
import json
import sys
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

import top_sites_gate  # noqa: E402


class TopSitesGateTests(unittest.TestCase):
    def _load_pinned(self) -> dict:
        return json.loads(top_sites_gate.DEFAULT_MANIFEST.read_text(encoding="utf-8"))

    def test_pinned_top100_manifest_passes(self):
        errors, summary = top_sites_gate.load_and_validate()
        self.assertEqual(errors, [])
        self.assertTrue(summary["valid"])
        self.assertEqual(summary["total_sites"], 100)
        self.assertEqual(summary["unique_ranks"], 100)
        self.assertEqual(summary["unique_ids"], 100)
        self.assertGreaterEqual(summary["directions"]["rtl"], 3)
        self.assertGreaterEqual(summary["cjk_sites"], 4)
        for category in top_sites_gate.REQUIRED_CATEGORIES:
            self.assertGreater(summary["categories"][category], 0)

    def test_cli_check_summary_and_json(self):
        stdout_buf = io.StringIO()
        with redirect_stdout(stdout_buf):
            code = top_sites_gate.main(["--check", "--summary"])
        self.assertEqual(code, 0)
        self.assertIn("Top-100 Corpus Gate (top100-v1): PASS", stdout_buf.getvalue())
        self.assertIn("Sites: 100", stdout_buf.getvalue())

        json_buf = io.StringIO()
        with redirect_stdout(json_buf):
            code = top_sites_gate.main(["--check", "--json"])
        self.assertEqual(code, 0)
        payload = json.loads(json_buf.getvalue())
        self.assertTrue(payload["summary"]["valid"])
        self.assertEqual(payload["errors"], [])

    def test_rejects_fewer_than_100_sites(self):
        manifest = self._load_pinned()
        manifest["sites"] = manifest["sites"][:99]
        errors, summary = top_sites_gate.validate_manifest(manifest)
        self.assertFalse(summary["valid"])
        self.assertTrue(any("expected exactly 100 sites" in e for e in errors))

    def test_rejects_duplicate_rank(self):
        manifest = self._load_pinned()
        manifest["sites"][99]["rank"] = 1
        errors, summary = top_sites_gate.validate_manifest(manifest)
        self.assertFalse(summary["valid"])
        self.assertTrue(any("duplicate ranks" in e for e in errors))
        self.assertTrue(any("missing ranks" in e for e in errors))

    def test_rejects_tolerance_out_of_bounds(self):
        manifest = self._load_pinned()
        manifest["sites"][0]["tolerance_channel"] = 5
        manifest["sites"][1]["tolerance_diff_ratio"] = 0.05
        errors, summary = top_sites_gate.validate_manifest(manifest)
        self.assertFalse(summary["valid"])
        self.assertTrue(any("tolerance_channel" in e for e in errors))
        self.assertTrue(any("tolerance_diff_ratio" in e for e in errors))

    def test_rejects_missing_rtl_coverage(self):
        manifest = self._load_pinned()
        for site in manifest["sites"]:
            site["dir"] = "ltr"
        errors, summary = top_sites_gate.validate_manifest(manifest)
        self.assertFalse(summary["valid"])
        self.assertTrue(any("RTL coverage" in e for e in errors))

    def test_rejects_missing_cjk_coverage(self):
        manifest = self._load_pinned()
        for site in manifest["sites"]:
            if site.get("script") == "cjk":
                site["script"] = "latin"
                site["lang"] = "en"
                site["sample_heading"] = "ASCII heading"
        errors, summary = top_sites_gate.validate_manifest(manifest)
        self.assertFalse(summary["valid"])
        self.assertTrue(any("CJK coverage" in e for e in errors))

    def test_rejects_missing_category_and_empty_domain(self):
        manifest = copy.deepcopy(self._load_pinned())
        for site in manifest["sites"]:
            if site["category"] == "ecommerce":
                site["category"] = "search"
        manifest["sites"][0]["domain"] = "   "
        errors, summary = top_sites_gate.validate_manifest(manifest)
        self.assertFalse(summary["valid"])
        self.assertTrue(any("missing required category: ecommerce" in e for e in errors))
        self.assertTrue(any("'domain' must be a non-empty string" in e for e in errors))

    def test_cli_returns_nonzero_on_invalid_manifest_file(self):
        manifest = self._load_pinned()
        manifest["sites"] = manifest["sites"][:10]
        with tempfile.TemporaryDirectory() as directory:
            bad_path = Path(directory) / "bad_manifest.json"
            bad_path.write_text(json.dumps(manifest), encoding="utf-8")
            stderr_buf = io.StringIO()
            stdout_buf = io.StringIO()
            with redirect_stdout(stdout_buf), redirect_stderr(stderr_buf):
                code = top_sites_gate.main(["--manifest", str(bad_path), "--check"])
            self.assertEqual(code, 1)
            self.assertIn("ERROR:", stderr_buf.getvalue())


if __name__ == "__main__":
    unittest.main()
