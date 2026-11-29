#!/usr/bin/env python3
"""Import static css-text and css-fonts reftests for Rustic's text
conformance comparison (`text.conformance`, M9).

Copies every web-platform-tests reftest under ``css/css-text`` and
``css/css-fonts`` (HTML, not XHTML) that has no script, together with its
references and every file they load (stylesheets, fonts, images), from a
pinned WPT checkout into ``crates/rustic-cli/tests/fixtures/wpt-text/files``.
The files are flattened into that one directory (``/`` becomes ``__``) and
every reference to them is rewritten, because ``rustic reftest`` loads
references and resources only from the test's directory or below it. A
test that loads anything else (a remote URL, a missing file, a script) is
left out and counted in the manifest.

The Rust test ``crates/rustic-cli/tests/wpt_text.rs`` runs each test
through ``rustic reftest`` and compares the outcome with the reviewed
expectation list ``expected_failures.txt``.

Usage:
    tools/import_wpt_text_reftests.py --vendor /path/to/wpt   # regenerate
    tools/import_wpt_text_reftests.py --check                  # verify digests
"""

from __future__ import annotations

import argparse
import hashlib
import json
import posixpath
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
DESTINATION = ROOT / "crates/rustic-cli/tests/fixtures/wpt-text"
FILES = DESTINATION / "files"
MANIFEST = DESTINATION / "manifest.json"
LIST = DESTINATION / "tests.txt"
REPOSITORY = "web-platform-tests/wpt"
# The same pinned revision as the other WPT imports.
REVISION = "cb97c571c3b1947e08b8615eeb4028a2794b23a4"
DIRECTORIES = ("css/css-text", "css/css-fonts")
# Largest file copied; a test that needs a bigger one is left out.
MAX_FILE_BYTES = 1 << 20

SCRIPT = re.compile(r"<script\b|\bon[a-z]+\s*=", re.IGNORECASE)
RELATION = re.compile(r"""<link\b[^>]*\brel\s*=\s*["']?(?:match|mismatch)\b""", re.IGNORECASE)
# Attribute references and CSS references, rewritten in place.
ATTRIBUTE = re.compile(r"""(\b(?:href|src)\s*=\s*)(["']?)([^"'\s>]+)\2""", re.IGNORECASE)
CSS_URL = re.compile(r"""(url\(\s*)(["']?)([^"')]+)\2(\s*\))""", re.IGNORECASE)
CSS_IMPORT = re.compile(r"""(@import\s+)(["'])([^"']+)\2""", re.IGNORECASE)
TEXT_TYPES = (".html", ".htm", ".css", ".svg")
IGNORED_ATTRIBUTE_TARGETS = ("mailto:", "#", "data:")


def mangle(path: str) -> str:
    return path.replace("/", "__")


def resolve(base: str, reference: str) -> str | None:
    """The WPT path `reference` names from file `base`, or None when it
    leaves the checkout (a remote or otherwise unusable URL)."""
    reference = reference.split("#", 1)[0].split("?", 1)[0]
    if not reference or re.match(r"^[a-z][a-z0-9+.-]*:", reference, re.IGNORECASE):
        return None
    if reference.startswith("//"):
        return None
    if reference.startswith("/"):
        path = posixpath.normpath(reference[1:])
    else:
        path = posixpath.normpath(posixpath.join(posixpath.dirname(base), reference))
    if path.startswith("..") or path.startswith("/"):
        return None
    return path


def references(path: str, text: str) -> list[tuple[str, str]]:
    """(kind, reference) pairs a text file loads."""
    out = []
    if path.endswith((".html", ".htm", ".svg")):
        for tag in re.finditer(r"<(link|img|object|embed|iframe|image|use|source|input)\b[^>]*>", text, re.IGNORECASE):
            element = tag.group(0)
            if tag.group(1).lower() == "link":
                rel = re.search(r"""\brel\s*=\s*["']?([^"'>]+)""", element, re.IGNORECASE)
                rel = rel.group(1).lower() if rel else ""
                if not any(r in rel.split() for r in ("stylesheet", "match", "mismatch")):
                    continue
            for match in ATTRIBUTE.finditer(element):
                value = match.group(3)
                if value.startswith(IGNORED_ATTRIBUTE_TARGETS):
                    continue
                out.append(("load", value))
    for match in CSS_URL.finditer(text):
        value = match.group(3).strip()
        if not value.startswith(("data:", "#")):
            out.append(("load", value))
    for match in CSS_IMPORT.finditer(text):
        out.append(("load", match.group(3)))
    return out


def closure(vendor: Path, test: str) -> tuple[set[str] | None, str]:
    """Every WPT file `test` needs, or None and why it is left out."""
    needed: set[str] = set()
    pending = [test]
    while pending:
        path = pending.pop()
        if path in needed:
            continue
        file = vendor / path
        if not file.is_file():
            return None, f"missing file {path}"
        if file.stat().st_size > MAX_FILE_BYTES:
            return None, f"file over {MAX_FILE_BYTES} bytes: {path}"
        needed.add(path)
        if not path.endswith(TEXT_TYPES):
            continue
        text = file.read_text(encoding="utf-8", errors="replace")
        if path.endswith((".html", ".htm", ".svg")) and SCRIPT.search(text):
            return None, f"script in {path}"
        for _, reference in references(path, text):
            target = resolve(path, reference)
            if target is None:
                return None, f"remote or unusable reference {reference!r} in {path}"
            pending.append(target)
    return needed, ""


