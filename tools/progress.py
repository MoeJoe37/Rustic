#!/usr/bin/env python3
"""Render Rustic's evidence-backed, scope-weighted whole-engine progress map."""

import argparse
from fractions import Fraction
import hashlib
from html import escape
import json
import os
from pathlib import Path
import re
import sys


ROOT = Path(__file__).resolve().parents[1]
START = "<!-- rustic-progress:start -->"
END = "<!-- rustic-progress:end -->"
DEBT_START = "<!-- rustic-debt:start -->"
DEBT_END = "<!-- rustic-debt:end -->"
UI_START = "<!-- rustic-ui:start -->"
UI_END = "<!-- rustic-ui:end -->"
WEBCOMPAT_START = "<!-- rustic-webcompat:start -->"
WEBCOMPAT_END = "<!-- rustic-webcompat:end -->"
OUTPUTS = ("docs/progress/engine.svg", "docs/progress/data.json", "docs/progress/summary.md")
# The technical-debt payoff tracker ("debt-v1"): optional, so a
# tree with only the engine catalog still generates.
DEBT_CATALOG = "progress/debt.json"
DEBT_OUTPUTS = ("docs/progress/debt.svg", "docs/progress/debt-data.json", "docs/progress/debt.md")
# The Zen-inspired OLED desktop browser UI/UX tracker ("ui-v1"): optional.
UI_CATALOG = "progress/ui.json"
UI_OUTPUTS = ("docs/progress/ui.svg", "docs/progress/ui-data.json", "docs/progress/ui.md")
# Real-world web compatibility tracker ("webcompat-v1"): optional.
WEBCOMPAT_CATALOG = "progress/webcompat.json"
WEBCOMPAT_OUTPUTS = ("docs/progress/webcompat.svg", "docs/progress/webcompat-data.json", "docs/progress/webcompat.md")
IGNORED = {".git", "target", "artifacts", "__pycache__", "checkouts", ".idea", ".vscode"}
GROUPS = {"base", "url", "dom", "html", "css", "text", "layout", "paint", "js", "wasm", "web", "media", "graphics", "devices", "network", "storage", "security", "compositor", "platform", "a11y", "devtools", "extensions", "filtering", "perf", "harness", "release"}
SIZES = {1, 2, 3, 5, 8}
SHORT = {"base": "Base", "url": "URL", "dom": "DOM", "html": "HTML", "css": "CSS", "text": "Text", "layout": "Layout", "paint": "Paint", "js": "JS", "wasm": "Wasm", "web": "Web", "media": "Media", "graphics": "Gfx", "devices": "Device", "network": "Net", "storage": "Store", "security": "Sec", "compositor": "GPU", "platform": "Host", "a11y": "A11y", "devtools": "Dev", "extensions": "Ext", "filtering": "uBO", "perf": "Perf", "harness": "Harn", "release": "Rel"}
REQUIRED = {"release.complete", "platform.android", "platform.ios", "platform.linux", "platform.windows", "platform.macos", "js.conformance", "js.wasm", "security.audit", "html.conformance", "css.conformance", "layout.incremental", "compositor.parity", "wasm.conformance", "extensions.conformance", "filtering.acceptance", "security.brave", "security.privacy", "security.updates", "release.comparison",
            "media.conformance", "graphics.conformance", "devices.conformance", "perf.gate", "release.inventory", "release.interop", "release.mobile", "harness.acceptance"}

