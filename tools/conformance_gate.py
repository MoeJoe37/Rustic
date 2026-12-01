#!/usr/bin/env python3
"""Unified conformance gate and report aggregator for Rustic (`release.compatibility`).

Inspects every pinned conformance suite manifest across the repository,
validates structural integrity and declared pass floors, and emits a
deterministic JSON or Markdown report.

Pure Python 3.11+ standard library; no third-party packages required.
"""

from __future__ import annotations

import argparse
from dataclasses import asdict, dataclass
import json
from pathlib import Path
import re
import sys


ROOT = Path(__file__).resolve().parents[1]
SHA256_RE = re.compile(r"^[0-9a-f]{64}$")

DEFAULT_FLOORS: dict[str, int] = {
    "wpt-web": 8000,
    "wpt-text": 1000,
    "wpt-url": 7500,
    "wpt-net": 30,
    "wasm-core": 60000,
    "test262": 42000,
    "site-corpus": 9,
}


@dataclass(frozen=True)
class SuiteResult:
    """Deterministic summary for one pinned conformance suite."""

    suite_id: str
    label: str
    manifest_paths: list[str]
    total: int
    passing: int
    expected_failures: int
    floor: int
    unit: str
    ok: bool
    errors: list[str]

    @property
    def pass_rate(self) -> float:
        if self.total <= 0:
            return 0.0
        return round((self.passing / self.total) * 100.0, 2)


def _non_comment_lines(path: Path) -> list[str]:
    lines: list[str] = []
    for raw in path.read_text(encoding="utf-8").splitlines():
        stripped = raw.strip()
        if stripped and not stripped.startswith("#"):
            lines.append(stripped)
    return lines


def check_wpt_web(repo_root: Path, floor: int) -> SuiteResult:
    rel = "crates/rustic-cli/tests/fixtures/wpt-web/expectations.json"
    path = repo_root / rel
    errors: list[str] = []
    total = 0
    passing = 0
    expected_failures = 0

    if not path.is_file():
        errors.append(f"missing manifest: {rel}")
    else:
        try:
            data = json.loads(path.read_text(encoding="utf-8"))
            if not isinstance(data, dict) or not data:
                errors.append(f"malformed expectations object in {rel}")
            else:
                for test_file, entries in data.items():
                    if not isinstance(entries, list):
                        errors.append(f"expected list for {test_file} in {rel}")
                        continue
                    for entry in entries:
                        if not isinstance(entry, dict) or "status" not in entry:
                            errors.append(f"malformed subtest entry in {test_file}")
                            continue
                        total += 1
                        if entry["status"] == "PASS":
                            passing += 1
                        else:
                            expected_failures += 1
        except (OSError, json.JSONDecodeError) as exc:
            errors.append(f"failed to parse {rel}: {exc}")

    if not errors and passing < floor:
        errors.append(f"passing subtests {passing} below floor {floor}")

    return SuiteResult(
        suite_id="wpt-web",
        label="WPT Window",
        manifest_paths=[rel],
        total=total,
        passing=passing,
        expected_failures=expected_failures,
        floor=floor,
        unit="subtests",
        ok=not errors,
        errors=errors,
    )


def check_wpt_text(repo_root: Path, floor: int) -> SuiteResult:
    tests_rel = "crates/rustic-cli/tests/fixtures/wpt-text/tests.txt"
    xfail_rel = "crates/rustic-cli/tests/fixtures/wpt-text/expected_failures.txt"
    tests_path = repo_root / tests_rel
    xfail_path = repo_root / xfail_rel
    errors: list[str] = []
    total = 0
    expected_failures = 0
    passing = 0

    for rel, path in ((tests_rel, tests_path), (xfail_rel, xfail_path)):
        if not path.is_file():
            errors.append(f"missing manifest: {rel}")

    if not errors:
        try:
            test_lines = _non_comment_lines(tests_path)
            xfail_lines = _non_comment_lines(xfail_path)
            test_set = set(test_lines)
            if len(test_set) != len(test_lines):
                errors.append(f"duplicate test entries in {tests_rel}")
            xfail_names: set[str] = set()
            for line in xfail_lines:
                name = line.split("\t", 1)[0].strip()
                if not name:
                    errors.append(f"malformed expected failure line in {xfail_rel}")
                    continue
                if name in xfail_names:
                    errors.append(f"duplicate expected failure {name} in {xfail_rel}")
                xfail_names.add(name)
            total = len(test_set)
            expected_failures = len(xfail_names)
            passing = max(0, total - expected_failures)
        except OSError as exc:
            errors.append(f"failed to read wpt-text manifests: {exc}")

    if not errors and passing < floor:
        errors.append(f"passing reftests {passing} below floor {floor}")

    return SuiteResult(
        suite_id="wpt-text",
        label="WPT CSS Text & Fonts",
        manifest_paths=[tests_rel, xfail_rel],
        total=total,
        passing=passing,
        expected_failures=expected_failures,
        floor=floor,
        unit="reftests",
        ok=not errors,
        errors=errors,
    )


