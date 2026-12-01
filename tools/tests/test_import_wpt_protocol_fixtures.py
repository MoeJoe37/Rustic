"""Tests for tools/import_wpt_protocol_fixtures.py."""

from __future__ import annotations

import json
import re
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import import_wpt_protocol_fixtures as proto  # noqa: E402


class JsParserTests(unittest.TestCase):
    def test_parses_literals_templates_methods_and_arithmetic(self) -> None:
        parser = proto.JsParser(
            """
            // leading comment
            {
              a: "x".repeat(3) + `-${val}`,
              /* block comment */
              b: [-3 * 100, true, false, null, undefined],
              c: "hello\\x20\\u0398\\t".slice(0, 7),
            }
            """,
            {"val": 42},
        )
        self.assertEqual(
            parser.parse_expr(),
            {
                "a": "xxx-42",
                "b": [-300, True, False, None, None],
                "c": "hello \u0398",
            },
        )

    def test_unknown_identifier_raises(self) -> None:
        with self.assertRaises(ValueError):
            proto.JsParser("unknownVar").parse_expr()

    def test_extract_js_var(self) -> None:
        src = 'const items = [{ name: "n", value: 1 + 2 }];'
        self.assertEqual(
            proto.extract_js_var(src, "items"),
            [{"name": "n", "value": 3}],
        )


class HelperAndTemplateTests(unittest.TestCase):
    def test_domain_helpers(self) -> None:
        self.assertEqual(proto.get_tld("www.example.org"), ".org")
        self.assertEqual(proto.make_bizarre("www.example.org"), "www.eXaMpLe.org")
        self.assertEqual(proto.change_tld("www.example.org"), "www.example.orgzzz")
        self.assertEqual(proto.cookie_string_with_lengths(3, 2), "ttt=11")

    def test_expand_http_cache_test_preserves_overrides(self) -> None:
        expanded = proto.expand_http_cache_test(
            {
                "name": "sample",
                "requests": [
                    {"template": "fresh"},
                    {
                        "template": "location",
                        "response_headers": [["Cache-Control", "no-store"]],
                    },
                ],
            }
        )
        self.assertEqual(
            expanded["requests"][0]["response_headers"],
            [["Expires", 100000], ["Last-Modified", 0]],
        )
        self.assertEqual(expanded["requests"][1]["query_arg"], "location_target")
        self.assertEqual(
            expanded["requests"][1]["response_headers"],
            [["Cache-Control", "no-store"]],
        )

    def test_rust_str_escapes_controls_and_unicode(self) -> None:
        self.assertEqual(
            proto.rust_str('a"b\\c\x00\t\u0398'),
            '"a\\"b\\\\c\\u{0}\\u{9}\\u{398}"',
        )


class ManifestAndVendoredFixtureTests(unittest.TestCase):
    def test_vendored_fixtures_match_manifest_and_check_cli(self) -> None:
        proto.check()
        self.assertEqual(proto.main(["--check"]), 0)

    def test_manifest_metadata_and_counts(self) -> None:
        manifest = json.loads(proto.MANIFEST.read_text(encoding="utf-8"))
        self.assertEqual(manifest["upstream_repository"], "web-platform-tests/wpt")
        self.assertRegex(manifest["upstream_revision"], r"^[0-9a-f]{40}$")
        self.assertEqual(manifest["upstream_revision"], proto.WPT_REVISION)
        self.assertTrue((proto.FIXTURES / "WPT-LICENSE.md").is_file())
        self.assertEqual(manifest["cases"]["COOKIE_CASES"], 930)
        self.assertEqual(manifest["cases"]["HTTP_CACHE_CASES"], 106)
        self.assertEqual(
            sum(
                s["selected_cases"]
                for s in manifest["sources"]
                if s["group"] == "cookies"
            ),
            manifest["cases"]["COOKIE_CASES"],
        )
        self.assertEqual(
            sum(
                s["selected_cases"]
                for s in manifest["sources"]
                if s["group"] == "http-cache"
            ),
            manifest["cases"]["HTTP_CACHE_CASES"],
        )
        for out_rel, digest in manifest["outputs"].items():
            self.assertRegex(digest, r"^[0-9a-f]{64}$")
            self.assertTrue((proto.ROOT / out_rel).is_file())
        # Verify the prefix files extracted full .forEach loops (not truncated at first call).
        by_path = {s["upstream_path"]: s["selected_cases"] for s in manifest["sources"]}
        self.assertEqual(by_path["cookies/prefix/__secure.header.https.html"], 16)
        self.assertEqual(by_path["cookies/prefix/__secure.header.html"], 16)
        self.assertEqual(by_path["cookies/prefix/__host.header.https.html"], 20)
        self.assertEqual(by_path["cookies/prefix/__host.header.html"], 26)
        # Ensure WPT revision matches the header comment in generated Rust files.
        for out_rel in manifest["outputs"]:
            first_line = (proto.ROOT / out_rel).read_text(encoding="utf-8").splitlines()[0]
            self.assertIn(manifest["upstream_revision"], first_line)
            self.assertTrue(re.search(r"[0-9a-f]{40}", first_line))


if __name__ == "__main__":
    unittest.main()
