import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

import site_corpus  # noqa: E402


class SiteCorpusTests(unittest.TestCase):
    def test_the_pinned_manifest_is_valid(self):
        manifest = site_corpus.load_manifest()
        self.assertRegex(manifest["version"], r"^sites-v[0-9]+$")
        self.assertTrue(any(s["scope"] == "headless" for s in manifest["sites"]))

    def test_manifest_validation_rejects_unsorted_and_unknown_entries(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "a.html").write_text("x")
            (root / "b.html").write_text("x")
            site = {"kind": "static", "scope": "headless", "pattern": "p", "args": []}
            path = root / "manifest.json"
            for sites in ([dict(site, id="b"), dict(site, id="a")],
                          [dict(site, id="a", scope="phone")],
                          [dict(site, id="c")]):
                path.write_text(json.dumps({"version": "sites-v1", "sites": sites}))
                with self.assertRaises(ValueError):
                    site_corpus.load_manifest(path)
            path.write_text(json.dumps({"version": "v1", "sites": [dict(site, id="a")]}))
            with self.assertRaises(ValueError):
                site_corpus.load_manifest(path)

    def test_status_outcome_reads_the_status_class(self):
        line = '        attribute namespace=null prefix=null local="id" value="status"\n'
        passed = line + '        attribute namespace=null prefix=null local="class" value="x pass"\n'
        self.assertEqual(site_corpus.status_outcome(passed), "pass")
        self.assertEqual(site_corpus.status_outcome(line + "      text \"\\n\"\n"), "fail")
        self.assertEqual(site_corpus.status_outcome(""), "fail")

    def test_triage_orders_regressions_changes_and_improvements(self):
        ok = {"outcome": "pass", "layout": "a"}
        self.assertEqual(site_corpus.triage(ok, {"outcome": "fail", "layout": "a"}), "regression")
        self.assertEqual(site_corpus.triage(ok, {"outcome": "error", "layout": None}), "regression")
        self.assertEqual(site_corpus.triage(ok, {"outcome": "pass", "layout": "b"}), "changed")
        self.assertEqual(site_corpus.triage(ok, dict(ok)), "unchanged")
        failing = {"outcome": "fail", "layout": "a"}
        self.assertEqual(site_corpus.triage(failing, ok), "improvement")
        self.assertEqual(site_corpus.triage(failing, {"outcome": "timeout", "layout": None}), "changed")
        self.assertEqual(site_corpus.triage(None, ok), "new")

    def test_report_states_denominators(self):
        manifest = {"version": "sites-v1", "sites": [
            {"id": "a", "kind": "static", "pattern": "p", "scope": "headless", "args": []},
            {"id": "w", "kind": "dynamic", "pattern": "q", "scope": "window", "args": []},
        ]}
        text = site_corpus.report(manifest, {"a": {"outcome": "pass", "layout": "x"}},
                                  {"a": "unchanged"})
        self.assertIn("2 pages: 1 headless, 1 in the desktop window test.", text)
        self.assertIn("1 pass, 0 fail, 0 error, 0 timeout", text)
        self.assertIn("| w | dynamic | q | window test | - |", text)


if __name__ == "__main__":
    unittest.main()
