#!/usr/bin/env python3
"""WPT cross-engine parity gate and reporter for Rustic (`release.interop`, PAR-02).

Computes Rustic's exact per-directory pass rates from the pinned WPT expectations
(`crates/rustic-cli/tests/fixtures/wpt-web/expectations.json` or a supplied results
JSON) and compares every required directory against `max(blink, gecko, webkit)` in
`tests/parity/wpt_reference.json`.

Pure Python 3.11+ standard library; no third-party packages required.
"""

from __future__ import annotations

import argparse
from dataclasses import asdict, dataclass
import json
from pathlib import Path
import sys


ROOT = Path(__file__).resolve().parents[1]
DEFAULT_REFERENCE_REL = "tests/parity/wpt_reference.json"
DEFAULT_EXPECTATIONS_REL = "crates/rustic-cli/tests/fixtures/wpt-web/expectations.json"
FALLBACK_EXPECTATIONS_REL = "tests/wpt-web/expectations.json"
EXPECTED_ENGINES: tuple[str, ...] = ("blink", "gecko", "webkit")


@dataclass(frozen=True)
class DirectoryParity:
    """Measured WPT parity for one required top-level WPT directory."""

    directory: str
    focus_area: str
    interop_focus: bool
    files: int
    passed: int
    total: int
    rustic_pass_rate: float
    reference_pass_rates: dict[str, float]
    best_engine: str
    best_engine_rate: float
    delta: float
    ok: bool
    errors: list[str]


@dataclass(frozen=True)
class WptParityReport:
    """Aggregate WPT parity gate report across all required directories."""

    upstream_repository: str
    upstream_revision: str
    pinned_date: str
    expectations_path: str
    directories: list[DirectoryParity]
    total_passed: int
    total_subtests: int
    overall_rustic_rate: float
    interop_focus_passed: int
    interop_focus_total: int
    interop_focus_rate: float
    errors: list[str]
    ok: bool


def _rate_percent(passed: int, total: int) -> float:
    if total <= 0:
        return 0.0
    return round((passed / total) * 100.0, 2)


def _resolve_expectations_path(
    repo_root: Path,
    override: Path | None,
    reference_data: dict | None,
) -> Path:
    if override is not None:
        return override.resolve()
    if isinstance(reference_data, dict):
        rel = reference_data.get("expectations_path")
        if isinstance(rel, str) and rel.strip():
            candidate = repo_root / rel.strip()
            if candidate.is_file():
                return candidate
    primary = repo_root / DEFAULT_EXPECTATIONS_REL
    if primary.is_file():
        return primary
    fallback = repo_root / FALLBACK_EXPECTATIONS_REL
    if fallback.is_file():
        return fallback
    return primary


