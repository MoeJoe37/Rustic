#!/usr/bin/env python3
"""Validate Rustic's 100-site real-web top-sites corpus manifest (P1 render.top_sites).

Checks tests/corpus/top100/manifest.json for:
- version format (`top100-vN`)
- exactly 100 sites with unique ranks 1..=100 and unique slug IDs
- required web categories (search, video_streaming, social_community,
  ecommerce, news_publishing, developer_docs, productivity_maps,
  finance_gov_intl)
- internationalization & theme coverage (RTL, CJK, light, and dark)
- strict screenshot-tolerance bounds (tolerance_channel <= 4,
  tolerance_diff_ratio <= 0.02) and non-blank rendering floors
- non-empty domains, titles, headings, viewports, and hex accents

Usage:
    python3 tools/top_sites_gate.py --check --summary
    python3 tools/top_sites_gate.py --check --json
"""

from __future__ import annotations

import argparse
from collections import Counter
import json
from pathlib import Path
import re
import sys
from typing import Any

ROOT = Path(__file__).resolve().parents[1]
DEFAULT_MANIFEST = ROOT / "tests/corpus/top100/manifest.json"

REQUIRED_SITE_COUNT = 100
REQUIRED_CATEGORIES = (
    "search",
    "video_streaming",
    "social_community",
    "ecommerce",
    "news_publishing",
    "developer_docs",
    "productivity_maps",
    "finance_gov_intl",
)
VALID_ARCHETYPES = frozenset(REQUIRED_CATEGORIES)
VALID_DIRS = frozenset(("ltr", "rtl"))
VALID_THEMES = frozenset(("light", "dark"))

MAX_TOLERANCE_CHANNEL = 4
MAX_TOLERANCE_DIFF_RATIO = 0.02
MIN_DISTINCT_COLORS = 4
MIN_NON_BG_RATIO = 0.05

VERSION_RE = re.compile(r"^top100-v[0-9]+$")
ID_RE = re.compile(r"^[a-z0-9_]+$")
HEX_RE = re.compile(r"^#[0-9a-fA-F]{6}$")


def _is_strict_int(value: Any) -> bool:
    return isinstance(value, int) and not isinstance(value, bool)


def _is_strict_number(value: Any) -> bool:
    return isinstance(value, (int, float)) and not isinstance(value, bool)


def _has_cjk_char(text: str) -> bool:
    for ch in text:
        code = ord(ch)
        if (
            0x3040 <= code <= 0x30FF
            or 0x3400 <= code <= 0x4DBF
            or 0x4E00 <= code <= 0x9FFF
        ):
            return True
    return False