def rewrite(path: str, text: str) -> str:
    def _quote_attr(match: re.Match[str]) -> str:
        value = match.group(3)
        if value.startswith(IGNORED_ATTRIBUTE_TARGETS):
            return match.group(0)
        target = resolve(path, value)
        if target is None:
            return match.group(0)
        fragment = "#" + value.split("#", 1)[1] if "#" in value else ""
        quote = match.group(2) or '"'
        return f"{match.group(1)}{quote}{mangle(target)}{fragment}{quote}"

    def _url(match: re.Match[str]) -> str:
        value = match.group(3).strip()
        if value.startswith(("data:", "#")):
            return match.group(0)
        target = resolve(path, value)
        if target is None:
            return match.group(0)
        fragment = "#" + value.split("#", 1)[1] if "#" in value else ""
        quote = match.group(2)
        return f"{match.group(1)}{quote}{mangle(target)}{fragment}{quote}{match.group(4)}"

    def _import(match: re.Match[str]) -> str:
        target = resolve(path, match.group(3))
        if target is None:
            return match.group(0)
        return f"{match.group(1)}{match.group(2)}{mangle(target)}{match.group(2)}"

    if path.endswith((".html", ".htm", ".svg")):
        text = re.sub(
            r"<(link|img|object|embed|iframe|image|use|source|input|a)\b[^>]*>",
            lambda tag: ATTRIBUTE.sub(_quote_attr, tag.group(0)),
            text,
            flags=re.IGNORECASE,
        )
    text = CSS_URL.sub(_url, text)
    return CSS_IMPORT.sub(_import, text)


def candidates(vendor: Path) -> list[str]:
    out = []
    for directory in DIRECTORIES:
        for file in sorted((vendor / directory).rglob("*")):
            if file.suffix not in (".html", ".htm") or not file.is_file():
                continue
            rel = file.relative_to(vendor).as_posix()
            parts = rel.split("/")
            if any(p in ("reference", "references", "support", "resources", "crashtests") for p in parts):
                continue
            name = parts[-1]
            if re.search(r"-(ref|notref|noref)\d*\.html?$", name) or "-crash" in name:
                continue
            text = file.read_text(encoding="utf-8", errors="replace")
            if RELATION.search(text):
                out.append(rel)
    return out


def digest(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def generate(vendor: Path) -> None:
    head = subprocess.run(
        ["git", "-C", str(vendor), "rev-parse", "HEAD"], capture_output=True, text=True, check=True
    ).stdout.strip()
    if head != REVISION:
        sys.exit(f"the checkout is at {head}, expected {REVISION}")
    tests = []
    skipped: dict[str, int] = {}
    files: set[str] = set()
    for test in candidates(vendor):
        needed, why = closure(vendor, test)
        if needed is None:
            kind = why.split(" ", 2)[0] + " " + why.split(" ", 2)[1]
            skipped[kind] = skipped.get(kind, 0) + 1
            continue
        tests.append(test)
        files |= needed
    if FILES.exists():
        for old in FILES.iterdir():
            old.unlink()
    FILES.mkdir(parents=True, exist_ok=True)
    for path in sorted(files):
        source = vendor / path
        target = FILES / mangle(path)
        if path.endswith(TEXT_TYPES):
            text = source.read_text(encoding="utf-8", errors="replace")
            target.write_text(rewrite(path, text), encoding="utf-8")
        else:
            target.write_bytes(source.read_bytes())
    LIST.write_text("".join(f"{mangle(t)}\n" for t in tests), encoding="utf-8")
    manifest = {
        "repository": REPOSITORY,
        "revision": REVISION,
        "directories": list(DIRECTORIES),
        "generator": "tools/import_wpt_text_reftests.py",
        "license": "BSD-3-Clause (web-platform-tests); fonts keep their own licenses as in the WPT checkout",
        "tests": len(tests),
        "skipped": dict(sorted(skipped.items())),
        "digests": {p.name: digest(p) for p in sorted(FILES.iterdir())},
        "list": digest(LIST),
    }
    MANIFEST.write_text(json.dumps(manifest, indent=1) + "\n", encoding="utf-8")
    total = sum(p.stat().st_size for p in FILES.iterdir())
    print(f"{len(tests)} tests, {len(files)} files, {total} bytes; skipped {skipped}")


def check() -> None:
    manifest = json.loads(MANIFEST.read_text(encoding="utf-8"))
    actual = {p.name: digest(p) for p in sorted(FILES.iterdir())}
    if actual != manifest["digests"] or digest(LIST) != manifest["list"]:
        raise ValueError("wpt-text fixtures differ from manifest.json; regenerate deliberately")
    if len(LIST.read_text(encoding="utf-8").split()) != manifest["tests"]:
        raise ValueError("wpt-text test count differs from manifest.json")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--vendor", type=Path, help="a WPT checkout at the pinned revision")
    parser.add_argument("--check", action="store_true", help="verify the fixture digests")
    args = parser.parse_args()
    if args.check:
        try:
            check()
        except (OSError, ValueError, KeyError) as exc:
            sys.exit(str(exc))
        print("wpt-text fixtures verified")
    elif args.vendor:
        generate(args.vendor)
    else:
        parser.error("pass --vendor or --check")


if __name__ == "__main__":
    main()