def load_directory_counts(expectations_path: Path) -> tuple[dict[str, tuple[int, int, int]], list[str]]:
    """Aggregate `(files, passed, total)` per top-level WPT directory."""
    counts: dict[str, list[int]] = {}
    errors: list[str] = []

    if not expectations_path.is_file():
        return {}, [f"missing WPT expectations file: {expectations_path}"]

    try:
        data = json.loads(expectations_path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        return {}, [f"failed to parse WPT expectations {expectations_path}: {exc}"]

    if not isinstance(data, dict) or not data:
        return {}, [f"malformed WPT expectations object in {expectations_path}"]

    for key, value in data.items():
        if not isinstance(key, str) or not key.strip():
            errors.append("encountered empty test key in WPT expectations")
            continue
        top_dir = key.split("/", 1)[0]
        bucket = counts.setdefault(top_dir, [0, 0, 0])

        if isinstance(value, list):
            bucket[0] += 1
            for entry in value:
                if not isinstance(entry, dict) or "status" not in entry:
                    errors.append(f"malformed subtest entry in {key}")
                    continue
                bucket[2] += 1
                if entry["status"] == "PASS":
                    bucket[1] += 1
        elif isinstance(value, dict) and "passed" in value and "total" in value:
            try:
                passed_val = int(value["passed"])
                total_val = int(value["total"])
                files_val = int(value.get("files", 1))
            except (TypeError, ValueError):
                errors.append(f"non-integer pass counts for {key}")
                continue
            if passed_val < 0 or total_val < 0 or passed_val > total_val:
                errors.append(f"invalid pass counts for {key}: {passed_val}/{total_val}")
                continue
            bucket[0] += max(0, files_val)
            bucket[1] += passed_val
            bucket[2] += total_val
        else:
            errors.append(f"unsupported expectations value format for {key}")

    return {k: (v[0], v[1], v[2]) for k, v in counts.items()}, errors


def evaluate_wpt_parity(
    repo_root: Path = ROOT,
    *,
    reference_path: Path | None = None,
    expectations_path: Path | None = None,
) -> WptParityReport:
    """Compare Rustic's per-directory WPT pass rates against Blink, Gecko, and WebKit."""
    errors: list[str] = []
    dir_results: list[DirectoryParity] = []
    upstream_repo = ""
    upstream_rev = ""
    pinned_date = ""

    ref_file = reference_path.resolve() if reference_path else (repo_root / DEFAULT_REFERENCE_REL)
    if not ref_file.is_file():
        errors.append(f"missing WPT reference file: {ref_file}")
        return WptParityReport(
            upstream_repository=upstream_repo,
            upstream_revision=upstream_rev,
            pinned_date=pinned_date,
            expectations_path=str(expectations_path or ""),
            directories=[],
            total_passed=0,
            total_subtests=0,
            overall_rustic_rate=0.0,
            interop_focus_passed=0,
            interop_focus_total=0,
            interop_focus_rate=0.0,
            errors=errors,
            ok=False,
        )

    try:
        ref_data = json.loads(ref_file.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        errors.append(f"failed to parse WPT reference {ref_file}: {exc}")
        return WptParityReport(
            upstream_repository=upstream_repo,
            upstream_revision=upstream_rev,
            pinned_date=pinned_date,
            expectations_path=str(expectations_path or ""),
            directories=[],
            total_passed=0,
            total_subtests=0,
            overall_rustic_rate=0.0,
            interop_focus_passed=0,
            interop_focus_total=0,
            interop_focus_rate=0.0,
            errors=errors,
            ok=False,
        )

    if not isinstance(ref_data, dict):
        errors.append("WPT reference root must be a JSON object")
        ref_data = {}

    upstream_repo = str(ref_data.get("upstream_repository", "")).strip()
    upstream_rev = str(ref_data.get("upstream_revision", "")).strip()
    pinned_date = str(ref_data.get("pinned_date", "")).strip()
    if not upstream_repo:
        errors.append("WPT reference missing 'upstream_repository'")
    if not upstream_rev:
        errors.append("WPT reference missing 'upstream_revision'")

    raw_engines = ref_data.get("engines")
    if (
        not isinstance(raw_engines, list)
        or set(raw_engines) != set(EXPECTED_ENGINES)
        or len(raw_engines) != len(EXPECTED_ENGINES)
    ):
        errors.append(f"WPT reference 'engines' must contain exactly {list(EXPECTED_ENGINES)}")

    exp_file = _resolve_expectations_path(repo_root, expectations_path, ref_data)
    manifest_file = exp_file.parent / "manifest.json"
    if manifest_file.is_file() and upstream_rev:
        try:
            manifest = json.loads(manifest_file.read_text(encoding="utf-8"))
            manifest_rev = str(manifest.get("upstream_revision", "")).strip()
            if manifest_rev and manifest_rev != upstream_rev:
                errors.append(
                    f"WPT revision mismatch: reference has {upstream_rev}, "
                    f"manifest has {manifest_rev}"
                )
        except (OSError, json.JSONDecodeError) as exc:
            errors.append(f"failed to parse WPT manifest {manifest_file}: {exc}")

    dir_counts, count_errors = load_directory_counts(exp_file)
    errors.extend(count_errors)

    required_dirs = ref_data.get("directories")
    if not isinstance(required_dirs, dict) or not required_dirs:
        errors.append("WPT reference 'directories' must be a non-empty object")
        required_dirs = {}

    total_passed = 0
    total_subtests = 0
    interop_passed = 0
    interop_total = 0

    for dir_name in sorted(required_dirs.keys()):
        meta = required_dirs[dir_name]
        dir_errors: list[str] = []
        if not isinstance(meta, dict):
            dir_errors.append(f"directory metadata for '{dir_name}' must be an object")
            meta = {}

        focus_area = str(meta.get("focus_area", dir_name))
        interop_focus = bool(meta.get("interop_focus", False))
        raw_rates = meta.get("reference_pass_rates")
        ref_rates: dict[str, float] = {}

        if not isinstance(raw_rates, dict):
            dir_errors.append(f"{dir_name}: missing 'reference_pass_rates'")
        else:
            for engine in EXPECTED_ENGINES:
                val = raw_rates.get(engine)
                if not isinstance(val, (int, float)) or isinstance(val, bool) or not (0.0 <= float(val) <= 100.0):
                    dir_errors.append(f"{dir_name}: invalid reference pass rate for {engine}")
                else:
                    ref_rates[engine] = round(float(val), 2)

        files, passed, total = dir_counts.get(dir_name, (0, 0, 0))
        if total <= 0:
            dir_errors.append(f"{dir_name}: no measured subtests found in expectations")

        rustic_rate = _rate_percent(passed, total)
        if ref_rates:
            best_engine = max(EXPECTED_ENGINES, key=lambda e: ref_rates[e])
            best_rate = ref_rates[best_engine]
        else:
            best_engine = ""
            best_rate = 0.0

        delta = round(rustic_rate - best_rate, 2)
        if not dir_errors and rustic_rate < best_rate:
            dir_errors.append(
                f"{dir_name}: Rustic pass rate {rustic_rate:.2f}% ({passed}/{total}) is below "
                f"best engine {best_engine} {best_rate:.2f}% (delta {delta:+.2f}%)"
            )

        total_passed += passed
        total_subtests += total
        if interop_focus:
            interop_passed += passed
            interop_total += total

        dir_results.append(
            DirectoryParity(
                directory=dir_name,
                focus_area=focus_area,
                interop_focus=interop_focus,
                files=files,
                passed=passed,
                total=total,
                rustic_pass_rate=rustic_rate,
                reference_pass_rates=ref_rates,
                best_engine=best_engine,
                best_engine_rate=best_rate,
                delta=delta,
                ok=not dir_errors,
                errors=dir_errors,
            )
        )

    try:
        exp_display = exp_file.relative_to(repo_root).as_posix()
    except ValueError:
        exp_display = str(exp_file)

    all_ok = not errors and bool(dir_results) and all(d.ok for d in dir_results)
    return WptParityReport(
        upstream_repository=upstream_repo,
        upstream_revision=upstream_rev,
        pinned_date=pinned_date,
        expectations_path=exp_display,
        directories=dir_results,
        total_passed=total_passed,
        total_subtests=total_subtests,
        overall_rustic_rate=_rate_percent(total_passed, total_subtests),
        interop_focus_passed=interop_passed,
        interop_focus_total=interop_total,
        interop_focus_rate=_rate_percent(interop_passed, interop_total),
        errors=errors,
        ok=all_ok,
    )


def render_json(report: WptParityReport) -> str:
    """Render deterministic JSON report."""
    return json.dumps(asdict(report), indent=2, sort_keys=True) + "\n"


def render_summary(report: WptParityReport) -> str:
    """Render Markdown summary table and Interop focus-area overview."""
    status = "PASS" if report.ok else "FAIL"
    lines = [
        "# Rustic WPT Cross-Engine Parity Report (`release.interop`)",
        "",
        f"- Status: **{status}**",
        f"- WPT revision: `{report.upstream_repository}@{report.upstream_revision}` (pinned `{report.pinned_date}`)",
        f"- Expectations: `{report.expectations_path}`",
        f"- Overall Rustic pass rate: **{report.overall_rustic_rate:.2f}%** "
        f"({report.total_passed:,} / {report.total_subtests:,} subtests)",
        f"- Interop focus areas: **{report.interop_focus_rate:.2f}%** "
        f"({report.interop_focus_passed:,} / {report.interop_focus_total:,} subtests)",
        "",
        "| Directory | Focus Area | Rustic | Blink | Gecko | WebKit | Best | Delta | Status |",
        "| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |",
    ]
    for item in report.directories:
        blink = item.reference_pass_rates.get("blink", 0.0)
        gecko = item.reference_pass_rates.get("gecko", 0.0)
        webkit = item.reference_pass_rates.get("webkit", 0.0)
        row_status = "PASS" if item.ok else "FAIL"
        focus_badge = f"{item.focus_area} *" if item.interop_focus else item.focus_area
        lines.append(
            f"| `{item.directory}` | {focus_badge} | "
            f"{item.rustic_pass_rate:.2f}% ({item.passed}/{item.total}) | "
            f"{blink:.2f}% | {gecko:.2f}% | {webkit:.2f}% | "
            f"{item.best_engine_rate:.2f}% ({item.best_engine}) | "
            f"{item.delta:+.2f}% | {row_status} |"
        )

    all_errors = list(report.errors)
    for item in report.directories:
        all_errors.extend(item.errors)
    if all_errors:
        lines.append("")
        lines.append(f"## Parity Failures ({len(all_errors)})")
        for err in all_errors:
            lines.append(f"- {err}")

    return "\n".join(lines) + "\n"


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Verify Rustic's per-directory WPT pass rates against Blink, Gecko, and WebKit."
    )
    parser.add_argument("--repo-root", type=Path, default=ROOT)
    parser.add_argument("--reference", type=Path, default=None, help="Override path to wpt_reference.json.")
    parser.add_argument(
        "--expectations",
        type=Path,
        default=None,
        help="Override path to WPT expectations or results JSON.",
    )
    parser.add_argument("--json", dest="as_json", action="store_true", help="Emit deterministic JSON report.")
    parser.add_argument("--summary", action="store_true", help="Emit Markdown summary report.")
    parser.add_argument(
        "--check",
        action="store_true",
        help="Exit non-zero if any required WPT directory falls below the best engine's pass rate.",
    )
    args = parser.parse_args(argv)

    report = evaluate_wpt_parity(
        repo_root=args.repo_root.resolve(),
        reference_path=args.reference,
        expectations_path=args.expectations,
    )

    if args.as_json:
        sys.stdout.write(render_json(report))
    else:
        sys.stdout.write(render_summary(report))

    if args.check and not report.ok:
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