def check_wpt_url(repo_root: Path, floor: int) -> SuiteResult:
    fixtures_dir = repo_root / "crates/rustic-url/tests/fixtures"
    required = [
        "wpt_manifest.json",
        "setters_manifest.json",
        "percent_encoding_manifest.json",
        "idna_manifest.json",
    ]
    rels = [f"crates/rustic-url/tests/fixtures/{name}" for name in required]
    errors: list[str] = []
    total = 0
    passing = 0
    expected_failures = 0

    for name, rel in zip(required, rels):
        path = fixtures_dir / name
        if not path.is_file():
            errors.append(f"missing manifest: {rel}")
            continue
        try:
            data = json.loads(path.read_text(encoding="utf-8"))
            if not isinstance(data, dict):
                errors.append(f"malformed JSON object in {rel}")
                continue
            if name == "idna_manifest.json":
                idna = data.get("idna_test_v2", {})
                toascii = data.get("wpt_toascii", {})
                sel = int(idna["selected_cases"])
                up = int(idna["upstream_cases"])
                ta = int(toascii["toascii_cases"])
                total += up + ta
                passing += sel + ta
                expected_failures += max(0, up - sel)
            else:
                sel = int(data["selected_cases"])
                up = int(data["upstream_cases"])
                exc_count = int(data.get("excluded_cases", max(0, up - sel)))
                total += up
                passing += sel
                expected_failures += exc_count
        except (OSError, KeyError, TypeError, ValueError, json.JSONDecodeError) as exc:
            errors.append(f"invalid URL manifest {rel}: {exc}")

    if not errors and passing < floor:
        errors.append(f"selected URL/IDNA cases {passing} below floor {floor}")

    return SuiteResult(
        suite_id="wpt-url",
        label="WPT URL, Encoding & IDNA",
        manifest_paths=rels,
        total=total,
        passing=passing,
        expected_failures=expected_failures,
        floor=floor,
        unit="cases",
        ok=not errors,
        errors=errors,
    )


def check_wpt_net(repo_root: Path, floor: int) -> SuiteResult:
    cookies_rel = "crates/rustic-net/tests/fixtures/wpt/cookies"
    cache_rel = "crates/rustic-net/tests/fixtures/wpt/http-cache"
    cookies_dir = repo_root / cookies_rel
    cache_dir = repo_root / cache_rel
    errors: list[str] = []
    total = 0
    passing = 0

    for rel, directory in ((cookies_rel, cookies_dir), (cache_rel, cache_dir)):
        if not directory.is_dir():
            errors.append(f"missing fixture directory: {rel}")
        else:
            files = [p for p in directory.rglob("*") if p.is_file()]
            if not files:
                errors.append(f"empty fixture directory: {rel}")
            total += len(files)
            passing += len(files)

    if not errors and passing < floor:
        errors.append(f"pinned cookies/http-cache fixtures {passing} below floor {floor}")

    return SuiteResult(
        suite_id="wpt-net",
        label="WPT Cookies & HTTP Cache",
        manifest_paths=[cookies_rel, cache_rel],
        total=total,
        passing=passing,
        expected_failures=0,
        floor=floor,
        unit="fixtures",
        ok=not errors,
        errors=errors,
    )


