#!/usr/bin/env python3
"""Universal website compatibility gate for Rustic (P1 render.any_website).

Provides two modes:
1. Era-corpus manifest validation (`--check`, `--summary`, `--json`):
   Validates `tests/corpus/eras/manifest.json` covers all 4 web eras
   (`1996-2003`, `2004-2012`, `2013-2019`, `2020-2026`), quirks/legacy and
   modern SPA patterns, RTL + CJK + multi-script coverage, light/dark themes,
   strict screenshot tolerances (`tolerance_channel <= 2`,
   `tolerance_diff_ratio <= 0.01`), and that every archived HTML file exists.

2. Arbitrary URL or local HTML verification (`--url <URL>` or `--html <PATH>`):
   Invokes Rustic's compiled `rustic render` binary on any user-supplied URL or
   local HTML file, checks exit code 0 (zero renderer crash), verifies non-blank
   PNG output, and optionally compares against `--reference <PNG>` within
   `--tolerance-channel` / `--tolerance-ratio`.

Usage:
    python3 tools/any_website_gate.py --check --summary
    python3 tools/any_website_gate.py --check --json
    python3 tools/any_website_gate.py --html tests/corpus/eras/legacy_1998_portal.html
    python3 tools/any_website_gate.py --url https://example.com --reference ref.png
"""

from __future__ import annotations

import argparse
from collections import Counter
import json
from pathlib import Path
import re
import shutil
import struct
import subprocess
import sys
import tempfile
from typing import Any
import zlib

ROOT = Path(__file__).resolve().parents[1]
DEFAULT_MANIFEST = ROOT / "tests/corpus/eras/manifest.json"

REQUIRED_ERAS = (
    "1996-2003",
    "2004-2012",
    "2013-2019",
    "2020-2026",
)
ERA_YEAR_BOUNDS: dict[str, tuple[int, int]] = {
    "1996-2003": (1996, 2003),
    "2004-2012": (2004, 2012),
    "2013-2019": (2013, 2019),
    "2020-2026": (2020, 2026),
}
REQUIRED_MODES = frozenset(("quirks", "frameset", "standards"))
REQUIRED_INTL_SCRIPTS = frozenset(
    ("arabic", "hebrew", "cjk", "hangul", "devanagari", "cyrillic", "greek", "emoji")
)
REQUIRED_FEATURES = frozenset(
    (
        "quirks_mode",
        "nested_tables",
        "css_floats",
        "vendor_prefixes",
        "flexbox",
        "css_grid",
        "broken_subresources_404",
        "uncaught_script_error_resilience",
        "css_layers",
        "mask_image",
        "svg_filter_url",
        "svg_clip_path_url",
    )
)
VALID_DIRS = frozenset(("ltr", "rtl"))
VALID_THEMES = frozenset(("light", "dark"))

MAX_TOLERANCE_CHANNEL = 2
MAX_TOLERANCE_DIFF_RATIO = 0.01
MIN_DISTINCT_COLORS = 4
MIN_NON_BG_RATIO = 0.05

VERSION_RE = re.compile(r"^eras-v[0-9]+$")
ID_RE = re.compile(r"^[a-z0-9_]+$")
PNG_SIGNATURE = b"\x89PNG\r\n\x1a\n"


def _is_strict_int(value: Any) -> bool:
    return isinstance(value, int) and not isinstance(value, bool)


def _is_strict_number(value: Any) -> bool:
    return isinstance(value, (int, float)) and not isinstance(value, bool)


def _paeth_predictor(a: int, b: int, c: int) -> int:
    p = a + b - c
    pa = abs(p - a)
    pb = abs(p - b)
    pc = abs(p - c)
    if pa <= pb and pa <= pc:
        return a
    if pb <= pc:
        return b
    return c


