#!/usr/bin/env python3
"""Add upstream web-platform-tests files to the pinned Window selection.

Copies each named test file and the helper scripts its `// META: script=`
lines load from a local WPT checkout at the pinned revision, then
rewrites the manifest's case list, support list and digests. Expectations
for new cases come from a later `run_wpt_web_tests.py --record` run, which
must be reviewed like any other baseline change.

    python3 tools/import_wpt_web_tests.py --wpt ../wpt streams/readable-streams/general.any.js
"""

import argparse
import hashlib
import json
from pathlib import Path
import posixpath
import shutil
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
FIXTURES = ROOT / "crates/rustic-cli/tests/fixtures/wpt-web"
UPSTREAM = FIXTURES / "upstream"
MANIFEST = FIXTURES / "manifest.json"
SCRIPT_PREFIX = b"// META: script="


def helper_scripts(name: str, source: bytes) -> list[str]:
    directory = posixpath.dirname(name)
    helpers = []
    for line in source.splitlines():
        if line.startswith(SCRIPT_PREFIX):
            reference = line[len(SCRIPT_PREFIX):].decode("utf-8").strip()
            if reference.startswith("/"):
                helpers.append(posixpath.normpath(reference[1:]))
            else:
                helpers.append(posixpath.normpath(posixpath.join(directory, reference)))
    return helpers


def checkout_revision(wpt: Path) -> str:
    result = subprocess.run(["git", "-C", str(wpt), "rev-parse", "HEAD"], check=True,
                            capture_output=True, encoding="utf-8")
    return result.stdout.strip()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--wpt", type=Path, required=True, help="WPT checkout at the pinned revision")
    parser.add_argument("cases", nargs="+", help="test paths relative to the WPT root")
    args = parser.parse_args()
    manifest = json.loads(MANIFEST.read_text(encoding="utf-8"))
    if checkout_revision(args.wpt) != manifest["upstream_revision"]:
        print("the WPT checkout is not at the pinned revision", file=sys.stderr)
        return 1
    cases = set(manifest["cases"])
    support = set(manifest.get("support", []))
    for name in args.cases:
        source_path = args.wpt / name
        source = source_path.read_bytes()
        cases.add(name)
        for helper in helper_scripts(name, source):
            if helper.startswith("resources/testharness"):
                continue
            support.add(helper)
    support -= cases
    for name in sorted(cases | support):
        target = UPSTREAM / name
        if not target.exists():
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(args.wpt / name, target)
    digests = {
        path.relative_to(UPSTREAM).as_posix(): hashlib.sha256(path.read_bytes()).hexdigest()
        for path in sorted(UPSTREAM.rglob("*"))
        if path.is_file()
    }
    manifest["cases"] = sorted(cases)
    manifest["support"] = sorted(support)
    manifest["sha256"] = digests
    MANIFEST.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    print(f"{len(cases)} cases, {len(support)} support scripts")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