ENGINE = {
    "version": r"engine-v[1-9][0-9]*", "milestone": "M", "groups": GROUPS, "required": REQUIRED,
    "title": "Rustic engine completion", "heading": "Rustic · engine progress", "caption": "weighted engine completion",
    "summary": "Engine progress snapshot", "groups_title": "Subsystems", "whole": "engine",
    "desc": "Weighted engine completion",
    "scope_note": "block width = share of engine · fill = subsystem progress",
    "phases_title": "Roadmap milestones", "phases_heading": "Milestones", "phase_word": "Milestone",
    "phase_note": "share = portion of the whole engine scheduled in that milestone",
    "group_word": "Subsystem", "weight_word": "Engine weight", "points_word": "Engine points",
    "evidence": "Each line shows status, scope size (1, 2, 3, 5 or 8 points within its subsystem), roadmap milestone and share of the whole engine.",
    "legend": "Points: a subsystem's weight × its done fraction; all points sum to the overall percentage. 100% requires every capability and final acceptance on all five platforms.",
    "meaning": "100% requires all capabilities and final five-platform engine acceptance. Weights and sizes measure planned engine scope; they are not compatibility results or time estimates. See [PROGRESS.md](../PROGRESS.md).",
}
DEBT = {
    "version": r"debt-v[1-9][0-9]*", "milestone": "D", "groups": None, "required": None,
    "title": "Rustic technical debt payoff", "heading": "Rustic · technical debt payoff", "caption": "weighted technical debt payoff",
    "summary": "Technical debt payoff snapshot", "groups_title": "Areas", "whole": "debt tracker",
    "desc": "Weighted technical debt payoff",
    "scope_note": "block width = share of the debt tracker · fill = area progress",
    "phases_title": "Payoff waves", "phases_heading": "Waves", "phase_word": "Wave",
    "phase_note": "share = portion of the debt tracker scheduled in that wave",
    "group_word": "Area", "weight_word": "Weight", "points_word": "Points",
    "evidence": "Each line shows status, scope size (1, 2, 3, 5 or 8 points within its area), wave and share of the debt tracker.",
    "legend": "Points: an area's weight × its done fraction; all points sum to the overall percentage. 100% requires paying every open TD-NN row in docs/TECH_DEBT.md with regression tests.",
    "meaning": "100% means every open technical-debt row in [TECH_DEBT.md](../TECH_DEBT.md) is paid and verified by regression tests. Weights and sizes are scope allocations, not time estimates.",
}
UI = {
    "version": r"ui-v[1-9][0-9]*", "milestone": "U", "groups": None, "required": None,
    "title": "Rustic browser UI/UX (harness)", "heading": "Rustic · browser UI/UX (harness)", "caption": "weighted browser UI/UX completion",
    "summary": "Browser UI/UX (harness) snapshot", "groups_title": "Areas", "whole": "UI/UX tracker",
    "desc": "Weighted browser UI/UX completion",
    "scope_note": "block width = share of the UI/UX tracker · fill = area progress",
    "phases_title": "Phases", "phases_heading": "Phases", "phase_word": "Phase",
    "phase_note": "share = portion of the UI/UX tracker scheduled in that phase",
    "group_word": "Area", "weight_word": "Weight", "points_word": "Points",
    "evidence": "Each line shows status, scope size (1, 2, 3, 5 or 8 points within its area), phase and share of the UI/UX tracker.",
    "legend": "Points: an area's weight × its done fraction; all points sum to the overall percentage. 100% requires every UI/UX capability and the design validation gate in docs/UI_UX_SPEC.md.",
    "meaning": "100% means the browser harness implements the Zen-inspired, system-aware OLED Black, minimalist desktop UI/UX specification ([UI_UX_SPEC.md](../UI_UX_SPEC.md)), verified by interaction, accessibility and restraint-audit tests.",
}
WEBCOMPAT = {
    "version": r"webcompat-v[1-9][0-9]*", "milestone": "W", "groups": None, "required": None,
    "title": "Rustic real-world web compatibility", "heading": "Rustic · real-world web compatibility", "caption": "weighted live-website compatibility",
    "summary": "Real-world web compatibility snapshot", "groups_title": "Areas", "whole": "web-compat tracker",
    "desc": "Weighted real-world web compatibility",
    "scope_note": "block width = share of the web-compat tracker · fill = area progress",
    "phases_title": "Compatibility waves", "phases_heading": "Waves", "phase_word": "Wave",
    "phase_note": "share = portion of the web-compat tracker scheduled in that wave",
    "group_word": "Area", "weight_word": "Weight", "points_word": "Points",
    "evidence": "Each line shows status, scope size (1, 2, 3, 5 or 8 points within its area), wave and share of the web-compat tracker.",
    "legend": "Points: an area's weight × its done fraction; all points sum to the overall percentage. 100% requires running hard live websites (Google, YouTube, GitHub, SPAs) end-to-end.",
    "meaning": "100% means Rustic accurately renders and runs any live website — including hard modern apps like google.com and youtube.com — verified by automated compatibility, media, and stability gates ([WEB_COMPAT_PLAN.md](../WEB_COMPAT_PLAN.md)).",
}