def decode_png_rgba(data: bytes) -> tuple[int, int, bytes]:
    """Decode an 8-bit non-interlaced PNG image into `(width, height, rgba_bytes)`.

    Supports color types 0 (grayscale), 2 (RGB), 4 (grayscale+alpha), and 6 (RGBA)
    with all five standard PNG scanline filters using only the Python standard library.
    """
    if len(data) < 8 or data[:8] != PNG_SIGNATURE:
        raise ValueError("invalid PNG signature")

    offset = 8
    width = 0
    height = 0
    bit_depth = 0
    color_type = -1
    interlace = 0
    idat_parts: list[bytes] = []
    saw_ihdr = False
    saw_iend = False

    while offset + 8 <= len(data):
        chunk_len, chunk_type = struct.unpack(">I4s", data[offset : offset + 8])
        offset += 8
        if offset + chunk_len + 4 > len(data):
            raise ValueError(f"truncated PNG chunk {chunk_type!r}")
        chunk_data = data[offset : offset + chunk_len]
        offset += chunk_len + 4  # skip CRC

        if chunk_type == b"IHDR":
            if chunk_len != 13:
                raise ValueError("invalid IHDR chunk length")
            width, height, bit_depth, color_type, compression, filter_method, interlace = (
                struct.unpack(">IIBBBBB", chunk_data)
            )
            if compression != 0 or filter_method != 0:
                raise ValueError("unsupported PNG compression or filter method")
            saw_ihdr = True
        elif chunk_type == b"IDAT":
            idat_parts.append(chunk_data)
        elif chunk_type == b"IEND":
            saw_iend = True
            break

    if not saw_ihdr or not saw_iend:
        raise ValueError("missing IHDR or IEND chunk in PNG")
    if width <= 0 or height <= 0:
        raise ValueError(f"invalid PNG dimensions {width}x{height}")
    if bit_depth != 8:
        raise ValueError(f"unsupported PNG bit depth {bit_depth} (only 8-bit supported)")
    if interlace != 0:
        raise ValueError("interlaced PNGs are not supported")

    channels_map = {0: 1, 2: 3, 4: 2, 6: 4}
    if color_type not in channels_map:
        raise ValueError(f"unsupported PNG color type {color_type}")
    bpp = channels_map[color_type]

    raw = zlib.decompress(b"".join(idat_parts))
    stride = width * bpp
    expected_len = height * (1 + stride)
    if len(raw) != expected_len:
        raise ValueError(
            f"unexpected decompressed PNG byte count {len(raw)} (expected {expected_len})"
        )

    prev_row = bytearray(stride)
    rgba = bytearray(width * height * 4)
    raw_pos = 0
    out_pos = 0

    for _ in range(height):
        filter_type = raw[raw_pos]
        raw_pos += 1
        row = bytearray(raw[raw_pos : raw_pos + stride])
        raw_pos += stride

        if filter_type == 0:
            pass
        elif filter_type == 1:
            for i in range(bpp, stride):
                row[i] = (row[i] + row[i - bpp]) & 0xFF
        elif filter_type == 2:
            for i in range(stride):
                row[i] = (row[i] + prev_row[i]) & 0xFF
        elif filter_type == 3:
            for i in range(stride):
                left = row[i - bpp] if i >= bpp else 0
                up = prev_row[i]
                row[i] = (row[i] + ((left + up) >> 1)) & 0xFF
        elif filter_type == 4:
            for i in range(stride):
                left = row[i - bpp] if i >= bpp else 0
                up = prev_row[i]
                up_left = prev_row[i - bpp] if i >= bpp else 0
                row[i] = (row[i] + _paeth_predictor(left, up, up_left)) & 0xFF
        else:
            raise ValueError(f"unknown PNG filter type {filter_type}")

        if color_type == 6:
            rgba[out_pos : out_pos + width * 4] = row
            out_pos += width * 4
        elif color_type == 2:
            for x in range(width):
                base = x * 3
                rgba[out_pos] = row[base]
                rgba[out_pos + 1] = row[base + 1]
                rgba[out_pos + 2] = row[base + 2]
                rgba[out_pos + 3] = 255
                out_pos += 4
        elif color_type == 4:
            for x in range(width):
                base = x * 2
                gray = row[base]
                rgba[out_pos] = gray
                rgba[out_pos + 1] = gray
                rgba[out_pos + 2] = gray
                rgba[out_pos + 3] = row[base + 1]
                out_pos += 4
        elif color_type == 0:
            for x in range(width):
                gray = row[x]
                rgba[out_pos] = gray
                rgba[out_pos + 1] = gray
                rgba[out_pos + 2] = gray
                rgba[out_pos + 3] = 255
                out_pos += 4

        prev_row = row

    return width, height, bytes(rgba)


