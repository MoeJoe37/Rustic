from pathlib import Path
import sys
import unittest


sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import import_wpt_web_tests as importer  # noqa: E402


class HelperScriptTests(unittest.TestCase):
    def test_meta_scripts_resolve_against_the_root_and_the_case_directory(self):
        source = (
            b"// META: global=window,worker\n"
            b"// META: script=../resources/test-utils.js\n"
            b"// META: script=/common/gc.js\n"
            b"// META: script=helpers.js \n"
            b"'use strict';\n"
        )
        self.assertEqual(
            importer.helper_scripts("streams/piping/abort.any.js", source),
            ["streams/resources/test-utils.js", "common/gc.js", "streams/piping/helpers.js"],
        )

    def test_files_without_meta_scripts_need_no_helpers(self):
        self.assertEqual(importer.helper_scripts("url/a.any.js", b"test(() => {});\n"), [])


if __name__ == "__main__":
    unittest.main()
