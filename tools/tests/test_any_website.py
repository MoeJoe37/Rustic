import copy
import io
import json
import stat
import sys
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

import any_website_gate  # noqa: E402


def _make_multicolor_rgba(width: int, height: int, tweak: tuple[int, int] | None = None) -> bytes:
    """Create a deterministic multi-color RGBA image buffer."""
    buf = bytearray(width * height * 4)
    for y in range(height):
        for x in range(width):
            idx = (y * width + x) * 4
            if x < width // 2 and y < height // 2:
                rgba = (240, 244, 248, 255)
            elif x >= width // 2 and y < height // 2:
                rgba = (30, 64, 175, 255)
            elif x < width // 2 and y >= height // 2:
                rgba = (16, 185, 129, 255)
            else:
                rgba = (234, 88, 12, 255)
            buf[idx : idx + 4] = bytes(rgba)
    if tweak is not None:
        pixel_count, delta = tweak
        for pixel_idx in range(min(pixel_count, width * height)):
            base = pixel_idx * 4
            buf[base] = min(255, buf[base] + delta)
    return bytes(buf)


class AnyWebsiteGateManifestTests(unittest.TestCase):
    def _load_pinned(self) -> dict:
        return json.loads(any_website_gate.DEFAULT_MANIFEST.read_text(encoding="utf-8"))

    def test_pinned_eras_manifest_passes(self):
        errors, summary = any_website_gate.load_and_validate()
        self.assertEqual(errors, [])
        self.assertTrue(summary["valid"])
        self.assertGreaterEqual(summary["total_pages"], 10)
        for era in any_website_gate.REQUIRED_ERAS:
            self.assertGreater(summary["eras"][era], 0)
        self.assertGreaterEqual(summary["modes"]["quirks"], 2)
        self.assertGreaterEqual(summary["modes"]["frameset"], 1)
        self.assertGreaterEqual(summary["directions"]["rtl"], 1)
        self.assertIn("cjk", summary["scripts"])
        self.assertIn("arabic", summary["scripts"])
        self.assertIn("hebrew", summary["scripts"])
        self.assertLessEqual(summary["max_tolerance_channel"], 2)
        self.assertLessEqual(summary["max_tolerance_diff_ratio"], 0.01)

    def test_cli_check_summary_and_json(self):
        stdout_buf = io.StringIO()
        with redirect_stdout(stdout_buf):
            code = any_website_gate.main(["--check", "--summary"])
        self.assertEqual(code, 0)
        out = stdout_buf.getvalue()
        self.assertIn("Any-Website Era Gate (eras-v1): PASS", out)
        self.assertIn("1996-2003=", out)
        self.assertIn("2020-2026=", out)

        json_buf = io.StringIO()
        with redirect_stdout(json_buf):
            code = any_website_gate.main(["--check", "--json"])
        self.assertEqual(code, 0)
        payload = json.loads(json_buf.getvalue())
        self.assertTrue(payload["summary"]["valid"])
        self.assertEqual(payload["errors"], [])

    def test_rejects_missing_era(self):
        manifest = self._load_pinned()
        manifest["pages"] = [p for p in manifest["pages"] if p["era"] != "2004-2012"]
        errors, summary = any_website_gate.validate_manifest(manifest)
        self.assertFalse(summary["valid"])
        self.assertTrue(any("missing required web era: 2004-2012" in e for e in errors))

    def test_rejects_missing_quirks_and_rtl_and_modern_coverage(self):
        manifest = copy.deepcopy(self._load_pinned())
        for page in manifest["pages"]:
            if page["mode"] == "quirks":
                page["mode"] = "standards"
            page["dir"] = "ltr"
            page["scripts"] = ["latin"]
            page["features"] = [f for f in page["features"] if f != "css_layers"]
        errors, summary = any_website_gate.validate_manifest(manifest)
        self.assertFalse(summary["valid"])
        self.assertTrue(any("quirks-mode coverage" in e for e in errors))
        self.assertTrue(any("RTL coverage" in e for e in errors))
        self.assertTrue(any("international script coverage" in e for e in errors))
        self.assertTrue(any("compatibility feature coverage" in e for e in errors))

    def test_rejects_tolerance_out_of_bounds_and_year_mismatch(self):
        manifest = copy.deepcopy(self._load_pinned())
        manifest["pages"][0]["tolerance_channel"] = 5
        manifest["pages"][1]["tolerance_diff_ratio"] = 0.05
        manifest["pages"][0]["year"] = 2025  # outside 1996-2003
        errors, summary = any_website_gate.validate_manifest(manifest)
        self.assertFalse(summary["valid"])
        self.assertTrue(any("tolerance_channel" in e for e in errors))
        self.assertTrue(any("tolerance_diff_ratio" in e for e in errors))
        self.assertTrue(any("outside era 1996-2003" in e for e in errors))

    def test_rejects_missing_fixture_file_on_disk(self):
        manifest = copy.deepcopy(self._load_pinned())
        manifest["pages"][0]["file"] = "does_not_exist.html"
        with tempfile.TemporaryDirectory() as tmp:
            bad_manifest = Path(tmp) / "manifest.json"
            bad_manifest.write_text(json.dumps(manifest), encoding="utf-8")
            stderr_buf = io.StringIO()
            stdout_buf = io.StringIO()
            with redirect_stdout(stdout_buf), redirect_stderr(stderr_buf):
                code = any_website_gate.main(["--manifest", str(bad_manifest), "--check"])
            self.assertEqual(code, 1)
            self.assertIn("fixture file not found", stderr_buf.getvalue())