def encode_png_rgba(width: int, height: int, rgba: bytes) -> bytes:
    """Encode raw RGBA bytes into a valid 8-bit PNG (helper for tests and fixtures)."""
    if len(rgba) != width * height * 4:
        raise ValueError("RGBA buffer length does not match width * height * 4")

    def _chunk(chunk_type: bytes, payload: bytes) -> bytes:
        crc = zlib.crc32(chunk_type + payload) & 0xFFFFFFFF
        return struct.pack(">I", len(payload)) + chunk_type + payload + struct.pack(">I", crc)

    ihdr = struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0)
    stride = width * 4
    rows = bytearray()
    for y in range(height):
        rows.append(0)
        rows.extend(rgba[y * stride : (y + 1) * stride])
    idat = zlib.compress(bytes(rows), 6)
    return PNG_SIGNATURE + _chunk(b"IHDR", ihdr) + _chunk(b"IDAT", idat) + _chunk(b"IEND", b"")


def measure_rgba_metrics(
    width: int,
    height: int,
    rgba: bytes,
    *,
    min_distinct_colors: int = 2,
    min_non_bg_ratio: float = 0.005,
) -> dict[str, Any]:
    """Measure multi-color non-blank pixel statistics on an RGBA buffer."""
    total_pixels = width * height
    if total_pixels == 0 or len(rgba) != total_pixels * 4:
        raise ValueError("invalid RGBA buffer for dimensions")

    step = 11 if total_pixels >= 1000 else 1
    color_counts: Counter[tuple[int, int, int]] = Counter()
    sampled = 0
    for pixel_idx in range(0, total_pixels, step):
        base = pixel_idx * 4
        color_counts[(rgba[base], rgba[base + 1], rgba[base + 2])] += 1
        sampled += 1

    distinct_colors = len(color_counts)
    dominant_rgb = color_counts.most_common(1)[0][0]
    non_bg_count = sum(
        count
        for rgb, count in color_counts.items()
        if abs(rgb[0] - dominant_rgb[0]) > 4
        or abs(rgb[1] - dominant_rgb[1]) > 4
        or abs(rgb[2] - dominant_rgb[2]) > 4
    )
    non_bg_ratio = (non_bg_count / sampled) if sampled else 0.0
    non_blank = (
        distinct_colors >= min_distinct_colors and non_bg_ratio >= min_non_bg_ratio
    )
    return {
        "width": width,
        "height": height,
        "total_pixels": total_pixels,
        "distinct_colors": distinct_colors,
        "non_bg_ratio": round(non_bg_ratio, 6),
        "non_blank": non_blank,
    }


def compare_rgba_buffers(
    width: int,
    height: int,
    actual_rgba: bytes,
    ref_width: int,
    ref_height: int,
    ref_rgba: bytes,
    *,
    tolerance_channel: int = MAX_TOLERANCE_CHANNEL,
    tolerance_ratio: float = MAX_TOLERANCE_DIFF_RATIO,
) -> dict[str, Any]:
    """Compare two RGBA buffers against per-channel and differing-pixel-ratio bounds."""
    if (width, height) != (ref_width, ref_height):
        return {
            "total_pixels": width * height,
            "diff_pixels": width * height,
            "max_channel_diff": 255,
            "diff_ratio": 1.0,
            "tolerance_channel": tolerance_channel,
            "tolerance_ratio": tolerance_ratio,
            "within_tolerance": False,
            "errors": [
                f"dimension mismatch: actual={width}x{height}, reference={ref_width}x{ref_height}"
            ],
        }

    total_pixels = width * height
    if total_pixels == 0:
        return {
            "total_pixels": 0,
            "diff_pixels": 0,
            "max_channel_diff": 0,
            "diff_ratio": 0.0,
            "tolerance_channel": tolerance_channel,
            "tolerance_ratio": tolerance_ratio,
            "within_tolerance": False,
            "errors": ["empty image (0 pixels)"],
        }

    diff_pixels = 0
    max_channel_diff = 0
    for idx in range(0, total_pixels * 4, 4):
        d0 = abs(actual_rgba[idx] - ref_rgba[idx])
        d1 = abs(actual_rgba[idx + 1] - ref_rgba[idx + 1])
        d2 = abs(actual_rgba[idx + 2] - ref_rgba[idx + 2])
        d3 = abs(actual_rgba[idx + 3] - ref_rgba[idx + 3])
        pixel_max = max(d0, d1, d2, d3)
        if pixel_max > 0:
            diff_pixels += 1
            if pixel_max > max_channel_diff:
                max_channel_diff = pixel_max

    diff_ratio = diff_pixels / total_pixels
    errors: list[str] = []
    if max_channel_diff > tolerance_channel:
        errors.append(
            f"max_channel_diff {max_channel_diff} exceeds tolerance {tolerance_channel}"
        )
    if diff_ratio > tolerance_ratio:
        errors.append(
            f"diff_ratio {diff_ratio:.6f} ({diff_pixels}/{total_pixels}) exceeds tolerance {tolerance_ratio:.6f}"
        )

    return {
        "total_pixels": total_pixels,
        "diff_pixels": diff_pixels,
        "max_channel_diff": max_channel_diff,
        "diff_ratio": round(diff_ratio, 6),
        "tolerance_channel": tolerance_channel,
        "tolerance_ratio": tolerance_ratio,
        "within_tolerance": not errors,
        "errors": errors,
    }


