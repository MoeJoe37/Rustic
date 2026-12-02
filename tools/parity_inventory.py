#!/usr/bin/env python3
"""Parity inventory validator and reporter for Rustic (`release.inventory`, PAR-01).

Reads a pinned MDN `browser-compat-data` snapshot (`tests/parity/bcd_snapshot.json`)
and cross-checks every feature against Rustic's capability catalog
(`progress/catalog.json`) and ADR 0018 decline rules.

Pure Python 3.11+ standard library; no third-party packages required.
"""

from __future__ import annotations

import argparse
from dataclasses import asdict, dataclass
import json
from pathlib import Path
import sys


ROOT = Path(__file__).resolve().parents[1]
DEFAULT_SNAPSHOT_REL = "tests/parity/bcd_snapshot.json"
DEFAULT_CATALOG_REL = "progress/catalog.json"
EXPECTED_ENGINES: tuple[str, ...] = ("chrome", "firefox", "safari")
VALID_DECISIONS: frozenset[str] = frozenset({"implemented", "planned", "declined"})


@dataclass(frozen=True)
class CatalogDrift:
    """Mismatch between a BCD entry's decision and the catalog capability status."""

    bcd_path: str
    catalog_id: str
    decision: str
    catalog_status: str
    message: str


@dataclass(frozen=True)
class InventoryReport:
    """Deterministic validation and summary report for the parity inventory."""

    bcd_version: str
    pinned_date: str
    engines: list[str]
    total_features: int
    decision_counts: dict[str, int]
    engine_tier_counts: dict[str, int]
    category_counts: dict[str, int]
    catalog_drift: list[CatalogDrift]
    errors: list[str]
    ok: bool


