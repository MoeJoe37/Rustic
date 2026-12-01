"""Tests for tools/import_wasm_core_tests.py."""

from __future__ import annotations

import hashlib
import json
import struct
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import import_wasm_core_tests as wasm_imp  # noqa: E402


class SExprAndLiteralTests(unittest.TestCase):
    def test_parses_comments_annotations_and_string_escapes(self) -> None:
        src = r'''
        ;; line comment
        (; nested (; block ;) comment ;)
        (@custom "ignored" (nested))
        (module
          (data "a\tb\nc\r\"'\\\u{0398}\ab"))
        '''
        exprs = wasm_imp.parse_sexprs(src)
        self.assertEqual(len(exprs), 1)
        data = exprs[0][1]
        self.assertEqual(data[0].text, "data")
        self.assertEqual(data[1].raw, b"a\tb\nc\r\"'\\\xce\x98\xab")

    def test_unterminated_sexpr_raises(self) -> None:
        with self.assertRaises(wasm_imp.ParseError):
            wasm_imp.parse_sexprs("(module (func")

    def test_exact_ieee_float_bits(self) -> None:
        self.assertEqual(wasm_imp.parse_float_bits("0x1.5p+1", 32), 0x4028_0000)
        self.assertEqual(wasm_imp.parse_float_bits("-0.0", 32), 0x8000_0000)
        self.assertEqual(wasm_imp.parse_float_bits("inf", 64), 0x7FF0_0000_0000_0000)
        self.assertEqual(wasm_imp.parse_float_bits("-inf", 64), 0xFFF0_0000_0000_0000)
        self.assertEqual(wasm_imp.parse_float_bits("nan", 32), 0x7FC0_0000)
        self.assertEqual(wasm_imp.parse_float_bits("nan:0x200001", 32), 0x7FA0_0001)
        # Subnormal f32: 2^-149
        self.assertEqual(wasm_imp.parse_float_bits("0x1p-149", 32), 0x0000_0001)

    def test_inline_data_ordering_and_empty_active_elem(self) -> None:
        src = """
        (module
          (memory (data "\\AB"))
          (data $d "\\CD")
          (table 1 funcref)
          (elem (i32.const 0))
          (func (export "init")
            (memory.init $d (i32.const 0) (i32.const 0) (i32.const 1))
          )
        )
        (assert_return (invoke "init"))
        """
        cmds, assertions = wasm_imp.compile_wast_file(src)
        self.assertEqual(len(cmds), 2)
        self.assertEqual(assertions, 1)
        # First command is CMD_MODULE (1), opt_str=None (0), wasm length + wasm bytes
        self.assertEqual(cmds[0][0], 1)
        self.assertEqual(cmds[0][1], 0)
        wasm_len = struct.unpack_from("<I", cmds[0], 2)[0]
        wasm = cmds[0][6 : 6 + wasm_len]
        self.assertTrue(wasm.startswith(b"\x00asm\x01\x00\x00\x00"))
        # memory.init $d must target segment index 1 (0xfc 0x08 0x01 0x00), not 0.
        self.assertIn(b"\xfc\x08\x01\x00", wasm)


class ManifestAndVendoredFixtureTests(unittest.TestCase):
    def test_vendored_fixtures_match_manifest_and_check_cli(self) -> None:
        wasm_imp.check()
        self.assertEqual(wasm_imp.main(["--check"]), 0)

    def test_manifest_metadata_and_counts(self) -> None:
        manifest = json.loads(wasm_imp.MANIFEST.read_text(encoding="utf-8"))
        self.assertEqual(manifest["upstream_repository"], wasm_imp.REPOSITORY)
        self.assertRegex(manifest["upstream_revision"], r"^[0-9a-f]{40}$")
        self.assertEqual(manifest["upstream_revision"], wasm_imp.REVISION)
        self.assertTrue(wasm_imp.LICENSE_OUT.is_file())
        self.assertTrue(wasm_imp.FIXTURE.is_file())
        self.assertEqual(manifest["file_count"], len(manifest["sources"]))
        self.assertGreaterEqual(manifest["file_count"], 250)
        self.assertGreaterEqual(manifest["assertion_count"], 60_000)
        self.assertEqual(
            sum(s["commands"] for s in manifest["sources"]),
            manifest["command_count"],
        )
        self.assertEqual(
            sum(s["assertions"] for s in manifest["sources"]),
            manifest["assertion_count"],
        )
        # Only text-format-only lexer files are skipped.
        self.assertEqual(
            {entry["path"] for entry in manifest["skipped_files"]},
            set(wasm_imp.TEXT_ONLY_FILES),
        )
        raw = wasm_imp.FIXTURE.read_bytes()
        self.assertTrue(raw.startswith(wasm_imp.MAGIC))
        self.assertEqual(
            struct.unpack_from("<I", raw, len(wasm_imp.MAGIC))[0],
            manifest["file_count"],
        )

    def test_check_rejects_corrupted_bundle_or_manifest(self) -> None:
        manifest_text = wasm_imp.MANIFEST.read_text(encoding="utf-8")
        license_bytes = wasm_imp.LICENSE_OUT.read_bytes()
        fixture_bytes = wasm_imp.FIXTURE.read_bytes()

        with tempfile.TemporaryDirectory() as tmp:
            tmp_dir = Path(tmp)
            fix = tmp_dir / "spec_core_cases.bin"
            man = tmp_dir / "spec_manifest.json"
            lic = tmp_dir / "WASM-SPEC-LICENSE.md"
            fix.write_bytes(fixture_bytes)
            man.write_text(manifest_text, encoding="utf-8")
            lic.write_bytes(license_bytes)
            wasm_imp.check(fix, man, lic)

            # Corrupt fixture byte
            bad_fix = bytearray(fixture_bytes)
            bad_fix[-1] ^= 0xFF
            fix.write_bytes(bytes(bad_fix))
            with self.assertRaises(ValueError):
                wasm_imp.check(fix, man, lic)
            fix.write_bytes(fixture_bytes)

            # Corrupt revision in manifest
            bad_man = json.loads(manifest_text)
            bad_man["upstream_revision"] = "0" * 40
            man.write_text(json.dumps(bad_man), encoding="utf-8")
            with self.assertRaises(ValueError):
                wasm_imp.check(fix, man, lic)

            # Bad magic even if digest matches
            bad_magic = b"NOPE\x00\x00\x00\x00" + struct.pack("<I", 0)
            fix.write_bytes(bad_magic)
            bad_man = json.loads(manifest_text)
            bad_man["fixture_sha256"] = hashlib.sha256(bad_magic).hexdigest()
            man.write_text(json.dumps(bad_man), encoding="utf-8")
            with self.assertRaises(ValueError):
                wasm_imp.check(fix, man, lic)


if __name__ == "__main__":
    unittest.main()