def compare_png_metrics(
    actual_path: Path,
    reference_path: Path,
    *,
    tolerance_channel: int = MAX_TOLERANCE_CHANNEL,
    tolerance_ratio: float = MAX_TOLERANCE_DIFF_RATIO,
) -> dict[str, Any]:
    """Decode and compare two PNG files within channel and differing-pixel-ratio bounds."""
    w1, h1, rgba1 = decode_png_rgba(actual_path.read_bytes())
    w2, h2, rgba2 = decode_png_rgba(reference_path.read_bytes())
    return compare_rgba_buffers(
        w1,
        h1,
        rgba1,
        w2,
        h2,
        rgba2,
        tolerance_channel=tolerance_channel,
        tolerance_ratio=tolerance_ratio,
    )


def validate_manifest(
    manifest: Any,
    *,
    corpus_dir: Path | None = None,
) -> tuple[list[str], dict[str, Any]]:
    """Validate an eras compatibility manifest and return `(errors, summary)`."""
    errors: list[str] = []
    if not isinstance(manifest, dict):
        return (["manifest root must be a JSON object"], {})

    version = manifest.get("version")
    if not isinstance(version, str) or not VERSION_RE.fullmatch(version):
        errors.append("manifest version must match 'eras-vN'")

    pages = manifest.get("pages")
    if not isinstance(pages, list) or not pages:
        return (errors + ["manifest 'pages' must be a non-empty JSON array"], {})

    seen_ids: set[str] = set()
    duplicate_ids: list[str] = []
    era_counts: Counter[str] = Counter()
    mode_counts: Counter[str] = Counter()
    theme_counts: Counter[str] = Counter()
    dir_counts: Counter[str] = Counter()
    seen_scripts: set[str] = set()
    seen_features: set[str] = set()
    max_channel = 0
    max_diff_ratio = 0.0

    for index, page in enumerate(pages):
        label = f"pages[{index}]"
        if not isinstance(page, dict):
            errors.append(f"{label}: entry must be an object")
            continue

        page_id = page.get("id")
        if not isinstance(page_id, str) or not ID_RE.fullmatch(page_id):
            errors.append(f"{label}: id must be a non-empty snake_case slug")
        else:
            label = f"{label} ({page_id})"
            if page_id in seen_ids:
                duplicate_ids.append(page_id)
            seen_ids.add(page_id)

        era = page.get("era")
        if not isinstance(era, str) or era not in REQUIRED_ERAS:
            errors.append(f"{label}: unknown era {era!r} (expected one of {REQUIRED_ERAS})")
        else:
            era_counts[era] += 1

        year = page.get("year")
        if not _is_strict_int(year) or not (1996 <= year <= 2026):
            errors.append(f"{label}: year must be an int in 1996..=2026")
        elif isinstance(era, str) and era in ERA_YEAR_BOUNDS:
            lo, hi = ERA_YEAR_BOUNDS[era]
            if not (lo <= year <= hi):
                errors.append(f"{label}: year {year} outside era {era} ({lo}..={hi})")

        file_name = page.get("file")
        if not isinstance(file_name, str) or not file_name.strip().endswith(".html"):
            errors.append(f"{label}: 'file' must be a non-empty .html filename")
        elif corpus_dir is not None:
            file_path = corpus_dir / file_name
            if not file_path.is_file():
                errors.append(f"{label}: fixture file not found: {file_path}")

        title = page.get("title")
        if not isinstance(title, str) or not title.strip():
            errors.append(f"{label}: 'title' must be a non-empty string")

        mode = page.get("mode")
        if not isinstance(mode, str) or mode not in REQUIRED_MODES:
            errors.append(f"{label}: mode must be one of {sorted(REQUIRED_MODES)}")
        else:
            mode_counts[mode] += 1

        direction = page.get("dir")
        if not isinstance(direction, str) or direction not in VALID_DIRS:
            errors.append(f"{label}: dir must be 'ltr' or 'rtl'")
        else:
            dir_counts[direction] += 1

        theme = page.get("theme")
        if not isinstance(theme, str) or theme not in VALID_THEMES:
            errors.append(f"{label}: theme must be 'light' or 'dark'")
        else:
            theme_counts[theme] += 1

        scripts = page.get("scripts")
        if (
            not isinstance(scripts, list)
            or not scripts
            or not all(isinstance(s, str) and s.strip() for s in scripts)
        ):
            errors.append(f"{label}: 'scripts' must be a non-empty list of script names")
        else:
            for s in scripts:
                seen_scripts.add(s)

        features = page.get("features")
        if (
            not isinstance(features, list)
            or not features
            or not all(isinstance(f, str) and f.strip() for f in features)
        ):
            errors.append(f"{label}: 'features' must be a non-empty list of feature tags")
        else:
            for f in features:
                seen_features.add(f)

        viewport = page.get("viewport")
        if (
            not isinstance(viewport, list)
            or len(viewport) != 2
            or not all(_is_strict_int(dim) for dim in viewport)
            or not (320 <= viewport[0] <= 3840 and 240 <= viewport[1] <= 2160)
        ):
            errors.append(
                f"{label}: viewport must be [width, height] ints within 320..3840 x 240..2160"
            )

        tol_channel = page.get("tolerance_channel")
        if (
            not _is_strict_int(tol_channel)
            or not (0 <= tol_channel <= MAX_TOLERANCE_CHANNEL)
        ):
            errors.append(
                f"{label}: tolerance_channel must be an int in 0..={MAX_TOLERANCE_CHANNEL}"
            )
        else:
            max_channel = max(max_channel, tol_channel)

        tol_ratio = page.get("tolerance_diff_ratio")
        if (
            not _is_strict_number(tol_ratio)
            or not (0.0 <= float(tol_ratio) <= MAX_TOLERANCE_DIFF_RATIO)
        ):
            errors.append(
                f"{label}: tolerance_diff_ratio must be in 0.0..={MAX_TOLERANCE_DIFF_RATIO}"
            )
        else:
            max_diff_ratio = max(max_diff_ratio, float(tol_ratio))

        min_colors = page.get("min_distinct_colors")
        if not _is_strict_int(min_colors) or min_colors < MIN_DISTINCT_COLORS:
            errors.append(
                f"{label}: min_distinct_colors must be an int >= {MIN_DISTINCT_COLORS}"
            )

        min_non_bg = page.get("min_non_bg_ratio")
        if (
            not _is_strict_number(min_non_bg)
            or not (MIN_NON_BG_RATIO <= float(min_non_bg) <= 1.0)
        ):
            errors.append(
                f"{label}: min_non_bg_ratio must be in {MIN_NON_BG_RATIO}..=1.0"
            )

    if duplicate_ids:
        errors.append(f"duplicate page ids found: {sorted(set(duplicate_ids))}")

    for required_era in REQUIRED_ERAS:
        if era_counts[required_era] == 0:
            errors.append(f"missing required web era: {required_era}")

    if mode_counts["quirks"] == 0:
        errors.append("missing required quirks-mode coverage (mode='quirks')")
    if mode_counts["frameset"] == 0:
        errors.append("missing required legacy frameset coverage (mode='frameset')")
    if mode_counts["standards"] == 0:
        errors.append("missing required standards-mode coverage (mode='standards')")

    if dir_counts["rtl"] == 0:
        errors.append("missing required RTL coverage (at least one dir='rtl' page)")
    if dir_counts["ltr"] == 0:
        errors.append("missing required LTR coverage (at least one dir='ltr' page)")

    missing_scripts = sorted(REQUIRED_INTL_SCRIPTS - seen_scripts)
    if missing_scripts:
        errors.append(f"missing required international script coverage: {missing_scripts}")

    missing_features = sorted(REQUIRED_FEATURES - seen_features)
    if missing_features:
        errors.append(f"missing required compatibility feature coverage: {missing_features}")

    if theme_counts["light"] == 0 or theme_counts["dark"] == 0:
        errors.append("both 'light' and 'dark' themes must be represented")

    summary = {
        "version": version,
        "total_pages": len(pages),
        "unique_ids": len(seen_ids),
        "eras": {era: era_counts[era] for era in REQUIRED_ERAS},
        "modes": dict(sorted(mode_counts.items())),
        "themes": dict(sorted(theme_counts.items())),
        "directions": dict(sorted(dir_counts.items())),
        "scripts": sorted(seen_scripts),
        "feature_count": len(seen_features),
        "max_tolerance_channel": max_channel,
        "max_tolerance_diff_ratio": max_diff_ratio,
        "valid": not errors,
        "error_count": len(errors),
    }
    return errors, summary