def percent(value: Fraction) -> str:
    # Truncate instead of rounding a nearly complete engine up to 100%.
    whole, remainder = divmod(value.numerator * 100 // value.denominator, 100)
    return f"{whole}.{remainder:02d}"


def strip_block(text: str, start: str, end: str) -> str:
    if text.count(start) != 1 or text.count(end) != 1 or text.index(start) >= text.index(end):
        raise ValueError(f"README must contain one ordered {start} marker pair")
    before, rest = text.split(start)
    _, after = rest.split(end)
    return before + start + end + after


def normalize_readme(text: str) -> str:
    text = strip_block(text, START, END)
    if DEBT_START in text or DEBT_END in text:
        text = strip_block(text, DEBT_START, DEBT_END)
    if UI_START in text or UI_END in text:
        text = strip_block(text, UI_START, UI_END)
    if WEBCOMPAT_START in text or WEBCOMPAT_END in text:
        text = strip_block(text, WEBCOMPAT_START, WEBCOMPAT_END)
    return text


def check_evidence(evidence: list, root: Path, identifier: str) -> None:
    for entry in evidence:
        path = (root / entry.get("path", "")).resolve()
        marker = entry.get("marker")
        if entry.get("kind") not in {"source", "test"} or not path.is_relative_to(root.resolve()) or not path.is_file():
            raise ValueError(f"invalid evidence path for {identifier}")
        if not isinstance(marker, str) or not marker or marker not in path.read_text(encoding="utf-8"):
            raise ValueError(f"missing evidence marker for {identifier}: {entry['path']}")


def proven(evidence: list) -> bool:
    return {entry.get("kind") for entry in evidence} == {"source", "test"}


def validate(catalog: dict, root: Path, spec: dict | None = None) -> None:
    spec = spec or ENGINE
    if catalog.get("schema_version") != 2 or not re.fullmatch(spec["version"], catalog.get("catalog_version", "")):
        raise ValueError("unsupported progress schema/catalog version")
    prefix = spec["milestone"]
    milestones = catalog.get("milestones", [])
    milestone_ids = [milestone.get("id") for milestone in milestones]
    if milestone_ids != [f"{prefix}{index}" for index in range(1, len(milestones) + 1)] or not milestones:
        raise ValueError(f"milestones must be listed in order as {prefix}1, {prefix}2, ...")
    if any(not isinstance(milestone.get("label"), str) or not milestone["label"] for milestone in milestones):
        raise ValueError("every milestone needs a label")
    groups = catalog.get("groups", [])
    if spec["groups"] is not None:
        if {group.get("id") for group in groups} != spec["groups"] or len(groups) != len(spec["groups"]):
            raise ValueError(f"catalog must retain all {len(spec['groups'])} engine subsystems")
    else:
        ids = [group.get("id") for group in groups]
        if not groups or len(set(ids)) != len(ids) or not all(isinstance(i, str) and re.fullmatch(r"[a-z]+", i) for i in ids):
            raise ValueError("every group needs a unique lowercase ID")
        if any(not isinstance(group.get("short"), str) or not 0 < len(group["short"]) <= 8 for group in groups):
            raise ValueError("every group needs a short label of at most 8 characters")
    if any(type(group.get("weight")) is not int or group["weight"] <= 0 for group in groups) or sum(group["weight"] for group in groups) != 100:
        raise ValueError("positive integer subsystem weights must sum to 100")
    identifiers = set()
    for group in groups:
        if not isinstance(group.get("label"), str) or not group["label"] or not group.get("features"):
            raise ValueError("every subsystem needs a label and nonempty capability list")
        for feature in group["features"]:
            identifier = feature.get("id", "")
            if not re.fullmatch(re.escape(group["id"]) + r"\.[a-z0-9_.-]+", identifier) or identifier in identifiers:
                raise ValueError(f"invalid/duplicate capability ID: {identifier}")
            identifiers.add(identifier)
            if not isinstance(feature.get("label"), str) or not feature["label"]:
                raise ValueError(f"missing capability label: {identifier}")
            if type(feature.get("size")) is not int or feature["size"] not in SIZES:
                raise ValueError(f"capability size must be one of {sorted(SIZES)}: {identifier}")
            if feature.get("milestone") not in milestone_ids:
                raise ValueError(f"unknown capability milestone: {identifier}")
            status = feature.get("status")
            if status not in {"planned", "in_progress", "complete"}:
                raise ValueError(f"invalid capability status: {identifier}")
            if "external" in feature and (not isinstance(feature["external"], str) or not feature["external"] or status == "complete"):
                raise ValueError(f"an external dependency needs a description and an unfinished capability: {identifier}")
            evidence = feature.get("evidence", [])
            if status == "complete" and not proven(evidence):
                raise ValueError(f"completed capability needs source and test evidence: {identifier}")
            check_evidence(evidence, root, identifier)
            steps = feature.get("steps")
            if steps is None:
                continue
            if status != "in_progress" or not isinstance(steps, list) or len(steps) < 2:
                raise ValueError(f"only in-progress capabilities may list two or more steps: {identifier}")
            for step in steps:
                if not isinstance(step.get("label"), str) or not step["label"] or step.get("status") not in {"planned", "complete"}:
                    raise ValueError(f"every step needs a label and planned/complete status: {identifier}")
                if step["status"] == "complete" and not proven(step.get("evidence", [])):
                    raise ValueError(f"completed step needs source and test evidence: {identifier}")
                check_evidence(step.get("evidence", []), root, identifier)
            if all(step["status"] == "complete" for step in steps):
                raise ValueError(f"every step is complete; mark the capability complete: {identifier}")
    required = spec["required"] if spec["required"] is not None else set(catalog.get("gates", []))
    if spec["required"] is None and not required:
        raise ValueError("the catalog must name its acceptance gates")
    if not required.issubset(identifiers):
        raise ValueError("catalog is missing mandatory full-engine/platform acceptance gates")


def credit(feature: dict) -> Fraction:
    """Completion credit for one capability: 1, a verified step fraction, or 0."""
    if feature["status"] == "complete":
        return Fraction(1)
    if feature["status"] == "in_progress" and feature.get("steps"):
        return Fraction(sum(step["status"] == "complete" for step in feature["steps"]), len(feature["steps"]))
    return Fraction(0)


def source_fingerprint(root: Path) -> str:
    digest = hashlib.sha256()
    files = []
    for directory, dirs, names in os.walk(root):
        dirs[:] = [name for name in dirs if name not in IGNORED]
        files.extend(Path(directory) / name for name in names if name not in {".DS_Store", ".git"})
    for path in sorted(files):
        relative = path.relative_to(root).as_posix()
        if relative in OUTPUTS or relative in DEBT_OUTPUTS or relative in UI_OUTPUTS or relative in WEBCOMPAT_OUTPUTS:
            continue
        if path.is_symlink():
            raise ValueError(f"source snapshot does not follow symlinks: {relative}")
        content = path.read_bytes()
        if relative == "README.md":
            content = normalize_readme(content.decode("utf-8")).encode("utf-8")
        digest.update(relative.encode() + b"\0" + hashlib.sha256(content).digest())
    return digest.hexdigest()


def split(done: Fraction, verified: Fraction) -> dict:
    """Truncated display values whose verified + partial parts add up exactly."""
    shown, shown_verified = percent(done), percent(verified)
    return {"percent": shown, "verified_percent": shown_verified,
            "partial_percent": percent(Fraction(shown) - Fraction(shown_verified))}


def measure(catalog: dict, fingerprint: str) -> dict:
    groups = []
    overall = verified = Fraction(0)
    milestones = {milestone["id"]: {**milestone, "share": Fraction(0), "done": Fraction(0), "verified": Fraction(0),
                                    "completed": 0, "total": 0} for milestone in catalog["milestones"]}
    for group in catalog["groups"]:
        points = sum(feature["size"] for feature in group["features"])
        features, group_done, group_verified = [], Fraction(0), Fraction(0)
        for feature in group["features"]:
            share = Fraction(group["weight"] * feature["size"], points)
            earned = credit(feature)
            whole = Fraction(feature["status"] == "complete")
            group_done += share * earned
            group_verified += share * whole
            milestone = milestones[feature["milestone"]]
            milestone["share"] += share
            milestone["done"] += share * earned
            milestone["verified"] += share * whole
            milestone["completed"] += feature["status"] == "complete"
            milestone["total"] += 1
            features.append({**feature, "credit": percent(100 * earned), "engine_share": percent(share)})
        overall += group_done
        verified += group_verified
        weight = Fraction(group["weight"])
        groups.append({**group, "features": features, "points": points,
                       "completed": sum(feature["status"] == "complete" for feature in features),
                       "in_progress": sum(feature["status"] == "in_progress" for feature in features),
                       "total": len(features), "contribution": percent(group_done),
                       **split(100 * group_done / weight, 100 * group_verified / weight)})
    milestone_rows = []
    for milestone in milestones.values():
        share = milestone["share"]
        if not share:
            continue
        milestone_rows.append({"id": milestone["id"], "label": milestone["label"], "share": percent(share),
                               "completed": milestone["completed"], "total": milestone["total"],
                               **split(100 * milestone["done"] / share, 100 * milestone["verified"] / share)})
    completed = sum(group["completed"] for group in groups)
    total = sum(group["total"] for group in groups)
    stamp = {"source_fingerprint": fingerprint} if fingerprint else {}
    return {"schema_version": 2, "catalog_version": catalog["catalog_version"],
            **stamp, **split(overall, verified),
            "completed": completed, "in_progress": sum(group["in_progress"] for group in groups),
            "total": total, "fully_complete": completed == total,
            "meaning": catalog["meaning"], "milestones": milestone_rows, "groups": groups}


GREEN, BLUE, TRACK, EMPTY = "#2ea043", "#388bfd", "#21262d", "#30363d"
INK, SECONDARY, MUTED, CARD, LINE = "#f0f6fc", "#c9d1d9", "#8b949e", "#161b22", "#30363d"


def bar(x: float, y: float, width: float, height: float, done: str, verified: str, radius: float = 3) -> list[str]:
    """Track plus verified (green) and partial-credit (blue) fills scaled to `width`."""
    solid = float(Fraction(verified) * Fraction(width) / 100)
    total = float(Fraction(done) * Fraction(width) / 100)
    parts = [f'<rect x="{x:.2f}" y="{y}" width="{width:.2f}" height="{height}" rx="{radius}" fill="{TRACK}"/>']
    if total > solid:
        parts.append(f'<rect x="{x:.2f}" y="{y}" width="{max(total, 2):.2f}" height="{height}" rx="{radius}" fill="{BLUE}"/>')
    if solid > 0:
        parts.append(f'<rect x="{x:.2f}" y="{y}" width="{max(solid, 2):.2f}" height="{height}" rx="{radius}" fill="{GREEN}"/>')
    return parts


def text(x: float, y: float, value: str, size: int = 12, fill: str = SECONDARY, anchor: str = "start", weight: str = "400") -> str:
    return (f'<text x="{x:.2f}" y="{y}" fill="{fill}" font-size="{size}"'
            + (f' text-anchor="{anchor}"' if anchor != "start" else "")
            + (f' font-weight="{weight}"' if weight != "400" else "") + f'>{value}</text>')


def render_svg(data: dict, spec: dict | None = None) -> str:
    spec = spec or ENGINE
    left, width = 24, 952
    milestone_rows = (len(data["milestones"]) + 1) // 2
    scope_y = 150
    milestone_y = scope_y + 92
    table_y = milestone_y + 40 + milestone_rows * 30 + 12
    row = 30
    legend_y = table_y + 34 + len(data["groups"]) * row + 18
    height = legend_y + 76
    lines = [f'<svg xmlns="http://www.w3.org/2000/svg" width="1000" height="{height}" viewBox="0 0 1000 {height}" role="img" aria-labelledby="title desc">',
             f'<title id="title">{spec["title"]}: {data["percent"]}%</title>',
             f'<desc id="desc">{spec["desc"]} is {data["percent"]}%: {data["verified_percent"]}% from capabilities verified complete and {data["partial_percent"]}% partial credit from verified steps of in-progress capabilities. '
             'A scope map sizes every subsystem by its engine weight, milestone bars follow the roadmap, and each subsystem row shows capability cells sized by relative scope. Green is verified complete, blue is verified partial progress, gray is remaining.</desc>',
             f'<rect width="1000" height="{height}" rx="12" fill="#0d1117"/>',
             '<g font-family="DejaVu Sans,Arial,sans-serif">',
             text(left, 38, spec["heading"], 22, INK, weight="700"),
             text(left, 60, f'{data["completed"]}/{data["total"]} capabilities complete · {data["in_progress"]} in progress · {len(data["groups"])} {spec["groups_title"].lower()} · {escape(data["catalog_version"])}', 12, MUTED),
             text(976, 42, f'{data["percent"]}%', 32, INK, "end", "700"),
             text(976, 60, spec["caption"], 11, MUTED, "end")]
    lines += bar(left, 76, width, 14, data["percent"], data["verified_percent"], 4)
    remaining = percent(100 - Fraction(data["percent"]))
    lines += [f'<rect x="{left}" y="104" width="10" height="10" rx="2" fill="{GREEN}"/>',
              text(left + 16, 113, f'{data["verified_percent"]}% verified complete', 12),
              f'<rect x="{left + 200}" y="104" width="10" height="10" rx="2" fill="{BLUE}"/>',
              text(left + 216, 113, f'+{data["partial_percent"]}% partial credit (verified steps)', 12),
              f'<rect x="{left + 500}" y="104" width="10" height="10" rx="2" fill="{EMPTY}"/>',
              text(left + 516, 113, f'{remaining}% remaining', 12)]
    # Scope map: each block's width is its share of the engine, so filled area equals overall completion.
    lines += [text(left, scope_y - 8, "Scope map", 14, INK, weight="600"),
              text(976, scope_y - 8, spec["scope_note"], 11, MUTED, "end")]
    x = float(left)
    for index, group in enumerate(data["groups"]):
        span = width * group["weight"] / 100
        label = escape(group["label"])
        lines.append(f'<g><title>{label}: {group["percent"]}% of {group["weight"]}% engine weight ({group["contribution"]} engine points)</title>')
        lines += bar(x + 1, scope_y, span - 2, 32, group["percent"], group["verified_percent"], 3)
        # Alternate label rows so narrow neighbouring blocks never collide.
        lines += [f'<rect x="{x + span / 2 - 0.5:.2f}" y="{scope_y + 34}" width="1" height="{4 + 12 * (index % 2)}" fill="{LINE}"/>',
                  text(x + span / 2, scope_y + 48 + 12 * (index % 2), escape(group.get("short") or SHORT[group["id"]]), 10, MUTED, "middle")]
        lines.append('</g>')
        x += span
    # Milestones from docs/ROADMAP.md, weighted by the engine share of their capabilities.
    lines += [text(left, milestone_y + 4, spec["phases_title"], 14, INK, weight="600"),
              text(976, milestone_y + 4, spec["phase_note"], 11, MUTED, "end")]
    for index, milestone in enumerate(data["milestones"]):
        column, line = divmod(index, milestone_rows)
        mx, my = left + column * 488, milestone_y + 24 + line * 30
        label = escape(milestone["label"])
        lines += [f'<g><title>{milestone["id"]} {label}: {milestone["percent"]}% ({milestone["completed"]}/{milestone["total"]} capabilities, {milestone["share"]}% of engine)</title>',
                  text(mx, my + 12, milestone["id"], 12, MUTED, weight="600"),
                  text(mx + 36, my + 12, label, 12, SECONDARY)]
        lines += bar(mx + 200, my + 3, 150, 10, milestone["percent"], milestone["verified_percent"])
        lines += [text(mx + 410, my + 12, f'{milestone["percent"]}%', 12, INK, "end", "600"),
                  text(mx + 464, my + 12, f'{milestone["share"]}%', 11, MUTED, "end"), '</g>']
    # Subsystem table.
    lines += [text(left, table_y, spec["groups_title"], 14, INK, weight="600"),
              text(left, table_y + 22, spec["group_word"], 11, MUTED), text(236, table_y + 22, "Weight", 11, MUTED, "end"),
              text(252, table_y + 22, "Progress", 11, MUTED), text(504, table_y + 22, "Done", 11, MUTED, "end"),
              text(520, table_y + 22, "Capabilities (width = relative scope)", 11, MUTED),
              text(976, table_y + 22, "Points", 11, MUTED, "end"),
              f'<rect x="{left}" y="{table_y + 29}" width="{width}" height="1" fill="{LINE}"/>']
    for index, group in enumerate(data["groups"]):
        y = table_y + 34 + index * row
        label = escape(group["label"])
        lines.append(f'<g><title>{label}: {group["completed"]}/{group["total"]} capabilities complete, {group["percent"]}% done, {group["contribution"]} of {group["weight"]} engine points</title>')
        if index % 2:
            lines.append(f'<rect x="{left}" y="{y}" width="{width}" height="{row}" fill="{CARD}"/>')
        lines += [text(left + 8, y + 19, label, 12, INK), text(236, y + 19, f'{group["weight"]}%', 12, MUTED, "end")]
        lines += bar(252, y + 10, 200, 10, group["percent"], group["verified_percent"])
        lines.append(text(504, y + 19, f'{group["percent"]}%', 12, INK, "end", "600"))
        cx, scale = 520.0, Fraction(380, group["points"])
        for feature in group["features"]:
            cell = float(scale * feature["size"])
            status = feature["status"].replace("_", " ")
            tip = f'{escape(feature["label"])}: {status}, size {feature["size"]}, {feature["milestone"]}'
            if feature["status"] == "in_progress":
                tip += f', {feature["credit"]}% verified'
            if feature.get("external"):
                tip += f', external dependency: {escape(feature["external"])}'
            lines.append(f'<g><title>{tip}</title>')
            if feature["status"] == "complete":
                lines.append(f'<rect x="{cx:.2f}" y="{y + 8}" width="{cell - 2:.2f}" height="14" rx="2" fill="{GREEN}"/>')
            else:
                lines.append(f'<rect x="{cx:.2f}" y="{y + 8}" width="{cell - 2:.2f}" height="14" rx="2" fill="{EMPTY}"/>')
                filled = float(Fraction(feature["credit"]) * Fraction(cell - 2) / 100)
                if filled:
                    lines.append(f'<rect x="{cx:.2f}" y="{y + 8}" width="{filled:.2f}" height="14" rx="2" fill="{BLUE}"/>')
                if feature["status"] == "in_progress":
                    lines.append(f'<rect x="{cx + 0.5:.2f}" y="{y + 8.5}" width="{cell - 3:.2f}" height="13" rx="2" fill="none" stroke="{BLUE}"/>')
            lines.append('</g>')
            cx += cell
        lines += [text(976, y + 19, f'{group["contribution"]}', 12, SECONDARY, "end"), '</g>']
    for x, color, label, outline in [(left, GREEN, "Verified complete", False), (190, BLUE, "Partial credit from verified steps", False),
                                     (450, EMPTY, "In progress (outlined)", True), (640, EMPTY, "Planned / remaining", False)]:
        lines.append(f'<rect x="{x}" y="{legend_y}" width="12" height="12" rx="2" fill="{color}"' + (f' stroke="{BLUE}"' if outline else "") + '/>')
        lines.append(text(x + 20, legend_y + 11, label, 12))
    snapshot = f' · source snapshot {data["source_fingerprint"][:12]}' if "source_fingerprint" in data else ""
    lines += [text(left, legend_y + 38, spec["legend"], 11, SECONDARY),
              text(left, legend_y + 58, f'Weighted delivery progress · not a web-compatibility percentage{snapshot}', 11, MUTED),
              '</g>', '</svg>']
    return "\n".join(lines) + "\n"


def summary(data: dict, spec: dict | None = None) -> str:
    spec = spec or ENGINE
    stamp = f" Source fingerprint: `{data['source_fingerprint']}`." if "source_fingerprint" in data else ""
    lines = [f"# {spec['summary']}", "",
             f"**Overall completion: {data['percent']}%** = {data['verified_percent']}% verified complete + {data['partial_percent']}% partial credit. "
             f"{data['completed']}/{data['total']} capabilities complete, {data['in_progress']} in progress.", "",
             f"Catalog: `{data['catalog_version']}`.{stamp}", "",
             spec["meaning"], "",
             f"## {spec['phases_heading']}", "", f"| {spec['phase_word']} | Capabilities complete | Progress | Verified | Share of {spec['whole']} |", "| --- | --- | --- | --- | --- |"]
    for milestone in data["milestones"]:
        lines.append(f"| {milestone['id']} {milestone['label']} | {milestone['completed']}/{milestone['total']} | {milestone['percent']}% | {milestone['verified_percent']}% | {milestone['share']}% |")
    lines += ["", f"## {spec['groups_title']}", "", f"| {spec['group_word']} | Completed | In progress | Progress | Verified | {spec['weight_word']} | {spec['points_word']} |", "| --- | --- | --- | --- | --- | --- | --- |"]
    for group in data["groups"]:
        lines.append(f"| {group['label']} | {group['completed']}/{group['total']} | {group['in_progress']} | {group['percent']}% | {group['verified_percent']}% | {group['weight']}% | {group['contribution']} |")
    lines += ["", "## Capability evidence", "", spec["evidence"], ""]
    for group in data["groups"]:
        lines.extend([f"### {group['label']}", ""])
        for feature in group["features"]:
            proof = ", ".join(f"[{entry['kind']}](../../{entry['path']})" for entry in feature["evidence"])
            status = feature["status"].replace("_", " ")
            if feature["status"] == "in_progress":
                status += f" {feature['credit']}%"
            lines.append(f"- **{status}** `{feature['id']}` — {feature['label']} · size {feature['size']} · {feature['milestone']} · {feature['engine_share']}% of {spec['whole']}"
                         + (f" ({proof})" if proof else "")
                         + (f" · **external dependency:** {feature['external']}" if feature.get("external") else ""))
            for step in feature.get("steps", []):
                mark = "x" if step["status"] == "complete" else " "
                proof = ", ".join(f"[{entry['kind']}](../../{entry['path']})" for entry in step.get("evidence", []))
                lines.append(f"  - [{mark}] {step['label']}" + (f" ({proof})" if proof else ""))
        lines.append("")
    return "\n".join(lines)


def readme_block(data: dict) -> str:
    current = next((milestone for milestone in data["milestones"] if milestone["completed"] < milestone["total"]), None)
    focus = f" Current milestone: **{current['id']} {current['label']}**, {current['percent']}% done." if current else ""
    return "\n".join([START, "", "## Engine progress", "",
        "[![Rustic engine progress map](docs/progress/engine.svg)](docs/progress/summary.md)", "",
        f"**Overall engine completion: {data['percent']}%** ({data['verified_percent']}% verified complete + {data['partial_percent']}% partial credit) — "
        f"{data['completed']}/{data['total']} capabilities complete and {data['in_progress']} in progress across {len(data['groups'])} subsystems.{focus}", "",
        "100% requires the full capability catalog and final engine acceptance on Windows, macOS, Linux, Android and iOS. This is weighted delivery progress; see [measurement and automatic updates](docs/PROGRESS.md).", "", END])


def debt_block(data: dict) -> str:
    current = next((milestone for milestone in data["milestones"] if milestone["completed"] < milestone["total"]), None)
    focus = f" Current wave: **{current['id']} {current['label']}**, {current['percent']}% done." if current else ""
    return "\n".join([DEBT_START, "", "## Technical debt payoff", "",
        "[![Rustic technical debt payoff map](docs/progress/debt.svg)](docs/progress/debt.md)", "",
        f"**Technical debt payoff: {data['percent']}%** ({data['verified_percent']}% verified paid + {data['partial_percent']}% partial credit) — "
        f"{data['completed']}/{data['total']} technical-debt items paid and {data['in_progress']} in progress across {len(data['groups'])} areas.{focus}", "",
        "This tracker measures paying down every open `TD-NN` row in [docs/TECH_DEBT.md](docs/TECH_DEBT.md) with regression tests.", "",
        DEBT_END])


def ui_block(data: dict) -> str:
    current = next((milestone for milestone in data["milestones"] if milestone["completed"] < milestone["total"]), None)
    focus = f" Current phase: **{current['id']} {current['label']}**, {current['percent']}% done." if current else ""
    return "\n".join([UI_START, "", "## Browser UI/UX (harness)", "",
        "[![Rustic browser UI/UX map](docs/progress/ui.svg)](docs/progress/ui.md)", "",
        f"**Browser UI/UX: {data['percent']}%** ({data['verified_percent']}% verified complete + {data['partial_percent']}% partial credit) — "
        f"{data['completed']}/{data['total']} capabilities complete and {data['in_progress']} in progress across {len(data['groups'])} areas.{focus}", "",
        "This tracker measures implementing the Zen-inspired, system-aware OLED Black, minimalist desktop browser interface specified in [docs/UI_UX_SPEC.md](docs/UI_UX_SPEC.md).", "",
        UI_END])


def webcompat_block(data: dict) -> str:
    current = next((milestone for milestone in data["milestones"] if milestone["completed"] < milestone["total"]), None)
    focus = f" Current wave: **{current['id']} {current['label']}**, {current['percent']}% done." if current else ""
    return "\n".join([WEBCOMPAT_START, "", "## Real-world web compatibility", "",
        "[![Rustic real-world web compatibility map](docs/progress/webcompat.svg)](docs/progress/webcompat.md)", "",
        f"**Real-world web compatibility: {data['percent']}%** ({data['verified_percent']}% verified complete + {data['partial_percent']}% partial credit) — "
        f"{data['completed']}/{data['total']} capabilities complete and {data['in_progress']} in progress across {len(data['groups'])} areas.{focus}", "",
        "This tracker measures making Rustic accurately render and run any live website — including hard modern apps like google.com and youtube.com — as planned in [docs/WEB_COMPAT_PLAN.md](docs/WEB_COMPAT_PLAN.md).", "",
        WEBCOMPAT_END])


def replace_block(text: str, start: str, end: str, block: str) -> str:
    before, rest = text.split(start)
    _, after = rest.split(end)
    return before + block + after


def generate(root: Path) -> tuple[dict, dict[Path, str]]:
    catalog = json.loads((root / "progress/catalog.json").read_text(encoding="utf-8"))
    validate(catalog, root)
    data = measure(catalog, source_fingerprint(root))
    readme = (root / "README.md").read_text(encoding="utf-8")
    readme = replace_block(readme, START, END, readme_block(data))
    outputs = {root / OUTPUTS[0]: render_svg(data), root / OUTPUTS[1]: json.dumps(data, indent=2) + "\n",
               root / OUTPUTS[2]: summary(data)}
    debt_path = root / DEBT_CATALOG
    if debt_path.is_file():
        debt = json.loads(debt_path.read_text(encoding="utf-8"))
        validate(debt, root, DEBT)
        measured = measure(debt, None)
        outputs.update({root / DEBT_OUTPUTS[0]: render_svg(measured, DEBT),
                        root / DEBT_OUTPUTS[1]: json.dumps(measured, indent=2) + "\n",
                        root / DEBT_OUTPUTS[2]: summary(measured, DEBT)})
        if DEBT_START not in readme:
            raise ValueError("README needs the rustic-debt marker pair for the technical debt tracker")
        readme = replace_block(readme, DEBT_START, DEBT_END, debt_block(measured))
    ui_path = root / UI_CATALOG
    if ui_path.is_file():
        ui = json.loads(ui_path.read_text(encoding="utf-8"))
        validate(ui, root, UI)
        measured_ui = measure(ui, None)
        outputs.update({root / UI_OUTPUTS[0]: render_svg(measured_ui, UI),
                        root / UI_OUTPUTS[1]: json.dumps(measured_ui, indent=2) + "\n",
                        root / UI_OUTPUTS[2]: summary(measured_ui, UI)})
        if UI_START in readme:
            readme = replace_block(readme, UI_START, UI_END, ui_block(measured_ui))
    webcompat_path = root / WEBCOMPAT_CATALOG
    if webcompat_path.is_file():
        webcompat = json.loads(webcompat_path.read_text(encoding="utf-8"))
        validate(webcompat, root, WEBCOMPAT)
        measured_wc = measure(webcompat, None)
        outputs.update({root / WEBCOMPAT_OUTPUTS[0]: render_svg(measured_wc, WEBCOMPAT),
                        root / WEBCOMPAT_OUTPUTS[1]: json.dumps(measured_wc, indent=2) + "\n",
                        root / WEBCOMPAT_OUTPUTS[2]: summary(measured_wc, WEBCOMPAT)})
        if WEBCOMPAT_START in readme:
            readme = replace_block(readme, WEBCOMPAT_START, WEBCOMPAT_END, webcompat_block(measured_wc))
    outputs[root / "README.md"] = readme
    return data, outputs


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=ROOT)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--write", action="store_true")
    mode.add_argument("--check", action="store_true")
    args = parser.parse_args()
    try:
        data, outputs = generate(args.root.resolve())
        stale = [str(path.relative_to(args.root.resolve())) for path, content in outputs.items() if not path.exists() or path.read_text(encoding="utf-8") != content]
        if args.check and stale:
            raise ValueError("stale progress outputs: " + ", ".join(stale) + "; run python3 tools/progress.py --write")
        if args.write:
            for path, content in outputs.items():
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(content, encoding="utf-8", newline="\n")
        print(f"Engine progress: {data['percent']}% ({data['completed']}/{data['total']} capabilities); snapshot {data['source_fingerprint'][:12]}")
        return 0
    except (OSError, ValueError, KeyError, TypeError) as exc:
        print(f"Progress error: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