def load_catalog_index(catalog_path: Path) -> tuple[dict[str, dict[str, str]], list[str]]:
    """Load `progress/catalog.json` into a `catalog_id -> {status, milestone, group}` map."""
    errors: list[str] = []
    index: dict[str, dict[str, str]] = {}

    if not catalog_path.is_file():
        return index, [f"missing catalog file: {catalog_path}"]

    try:
        data = json.loads(catalog_path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        return index, [f"failed to parse catalog {catalog_path}: {exc}"]

    if not isinstance(data, dict) or not isinstance(data.get("groups"), list):
        return index, [f"malformed catalog structure in {catalog_path}"]

    for group in data["groups"]:
        if not isinstance(group, dict):
            continue
        group_id = str(group.get("id", ""))
        features = group.get("features", [])
        if not isinstance(features, list):
            continue
        for feature in features:
            if not isinstance(feature, dict):
                continue
            fid = feature.get("id")
            if isinstance(fid, str) and fid:
                index[fid] = {
                    "status": str(feature.get("status", "")),
                    "milestone": str(feature.get("milestone", "")),
                    "group": group_id,
                }

    if not index:
        errors.append(f"no capabilities found in catalog {catalog_path}")
    return index, errors


def _is_valid_adr_path(value: object) -> bool:
    if not isinstance(value, str):
        return False
    stripped = value.strip()
    return stripped.startswith("docs/adr/") and stripped.endswith(".md") and len(stripped) > len("docs/adr/.md")


def evaluate_inventory(
    snapshot_path: Path,
    catalog_path: Path,
    *,
    strict_catalog: bool = False,
) -> InventoryReport:
    """Validate the pinned BCD snapshot against `progress/catalog.json` and ADR 0018."""
    errors: list[str] = []
    drift: list[CatalogDrift] = []
    decision_counts: dict[str, int] = {"implemented": 0, "planned": 0, "declined": 0}
    engine_tier_counts: dict[str, int] = {"all_three": 0, "two_engines": 0, "one_engine": 0}
    category_counts: dict[str, int] = {}
    bcd_version = ""
    pinned_date = ""
    engines: list[str] = []
    total_features = 0

    catalog_index, catalog_errors = load_catalog_index(catalog_path)
    errors.extend(catalog_errors)

    if not snapshot_path.is_file():
        errors.append(f"missing BCD snapshot: {snapshot_path}")
        return InventoryReport(
            bcd_version=bcd_version,
            pinned_date=pinned_date,
            engines=engines,
            total_features=0,
            decision_counts=decision_counts,
            engine_tier_counts=engine_tier_counts,
            category_counts=category_counts,
            catalog_drift=drift,
            errors=errors,
            ok=False,
        )

    try:
        snapshot = json.loads(snapshot_path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        errors.append(f"failed to parse BCD snapshot {snapshot_path}: {exc}")
        return InventoryReport(
            bcd_version=bcd_version,
            pinned_date=pinned_date,
            engines=engines,
            total_features=0,
            decision_counts=decision_counts,
            engine_tier_counts=engine_tier_counts,
            category_counts=category_counts,
            catalog_drift=drift,
            errors=errors,
            ok=False,
        )

    if not isinstance(snapshot, dict):
        errors.append("BCD snapshot root must be a JSON object")
        return InventoryReport(
            bcd_version=bcd_version,
            pinned_date=pinned_date,
            engines=engines,
            total_features=0,
            decision_counts=decision_counts,
            engine_tier_counts=engine_tier_counts,
            category_counts=category_counts,
            catalog_drift=drift,
            errors=errors,
            ok=False,
        )

    raw_version = snapshot.get("bcd_version")
    if not isinstance(raw_version, str) or not raw_version.strip():
        errors.append("BCD snapshot missing non-empty 'bcd_version'")
    else:
        bcd_version = raw_version.strip()

    raw_date = snapshot.get("pinned_date")
    if not isinstance(raw_date, str) or not raw_date.strip():
        errors.append("BCD snapshot missing non-empty 'pinned_date'")
    else:
        pinned_date = raw_date.strip()

    raw_engines = snapshot.get("engines")
    if (
        not isinstance(raw_engines, list)
        or not all(isinstance(e, str) for e in raw_engines)
        or set(raw_engines) != set(EXPECTED_ENGINES)
        or len(raw_engines) != len(EXPECTED_ENGINES)
    ):
        errors.append(
            f"BCD snapshot 'engines' must contain exactly {list(EXPECTED_ENGINES)}"
        )
    else:
        engines = list(raw_engines)

    features = snapshot.get("features")
    if not isinstance(features, list) or not features:
        errors.append("BCD snapshot 'features' must be a non-empty list")
        features = []

    seen_paths: set[str] = set()
    total_features = len(features)

    for idx, entry in enumerate(features):
        if not isinstance(entry, dict):
            errors.append(f"feature[{idx}] must be a JSON object")
            continue

        bcd_path = entry.get("bcd_path")
        if not isinstance(bcd_path, str) or not bcd_path.strip():
            errors.append(f"feature[{idx}] missing non-empty 'bcd_path'")
            label = f"feature[{idx}]"
        else:
            bcd_path = bcd_path.strip()
            label = bcd_path
            if bcd_path in seen_paths:
                errors.append(f"duplicate bcd_path: {bcd_path}")
            seen_paths.add(bcd_path)

        category = entry.get("category", "uncategorized")
        if isinstance(category, str) and category.strip():
            cat_key = category.strip()
        else:
            cat_key = "uncategorized"
        category_counts[cat_key] = category_counts.get(cat_key, 0) + 1

        shipped_in = entry.get("shipped_in")
        valid_shipped = False
        if (
            not isinstance(shipped_in, list)
            or not shipped_in
            or not all(isinstance(e, str) and e in EXPECTED_ENGINES for e in shipped_in)
            or len(set(shipped_in)) != len(shipped_in)
        ):
            errors.append(
                f"{label}: 'shipped_in' must be a non-empty unique subset of {list(EXPECTED_ENGINES)}"
            )
        else:
            valid_shipped = True
            count = len(shipped_in)
            if count == 3:
                engine_tier_counts["all_three"] += 1
            elif count == 2:
                engine_tier_counts["two_engines"] += 1
            else:
                engine_tier_counts["one_engine"] += 1

        catalog_id = entry.get("catalog_id")
        if not isinstance(catalog_id, str) or not catalog_id.strip():
            errors.append(f"{label}: unmapped feature (missing non-empty 'catalog_id')")
            catalog_id_clean = ""
        else:
            catalog_id_clean = catalog_id.strip()
            if catalog_index and catalog_id_clean not in catalog_index:
                errors.append(
                    f"{label}: unknown catalog_id '{catalog_id_clean}' (not in progress/catalog.json)"
                )

        decision = entry.get("decision")
        if not isinstance(decision, str) or decision not in VALID_DECISIONS:
            errors.append(
                f"{label}: invalid or missing 'decision' (expected one of {sorted(VALID_DECISIONS)})"
            )
            continue

        decision_counts[decision] += 1

        if decision == "declined":
            reason = entry.get("reason")
            has_reason = isinstance(reason, str) and bool(reason.strip())
            if not has_reason:
                errors.append(f"{label}: declined feature must include a non-empty reviewed 'reason'")

            if valid_shipped and set(shipped_in) == set(EXPECTED_ENGINES):
                adr = entry.get("adr")
                if not _is_valid_adr_path(adr):
                    errors.append(
                        f"{label}: 3-engine declined feature must reference a security/privacy ADR ('docs/adr/*.md')"
                    )

        if catalog_id_clean and catalog_id_clean in catalog_index:
            cat_status = catalog_index[catalog_id_clean]["status"]
            if decision == "implemented" and cat_status == "planned":
                drift.append(
                    CatalogDrift(
                        bcd_path=label,
                        catalog_id=catalog_id_clean,
                        decision=decision,
                        catalog_status=cat_status,
                        message=(
                            f"{label}: decision is 'implemented' but catalog capability "
                            f"'{catalog_id_clean}' has status 'planned'"
                        ),
                    )
                )
            elif decision == "planned" and cat_status == "complete":
                drift.append(
                    CatalogDrift(
                        bcd_path=label,
                        catalog_id=catalog_id_clean,
                        decision=decision,
                        catalog_status=cat_status,
                        message=(
                            f"{label}: decision is 'planned' but catalog capability "
                            f"'{catalog_id_clean}' is already 'complete'"
                        ),
                    )
                )

    if strict_catalog:
        for item in drift:
            errors.append(f"catalog drift: {item.message}")

    return InventoryReport(
        bcd_version=bcd_version,
        pinned_date=pinned_date,
        engines=engines,
        total_features=total_features,
        decision_counts=decision_counts,
        engine_tier_counts=engine_tier_counts,
        category_counts=dict(sorted(category_counts.items())),
        catalog_drift=drift,
        errors=errors,
        ok=not errors,
    )


def render_json(report: InventoryReport) -> str:
    """Render deterministic JSON output."""
    return json.dumps(asdict(report), indent=2, sort_keys=True) + "\n"


def render_summary(report: InventoryReport) -> str:
    """Render a human-readable Markdown summary."""
    status = "PASS" if report.ok else "FAIL"
    lines = [
        "# Rustic Web Platform Parity Inventory (`release.inventory`)",
        "",
        f"- Status: **{status}**",
        f"- BCD version: `{report.bcd_version}` (pinned `{report.pinned_date}`)",
        f"- Comparison engines: `{', '.join(report.engines)}`",
        f"- Total mapped features: **{report.total_features}**",
        f"- Decisions: `{report.decision_counts['implemented']}` implemented, "
        f"`{report.decision_counts['planned']}` planned, "
        f"`{report.decision_counts['declined']}` declined",
        f"- Engine reach: `{report.engine_tier_counts['all_three']}` all-3, "
        f"`{report.engine_tier_counts['two_engines']}` 2-engine, "
        f"`{report.engine_tier_counts['one_engine']}` 1-engine",
        "",
        "| Category | Features |",
        "| --- | ---: |",
    ]
    for category, count in report.category_counts.items():
        lines.append(f"| `{category}` | {count} |")

    if report.catalog_drift:
        lines.append("")
        lines.append(f"## Catalog Drift ({len(report.catalog_drift)})")
        for item in report.catalog_drift:
            lines.append(f"- {item.message}")

    if report.errors:
        lines.append("")
        lines.append(f"## Validation Errors ({len(report.errors)})")
        for err in report.errors:
            lines.append(f"- {err}")

    return "\n".join(lines) + "\n"


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Validate and summarize Rustic's pinned browser-compat-data parity inventory."
    )
    parser.add_argument("--repo-root", type=Path, default=ROOT)
    parser.add_argument("--snapshot", type=Path, default=None, help="Override path to bcd_snapshot.json.")
    parser.add_argument("--catalog", type=Path, default=None, help="Override path to progress/catalog.json.")
    parser.add_argument(
        "--strict-catalog",
        action="store_true",
        help="Treat implemented/planned drift against progress/catalog.json as validation errors.",
    )
    parser.add_argument("--json", dest="as_json", action="store_true", help="Emit deterministic JSON report.")
    parser.add_argument("--summary", action="store_true", help="Emit Markdown summary report.")
    parser.add_argument(
        "--check",
        action="store_true",
        help="Exit non-zero if any parity inventory validation rule fails.",
    )
    args = parser.parse_args(argv)

    repo_root = args.repo_root.resolve()
    snapshot_path = args.snapshot.resolve() if args.snapshot else (repo_root / DEFAULT_SNAPSHOT_REL)
    catalog_path = args.catalog.resolve() if args.catalog else (repo_root / DEFAULT_CATALOG_REL)

    report = evaluate_inventory(
        snapshot_path=snapshot_path,
        catalog_path=catalog_path,
        strict_catalog=args.strict_catalog,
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