def load_and_validate(
    path: Path = DEFAULT_MANIFEST,
    *,
    check_files: bool = True,
) -> tuple[list[str], dict[str, Any]]:
    """Read an eras manifest JSON from disk and validate it."""
    data = json.loads(path.read_text(encoding="utf-8"))
    corpus_dir = path.parent if check_files else None
    return validate_manifest(data, corpus_dir=corpus_dir)


def find_rustic_binary(explicit: Path | None = None) -> Path:
    """Locate the compiled `rustic` binary."""
    if explicit is not None:
        if explicit.is_file():
            return explicit
        raise FileNotFoundError(f"specified rustic binary does not exist: {explicit}")
    candidates = [
        ROOT / "target/debug/rustic",
        ROOT / "target/release/rustic",
        ROOT / "target/debug/rustic.exe",
        ROOT / "target/release/rustic.exe",
    ]
    for candidate in candidates:
        if candidate.is_file():
            return candidate
    found = shutil.which("rustic")
    if found:
        return Path(found)
    raise FileNotFoundError(
        "compiled `rustic` binary not found; build with `cargo build -p rustic-cli` or pass --rustic-bin"
    )


def verify_target(
    *,
    target: str,
    is_url: bool,
    rustic_bin: Path | None = None,
    viewport: str = "1280x720",
    output_png: Path | None = None,
    reference_png: Path | None = None,
    tolerance_channel: int = MAX_TOLERANCE_CHANNEL,
    tolerance_ratio: float = MAX_TOLERANCE_DIFF_RATIO,
    min_distinct_colors: int = 2,
    min_non_bg_ratio: float = 0.005,
    run_scripts: bool = False,
    allow_origins: list[str] | None = None,
) -> tuple[bool, dict[str, Any]]:
    """Render an arbitrary URL or local HTML file with `rustic render` and verify output."""
    errors: list[str] = []
    if not is_url:
        html_path = Path(target)
        if not html_path.is_file():
            return (
                False,
                {
                    "target": target,
                    "mode": "html",
                    "ok": False,
                    "errors": [f"HTML file not found: {html_path}"],
                },
            )
    elif not (target.startswith("http://") or target.startswith("https://")):
        return (
            False,
            {
                "target": target,
                "mode": "url",
                "ok": False,
                "errors": [f"URL must start with http:// or https://: {target}"],
            },
        )

    binary = find_rustic_binary(rustic_bin)
    tmp_dir: tempfile.TemporaryDirectory[str] | None = None
    if output_png is None:
        tmp_dir = tempfile.TemporaryDirectory(prefix="rustic-any-website-")
        actual_png = Path(tmp_dir.name) / "render.png"
    else:
        actual_png = output_png
        actual_png.parent.mkdir(parents=True, exist_ok=True)

    try:
        cmd = [
            str(binary),
            "render",
            "--viewport",
            viewport,
            "--output",
            str(actual_png),
        ]
        if run_scripts:
            cmd.append("--run-scripts")
        if is_url:
            if allow_origins:
                for grant in allow_origins:
                    cmd.extend(["--allow-origin", grant])
            else:
                cmd.append("--allow-remote")
        cmd.append(target)

        proc = subprocess.run(cmd, capture_output=True, text=True, check=False)
        stderr_text = proc.stderr.strip()
        if proc.returncode != 0:
            errors.append(
                f"rustic render exited with code {proc.returncode}: {stderr_text}"
            )
        if "ERR_" in stderr_text or "broke the IPC" in stderr_text:
            errors.append(f"renderer error reported on stderr: {stderr_text}")

        metrics: dict[str, Any] | None = None
        comparison: dict[str, Any] | None = None

        if not errors:
            if not actual_png.is_file():
                errors.append(f"render output PNG was not created: {actual_png}")
            else:
                width, height, rgba = decode_png_rgba(actual_png.read_bytes())
                metrics = measure_rgba_metrics(
                    width,
                    height,
                    rgba,
                    min_distinct_colors=min_distinct_colors,
                    min_non_bg_ratio=min_non_bg_ratio,
                )
                if not metrics["non_blank"]:
                    errors.append(
                        f"rendered PNG appears blank: distinct_colors={metrics['distinct_colors']} "
                        f"(min {min_distinct_colors}), non_bg_ratio={metrics['non_bg_ratio']} "
                        f"(min {min_non_bg_ratio})"
                    )
                if reference_png is not None:
                    if not reference_png.is_file():
                        errors.append(f"reference PNG not found: {reference_png}")
                    else:
                        comparison = compare_png_metrics(
                            actual_png,
                            reference_png,
                            tolerance_channel=tolerance_channel,
                            tolerance_ratio=tolerance_ratio,
                        )
                        if not comparison["within_tolerance"]:
                            errors.extend(comparison["errors"])

        report = {
            "target": target,
            "mode": "url" if is_url else "html",
            "binary": str(binary),
            "viewport": viewport,
            "exit_code": proc.returncode,
            "output_png": str(actual_png) if output_png is not None else None,
            "metrics": metrics,
            "comparison": comparison,
            "ok": not errors,
            "errors": errors,
        }
        return (not errors, report)
    finally:
        if tmp_dir is not None:
            tmp_dir.cleanup()