def validate_manifest(manifest: Any) -> tuple[list[str], dict[str, Any]]:
    """Validate a parsed top-100 manifest object and return `(errors, summary)`."""
    errors: list[str] = []
    if not isinstance(manifest, dict):
        return (["manifest root must be a JSON object"], {})

    version = manifest.get("version")
    if not isinstance(version, str) or not VERSION_RE.fullmatch(version):
        errors.append("manifest version must match 'top100-vN'")

    sites = manifest.get("sites")
    if not isinstance(sites, list):
        return (errors + ["manifest 'sites' must be a JSON array"], {})

    if len(sites) != REQUIRED_SITE_COUNT:
        errors.append(
            f"expected exactly {REQUIRED_SITE_COUNT} sites, found {len(sites)}"
        )

    seen_ranks: set[int] = set()
    duplicate_ranks: list[int] = []
    seen_ids: set[str] = set()
    duplicate_ids: list[str] = []

    categories: Counter[str] = Counter()
    themes: Counter[str] = Counter()
    dirs: Counter[str] = Counter()
    scripts: Counter[str] = Counter()
    cjk_sites = 0
    max_channel = 0
    max_diff_ratio = 0.0

    for index, site in enumerate(sites):
        label = f"sites[{index}]"
        if not isinstance(site, dict):
            errors.append(f"{label}: entry must be an object")
            continue

        site_id = site.get("id")
        if not isinstance(site_id, str) or not ID_RE.fullmatch(site_id):
            errors.append(f"{label}: id must be a non-empty snake_case slug")
        else:
            label = f"{label} ({site_id})"
            if site_id in seen_ids:
                duplicate_ids.append(site_id)
            seen_ids.add(site_id)

        rank = site.get("rank")
        if not _is_strict_int(rank) or not (1 <= rank <= REQUIRED_SITE_COUNT):
            errors.append(
                f"{label}: rank must be an integer in 1..={REQUIRED_SITE_COUNT}"
            )
        else:
            if rank in seen_ranks:
                duplicate_ranks.append(rank)
            seen_ranks.add(rank)

        for field in ("domain", "title", "sample_heading"):
            value = site.get(field)
            if not isinstance(value, str) or not value.strip():
                errors.append(f"{label}: '{field}' must be a non-empty string")

        category = site.get("category")
        if not isinstance(category, str) or category not in REQUIRED_CATEGORIES:
            errors.append(f"{label}: unknown category {category!r}")
        else:
            categories[category] += 1

        archetype = site.get("archetype")
        if not isinstance(archetype, str) or archetype not in VALID_ARCHETYPES:
            errors.append(f"{label}: unknown archetype {archetype!r}")

        direction = site.get("dir")
        if not isinstance(direction, str) or direction not in VALID_DIRS:
            errors.append(f"{label}: dir must be 'ltr' or 'rtl'")
        else:
            dirs[direction] += 1

        theme = site.get("theme")
        if not isinstance(theme, str) or theme not in VALID_THEMES:
            errors.append(f"{label}: theme must be 'light' or 'dark'")
        else:
            themes[theme] += 1

        viewport = site.get("viewport")
        if (
            not isinstance(viewport, list)
            or len(viewport) != 2
            or not all(_is_strict_int(dim) for dim in viewport)
            or not (320 <= viewport[0] <= 3840 and 240 <= viewport[1] <= 2160)
        ):
            errors.append(
                f"{label}: viewport must be [width, height] ints within 320..3840 x 240..2160"
            )

        tol_channel = site.get("tolerance_channel")
        if (
            not _is_strict_int(tol_channel)
            or not (0 <= tol_channel <= MAX_TOLERANCE_CHANNEL)
        ):
            errors.append(
                f"{label}: tolerance_channel must be an int in 0..={MAX_TOLERANCE_CHANNEL}"
            )
        else:
            max_channel = max(max_channel, tol_channel)

        tol_ratio = site.get("tolerance_diff_ratio")
        if (
            not _is_strict_number(tol_ratio)
            or not (0.0 <= float(tol_ratio) <= MAX_TOLERANCE_DIFF_RATIO)
        ):
            errors.append(
                f"{label}: tolerance_diff_ratio must be in 0.0..={MAX_TOLERANCE_DIFF_RATIO}"
            )
        else:
            max_diff_ratio = max(max_diff_ratio, float(tol_ratio))

        min_colors = site.get("min_distinct_colors")
        if not _is_strict_int(min_colors) or min_colors < MIN_DISTINCT_COLORS:
            errors.append(
                f"{label}: min_distinct_colors must be an int >= {MIN_DISTINCT_COLORS}"
            )

        min_non_bg = site.get("min_non_bg_ratio")
        if (
            not _is_strict_number(min_non_bg)
            or not (MIN_NON_BG_RATIO <= float(min_non_bg) <= 1.0)
        ):
            errors.append(
                f"{label}: min_non_bg_ratio must be in {MIN_NON_BG_RATIO}..=1.0"
            )

        accent = site.get("accent_hex")
        if not isinstance(accent, str) or not HEX_RE.fullmatch(accent):
            errors.append(f"{label}: accent_hex must match #RRGGBB")

        script = site.get("script")
        if isinstance(script, str) and script.strip():
            scripts[script] += 1
        lang = site.get("lang")
        heading = site.get("sample_heading", "")
        if (
            script == "cjk"
            or lang in ("ja", "zh")
            or (isinstance(heading, str) and _has_cjk_char(heading))
        ):
            cjk_sites += 1

    if duplicate_ranks:
        errors.append(f"duplicate ranks found: {sorted(set(duplicate_ranks))}")
    if duplicate_ids:
        errors.append(f"duplicate site ids found: {sorted(set(duplicate_ids))}")
    expected_ranks = set(range(1, REQUIRED_SITE_COUNT + 1))
    missing_ranks = sorted(expected_ranks - seen_ranks)
    if missing_ranks:
        errors.append(
            f"missing ranks (showing up to 10): {missing_ranks[:10]}"
        )

    for required_category in REQUIRED_CATEGORIES:
        if categories[required_category] == 0:
            errors.append(f"missing required category: {required_category}")

    if dirs["rtl"] == 0:
        errors.append("missing required RTL coverage (at least one dir='rtl' site)")
    if dirs["ltr"] == 0:
        errors.append("missing required LTR coverage (at least one dir='ltr' site)")
    if cjk_sites == 0:
        errors.append("missing required CJK coverage (at least one CJK site)")
    if themes["light"] == 0 or themes["dark"] == 0:
        errors.append("both 'light' and 'dark' themes must be represented")

    summary = {
        "version": version,
        "total_sites": len(sites),
        "unique_ranks": len(seen_ranks),
        "unique_ids": len(seen_ids),
        "categories": dict(sorted(categories.items())),
        "themes": dict(sorted(themes.items())),
        "directions": dict(sorted(dirs.items())),
        "scripts": dict(sorted(scripts.items())),
        "cjk_sites": cjk_sites,
        "max_tolerance_channel": max_channel,
        "max_tolerance_diff_ratio": max_diff_ratio,
        "valid": not errors,
        "error_count": len(errors),
    }
    return errors, summary