def check_wasm_core(repo_root: Path, floor: int) -> SuiteResult:
    rel = "crates/rustic-wasm/tests/fixtures/spec_manifest.json"
    path = repo_root / rel
    errors: list[str] = []
    total = 0
    passing = 0
    expected_failures = 0

    if not path.is_file():
        errors.append(f"missing manifest: {rel}")
    else:
        try:
            data = json.loads(path.read_text(encoding="utf-8"))
            assertions = int(data["assertion_count"])
            skipped = data.get("skipped_files", [])
            fixture_file = data["fixture_file"]
            if not isinstance(skipped, list):
                errors.append(f"skipped_files must be a list in {rel}")
            if not (path.parent / fixture_file).is_file():
                errors.append(f"missing wasm fixture binary: {fixture_file}")
            total = assertions
            passing = assertions
            expected_failures = len(skipped) if isinstance(skipped, list) else 0
        except (OSError, KeyError, TypeError, ValueError, json.JSONDecodeError) as exc:
            errors.append(f"invalid wasm manifest {rel}: {exc}")

    if not errors and passing < floor:
        errors.append(f"wasm core assertions {passing} below floor {floor}")

    return SuiteResult(
        suite_id="wasm-core",
        label="WebAssembly 3.0 Core",
        manifest_paths=[rel],
        total=total,
        passing=passing,
        expected_failures=expected_failures,
        floor=floor,
        unit="assertions",
        ok=not errors,
        errors=errors,
    )


def check_test262(repo_root: Path, floor: int) -> SuiteResult:
    base = "crates/rustic-js/tests/fixtures"
    files = [
        f"{base}/test262_language_passing.txt",
        f"{base}/test262_built_ins_passing.txt",
        f"{base}/test262_intl_passing.txt",
        f"{base}/test262_modules.txt",
        f"{base}/test262_exceptions.txt",
        f"{base}/test262_expected_failures.txt",
    ]
    errors: list[str] = []
    passing = 0
    expected_failures = 0

    for rel in files:
        if not (repo_root / rel).is_file():
            errors.append(f"missing manifest: {rel}")

    if not errors:
        try:
            passing += len(_non_comment_lines(repo_root / files[0]))
            passing += len(_non_comment_lines(repo_root / files[1]))
            passing += len(_non_comment_lines(repo_root / files[2]))
            for line in _non_comment_lines(repo_root / files[3]):
                parts = line.split("\t")
                if len(parts) >= 2 and parts[1].strip() == "pass":
                    passing += 1
                else:
                    expected_failures += 1
            expected_failures += len(_non_comment_lines(repo_root / files[4]))
            expected_failures += len(_non_comment_lines(repo_root / files[5]))
        except OSError as exc:
            errors.append(f"failed to read test262 manifests: {exc}")

    total = passing + expected_failures
    if not errors and passing < floor:
        errors.append(f"passing test262 cases {passing} below floor {floor}")

    return SuiteResult(
        suite_id="test262",
        label="ECMA-262 Test262",
        manifest_paths=files,
        total=total,
        passing=passing,
        expected_failures=expected_failures,
        floor=floor,
        unit="tests",
        ok=not errors,
        errors=errors,
    )