def format_manifest_summary(summary: dict[str, Any]) -> str:
    """Format a concise human-readable summary of the 1996-2026 era corpus."""
    eras = ", ".join(f"{k}={v}" for k, v in summary.get("eras", {}).items())
    modes = ", ".join(f"{k}={v}" for k, v in summary.get("modes", {}).items())
    themes = ", ".join(f"{k}={v}" for k, v in summary.get("themes", {}).items())
    dirs = ", ".join(f"{k}={v}" for k, v in summary.get("directions", {}).items())
    scripts = ", ".join(summary.get("scripts", []))
    status = "PASS" if summary.get("valid") else "FAIL"
    lines = [
        f"Any-Website Era Gate ({summary.get('version', 'unknown')}): {status}",
        f"Pages: {summary.get('total_pages', 0)} (unique ids: {summary.get('unique_ids', 0)})",
        f"Eras (1996-2026): {eras}",
        f"Modes: {modes} | Themes: {themes} | Directions: {dirs}",
        f"Scripts ({len(summary.get('scripts', []))}): {scripts}",
        f"Max tolerances: channel<={summary.get('max_tolerance_channel', 0)}, "
        f"diff_ratio<={summary.get('max_tolerance_diff_ratio', 0.0)}",
    ]
    return "\n".join(lines) + "\n"