class AnyWebsitePngAndCliTests(unittest.TestCase):
    def test_compare_png_metrics_enforces_channel_ratio_and_size_bounds(self):
        with tempfile.TemporaryDirectory() as tmp:
            tmp_dir = Path(tmp)
            base_png = tmp_dir / "base.png"
            slight_png = tmp_dir / "slight.png"
            loud_png = tmp_dir / "loud.png"
            wide_png = tmp_dir / "wide.png"
            other_size_png = tmp_dir / "other_size.png"

            base_png.write_bytes(
                any_website_gate.encode_png_rgba(20, 20, _make_multicolor_rgba(20, 20))
            )
            # 2 pixels out of 400 (0.005) shifted by +2 channels -> passes (tol 2, 0.01).
            slight_png.write_bytes(
                any_website_gate.encode_png_rgba(20, 20, _make_multicolor_rgba(20, 20, (2, 2)))
            )
            # 1 pixel shifted by +10 channels -> fails channel bound.
            loud_png.write_bytes(
                any_website_gate.encode_png_rgba(20, 20, _make_multicolor_rgba(20, 20, (1, 10)))
            )
            # 20 pixels out of 400 (0.05) shifted by +1 -> fails ratio bound 0.01.
            wide_png.write_bytes(
                any_website_gate.encode_png_rgba(20, 20, _make_multicolor_rgba(20, 20, (20, 1)))
            )
            # Dimension mismatch 16x20 vs 20x20 -> fails.
            other_size_png.write_bytes(
                any_website_gate.encode_png_rgba(16, 20, _make_multicolor_rgba(16, 20))
            )

            exact = any_website_gate.compare_png_metrics(base_png, base_png)
            self.assertTrue(exact["within_tolerance"])
            self.assertEqual(exact["diff_pixels"], 0)
            self.assertEqual(exact["max_channel_diff"], 0)

            slight = any_website_gate.compare_png_metrics(
                slight_png, base_png, tolerance_channel=2, tolerance_ratio=0.01
            )
            self.assertTrue(slight["within_tolerance"])
            self.assertEqual(slight["diff_pixels"], 2)
            self.assertEqual(slight["max_channel_diff"], 2)

            loud = any_website_gate.compare_png_metrics(
                loud_png, base_png, tolerance_channel=2, tolerance_ratio=0.05
            )
            self.assertFalse(loud["within_tolerance"])
            self.assertTrue(any("max_channel_diff" in e for e in loud["errors"]))

            wide = any_website_gate.compare_png_metrics(
                wide_png, base_png, tolerance_channel=2, tolerance_ratio=0.01
            )
            self.assertFalse(wide["within_tolerance"])
            self.assertTrue(any("diff_ratio" in e for e in wide["errors"]))

            mismatch = any_website_gate.compare_png_metrics(other_size_png, base_png)
            self.assertFalse(mismatch["within_tolerance"])
            self.assertTrue(any("dimension mismatch" in e for e in mismatch["errors"]))

    def test_cli_html_and_reference_verification_with_mock_rustic_binary(self):
        with tempfile.TemporaryDirectory() as tmp:
            tmp_dir = Path(tmp)
            html_file = tmp_dir / "sample.html"
            html_file.write_text("<html><body><h1>Sample</h1></body></html>", encoding="utf-8")

            good_png_bytes = any_website_gate.encode_png_rgba(
                20, 20, _make_multicolor_rgba(20, 20)
            )
            ref_png = tmp_dir / "ref.png"
            ref_png.write_bytes(good_png_bytes)

            source_png = tmp_dir / "mock_output.png"
            source_png.write_bytes(good_png_bytes)

            # Create a tiny executable mock `rustic` script that parses `--output <path>`
            # and writes the prepared multi-color PNG.
            mock_bin = tmp_dir / "mock_rustic.py"
            mock_bin.write_text(
                "#!/usr/bin/env python3\n"
                "import pathlib, shutil, sys\n"
                "args = sys.argv[1:]\n"
                "out_idx = args.index('--output') + 1\n"
                f"shutil.copyfile({str(source_png)!r}, args[out_idx])\n"
                "sys.exit(0)\n",
                encoding="utf-8",
            )
            mock_bin.chmod(mock_bin.stat().st_mode | stat.S_IXUSR)

            json_buf = io.StringIO()
            with redirect_stdout(json_buf):
                code = any_website_gate.main(
                    [
                        "--html",
                        str(html_file),
                        "--rustic-bin",
                        str(mock_bin),
                        "--reference",
                        str(ref_png),
                        "--tolerance-channel",
                        "2",
                        "--tolerance-ratio",
                        "0.01",
                        "--json",
                    ]
                )
            self.assertEqual(code, 0)
            report = json.loads(json_buf.getvalue())
            self.assertTrue(report["ok"])
            self.assertEqual(report["exit_code"], 0)
            self.assertTrue(report["metrics"]["non_blank"])
            self.assertTrue(report["comparison"]["within_tolerance"])

            # Now verify a blank all-white PNG is rejected cleanly.
            blank_rgba = bytes([255, 255, 255, 255] * (20 * 20))
            source_png.write_bytes(any_website_gate.encode_png_rgba(20, 20, blank_rgba))
            stdout_buf = io.StringIO()
            stderr_buf = io.StringIO()
            with redirect_stdout(stdout_buf), redirect_stderr(stderr_buf):
                code = any_website_gate.main(
                    [
                        "--html",
                        str(html_file),
                        "--rustic-bin",
                        str(mock_bin),
                    ]
                )
            self.assertEqual(code, 1)
            self.assertIn("appears blank", stderr_buf.getvalue())

    def test_cli_url_validation_and_renderer_failure_handling(self):
        with tempfile.TemporaryDirectory() as tmp:
            tmp_dir = Path(tmp)
            html_file = tmp_dir / "page.html"
            html_file.write_text("<html><body>ok</body></html>", encoding="utf-8")

            # Invalid URL scheme is rejected without spawning rustic.
            stdout_buf = io.StringIO()
            stderr_buf = io.StringIO()
            with redirect_stdout(stdout_buf), redirect_stderr(stderr_buf):
                code = any_website_gate.main(["--url", "ftp://example.com"])
            self.assertEqual(code, 1)
            self.assertIn("http:// or https://", stderr_buf.getvalue())

            # Non-zero exit code from rustic binary fails the gate.
            failing_bin = tmp_dir / "fail_rustic.py"
            failing_bin.write_text(
                "#!/usr/bin/env python3\n"
                "import sys\n"
                "sys.stderr.write('ERR_UNSUPPORTED_PAINT: boom\\n')\n"
                "sys.exit(1)\n",
                encoding="utf-8",
            )
            failing_bin.chmod(failing_bin.stat().st_mode | stat.S_IXUSR)

            stdout_buf = io.StringIO()
            stderr_buf = io.StringIO()
            with redirect_stdout(stdout_buf), redirect_stderr(stderr_buf):
                code = any_website_gate.main(
                    [
                        "--html",
                        str(html_file),
                        "--rustic-bin",
                        str(failing_bin),
                    ]
                )
            self.assertEqual(code, 1)
            self.assertIn("exited with code 1", stderr_buf.getvalue())


if __name__ == "__main__":
    unittest.main()