def check_site_corpus(repo_root: Path, floor: int) -> SuiteResult:
    manifest_rel = "tests/corpus/manifest.json"
    exp_rel = "tests/corpus/expectations.json"
    manifest_path = repo_root / manifest_rel
    exp_path = repo_root / exp_rel
    errors: list[str] = []
    total = 0
    passing = 0
    expected_failures = 0

    for rel, path in ((manifest_rel, manifest_path), (exp_rel, exp_path)):
        if not path.is_file():
            errors.append(f"missing manifest: {rel}")

    if not errors:
        try:
            manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
            expectations = json.loads(exp_path.read_text(encoding="utf-8"))
            if manifest.get("version") != expectations.get("version"):
                errors.append("corpus manifest and expectations versions differ")
            sites = manifest.get("sites", [])
            exp_sites = expectations.get("sites", {})
            if not isinstance(sites, list) or not isinstance(exp_sites, dict):
                errors.append("malformed corpus sites structure")
            else:
                total = len(sites)
                for site in sites:
                    site_id = site.get("id")
                    scope = site.get("scope")
                    if not isinstance(site_id, str) or not site_id:
                        errors.append("corpus site missing id")
                        continue
                    if not (repo_root / "tests/corpus" / f"{site_id}.html").is_file():
                        errors.append(f"missing corpus HTML fixture: {site_id}.html")
                    if scope == "headless":
                        entry = exp_sites.get(site_id)
                        if not isinstance(entry, dict):
                            errors.append(f"missing expectation for headless site {site_id}")
                            expected_failures += 1
                            continue
                        layout = entry.get("layout", "")
                        if not isinstance(layout, str) or not SHA256_RE.match(layout):
                            errors.append(f"invalid layout digest for site {site_id}")
                        if entry.get("outcome") == "pass":
                            passing += 1
                        else:
                            expected_failures += 1
        except (OSError, KeyError, TypeError, ValueError, json.JSONDecodeError) as exc:
            errors.append(f"invalid site corpus manifests: {exc}")

    if not errors and passing < floor:
        errors.append(f"passing headless corpus sites {passing} below floor {floor}")

    return SuiteResult(
        suite_id="site-corpus",
        label="Versioned Site Corpus",
        manifest_paths=[manifest_rel, exp_rel],
        total=total,
        passing=passing,
        expected_failures=expected_failures,
        floor=floor,
        unit="sites",
        ok=not errors,
        errors=errors,
    )


def evaluate_all(
    repo_root: Path = ROOT,
    floors: dict[str, int] | None = None,
) -> list[SuiteResult]:
    """Run every conformance suite check deterministically."""
    active_floors = dict(DEFAULT_FLOORS)
    if floors:
        active_floors.update(floors)
    return [
        check_wpt_web(repo_root, active_floors["wpt-web"]),
        check_wpt_text(repo_root, active_floors["wpt-text"]),
        check_wpt_url(repo_root, active_floors["wpt-url"]),
        check_wpt_net(repo_root, active_floors["wpt-net"]),
        check_wasm_core(repo_root, active_floors["wasm-core"]),
        check_test262(repo_root, active_floors["test262"]),
        check_site_corpus(repo_root, active_floors["site-corpus"]),
    ]


def render_json(results: list[SuiteResult]) -> str:
    payload = {
        "ok": all(r.ok for r in results),
        "suites": [
            {**asdict(r), "pass_rate": r.pass_rate}
            for r in results
        ],
    }
    return json.dumps(payload, indent=2, sort_keys=True) + "\n"


def render_markdown(results: list[SuiteResult]) -> str:
    lines = [
        "# Rustic Conformance Gate Report",
        "",
        "| Suite | Passing | Total | Expected Failures | Floor | Status |",
        "| --- | ---: | ---: | ---: | ---: | --- |",
    ]
    for r in results:
        status = "PASS" if r.ok else "FAIL"
        lines.append(
            f"| {r.label} (`{r.suite_id}`) | {r.passing:,} {r.unit} | {r.total:,} | "
            f"{r.expected_failures:,} | >= {r.floor:,} | {status} |"
        )
    failing = [r for r in results if not r.ok]
    if failing:
        lines.append("")
        lines.append("## Failures")
        for r in failing:
            for err in r.errors:
                lines.append(f"- `{r.suite_id}`: {err}")
    return "\n".join(lines) + "\n"


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Verify and summarize all pinned Rustic conformance suites."
    )
    parser.add_argument("--repo-root", type=Path, default=ROOT)
    parser.add_argument("--json", dest="as_json", action="store_true", help="Emit JSON report.")
    parser.add_argument("--markdown", action="store_true", help="Emit Markdown report.")
    parser.add_argument(
        "--check",
        action="store_true",
        help="Exit non-zero if any conformance suite fails its integrity check or floor.",
    )
    args = parser.parse_args(argv)

    results = evaluate_all(args.repo_root.resolve())
    if args.as_json:
        sys.stdout.write(render_json(results))
    else:
        sys.stdout.write(render_markdown(results))

    if args.check and not all(r.ok for r in results):
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