def format_verify_summary(report: dict[str, Any]) -> str:
    """Format a concise human-readable summary of an arbitrary URL/HTML render check."""
    status = "PASS" if report.get("ok") else "FAIL"
    lines = [
        f"Any-Website Verify ({report.get('mode', 'unknown')}): {status}",
        f"Target: {report.get('target')}",
        f"Exit code: {report.get('exit_code')}",
    ]
    metrics = report.get("metrics")
    if isinstance(metrics, dict):
        lines.append(
            f"Rendered PNG: {metrics['width']}x{metrics['height']} "
            f"(distinct_colors={metrics['distinct_colors']}, "
            f"non_bg_ratio={metrics['non_bg_ratio']})"
        )
    comparison = report.get("comparison")
    if isinstance(comparison, dict):
        lines.append(
            f"Reference diff: max_channel={comparison['max_channel_diff']} "
            f"(tol {comparison['tolerance_channel']}), "
            f"diff_ratio={comparison['diff_ratio']} "
            f"(tol {comparison['tolerance_ratio']})"
        )
    return "\n".join(lines) + "\n"


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "--manifest",
        type=Path,
        default=DEFAULT_MANIFEST,
        help="path to tests/corpus/eras/manifest.json",
    )
    parser.add_argument(
        "--check",
        action="store_true",
        help="validate the era corpus manifest and exit non-zero on error",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        dest="emit_json",
        help="print machine-readable JSON output",
    )
    parser.add_argument(
        "--summary",
        action="store_true",
        help="print human-readable summary",
    )
    parser.add_argument(
        "--url",
        type=str,
        default=None,
        help="arbitrary http(s) URL to render and verify with rustic render",
    )
    parser.add_argument(
        "--html",
        type=Path,
        default=None,
        help="arbitrary local HTML file to render and verify with rustic render",
    )
    parser.add_argument(
        "--rustic-bin",
        type=Path,
        default=None,
        help="path to compiled rustic binary (auto-detected if omitted)",
    )
    parser.add_argument(
        "--viewport",
        type=str,
        default="1280x720",
        help="viewport size WxH for --url/--html rendering (default 1280x720)",
    )
    parser.add_argument(
        "--output",
        type=Path,
        default=None,
        help="save rendered PNG to this path in --url/--html mode",
    )
    parser.add_argument(
        "--reference",
        type=Path,
        default=None,
        help="optional reference PNG to compare against in --url/--html mode",
    )
    parser.add_argument(
        "--tolerance-channel",
        type=int,
        default=MAX_TOLERANCE_CHANNEL,
        help=f"maximum allowed per-channel diff (default {MAX_TOLERANCE_CHANNEL})",
    )
    parser.add_argument(
        "--tolerance-ratio",
        type=float,
        default=MAX_TOLERANCE_DIFF_RATIO,
        help=f"maximum allowed differing pixel ratio (default {MAX_TOLERANCE_DIFF_RATIO})",
    )
    parser.add_argument(
        "--run-scripts",
        action="store_true",
        help="pass --run-scripts to rustic render in --url/--html mode",
    )
    parser.add_argument(
        "--allow-origin",
        action="append",
        default=[],
        help="repeatable --allow-origin grant for --url mode",
    )
    args = parser.parse_args(argv)

    if args.url is not None and args.html is not None:
        print("any_website_gate: pass only one of --url or --html", file=sys.stderr)
        return 2

    if args.url is not None or args.html is not None:
        target = args.url if args.url is not None else str(args.html)
        try:
            ok, report = verify_target(
                target=target,
                is_url=args.url is not None,
                rustic_bin=args.rustic_bin,
                viewport=args.viewport,
                output_png=args.output,
                reference_png=args.reference,
                tolerance_channel=args.tolerance_channel,
                tolerance_ratio=args.tolerance_ratio,
                run_scripts=args.run_scripts,
                allow_origins=args.allow_origin,
            )
        except (OSError, ValueError) as exc:
            print(f"any_website_gate: verification failed: {exc}", file=sys.stderr)
            return 1

        if args.emit_json:
            sys.stdout.write(json.dumps(report, indent=2, sort_keys=True) + "\n")
        else:
            sys.stdout.write(format_verify_summary(report))
        if not ok:
            for err in report.get("errors", []):
                print(f"ERROR: {err}", file=sys.stderr)
            return 1
        return 0

    try:
        errors, summary = load_and_validate(args.manifest)
    except (OSError, json.JSONDecodeError) as exc:
        print(f"any_website_gate: failed to read {args.manifest}: {exc}", file=sys.stderr)
        return 1

    if args.emit_json:
        payload = {"summary": summary, "errors": errors}
        sys.stdout.write(json.dumps(payload, indent=2, sort_keys=True) + "\n")
    elif args.summary or not args.check:
        sys.stdout.write(format_manifest_summary(summary))

    if errors:
        for err in errors:
            print(f"ERROR: {err}", file=sys.stderr)
        return 1

    if args.check and not args.emit_json and not args.summary:
        sys.stdout.write(
            f"any_website_gate: OK ({summary['total_pages']} era pages validated)\n"
        )
    return 0


if __name__ == "__main__":
    sys.exit(main())