def load_and_validate(path: Path = DEFAULT_MANIFEST) -> tuple[list[str], dict[str, Any]]:
    """Read a JSON manifest file from disk and validate it."""
    data = json.loads(path.read_text(encoding="utf-8"))
    return validate_manifest(data)


def format_summary(summary: dict[str, Any]) -> str:
    """Format a concise human-readable summary of the top-100 corpus."""
    cats = ", ".join(f"{k}={v}" for k, v in summary.get("categories", {}).items())
    themes = ", ".join(f"{k}={v}" for k, v in summary.get("themes", {}).items())
    dirs = ", ".join(f"{k}={v}" for k, v in summary.get("directions", {}).items())
    scripts = ", ".join(f"{k}={v}" for k, v in summary.get("scripts", {}).items())
    status = "PASS" if summary.get("valid") else "FAIL"
    lines = [
        f"Top-100 Corpus Gate ({summary.get('version', 'unknown')}): {status}",
        f"Sites: {summary.get('total_sites', 0)} "
        f"(unique ranks: {summary.get('unique_ranks', 0)}, "
        f"unique ids: {summary.get('unique_ids', 0)})",
        f"Categories: {cats}",
        f"Themes: {themes} | Directions: {dirs} | CJK sites: {summary.get('cjk_sites', 0)}",
        f"Scripts: {scripts}",
        f"Max tolerances: channel<={summary.get('max_tolerance_channel', 0)}, "
        f"diff_ratio<={summary.get('max_tolerance_diff_ratio', 0.0)}",
    ]
    return "\n".join(lines) + "\n"


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "--manifest",
        type=Path,
        default=DEFAULT_MANIFEST,
        help="path to top100 manifest.json",
    )
    parser.add_argument(
        "--check",
        action="store_true",
        help="validate the manifest and exit non-zero on error",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        dest="emit_json",
        help="print machine-readable JSON validation report",
    )
    parser.add_argument(
        "--summary",
        action="store_true",
        help="print human-readable corpus summary",
    )
    args = parser.parse_args(argv)

    try:
        errors, summary = load_and_validate(args.manifest)
    except (OSError, json.JSONDecodeError) as exc:
        print(f"top_sites_gate: failed to read {args.manifest}: {exc}", file=sys.stderr)
        return 1

    if args.emit_json:
        payload = {"summary": summary, "errors": errors}
        sys.stdout.write(json.dumps(payload, indent=2, sort_keys=True) + "\n")
    elif args.summary or not args.check:
        sys.stdout.write(format_summary(summary))

    if errors:
        for err in errors:
            print(f"ERROR: {err}", file=sys.stderr)
        return 1

    if args.check and not args.emit_json and not args.summary:
        sys.stdout.write(
            f"top_sites_gate: OK ({summary['total_sites']} sites validated)\n"
        )
    return 0


if __name__ == "__main__":
    sys.exit(main())
