#!/usr/bin/env python3
"""PERF-13 performance-leadership gate (catalog `perf.gate`).

Applies the M12 rules of docs/ROADMAP.md §15 and docs/PERFORMANCE.md
("Ratchet") to measured cross-engine results and reports, per reference
device and metric, whether Rustic leads. It does not measure anything: the
input is the JSON that browser-hosted runs on the reference devices produce
(see `docs/PERFORMANCE.md`, "Leadership gate input"). A metric, engine or
device that was not measured fails the gate, it is never assumed to pass.

    python3 tools/leadership_gate.py results.json [--exceptions exceptions.json]
        [--output gate.md]

Exit status 0 only when every rule passes on every required device.
"""

import argparse
import json
import math
from pathlib import Path
import sys

# Desktop reference classes that the M12 gate requires (mobile classes are
# M14's, ADR 0067).
REQUIRED_DEVICES = (
    "windows-x64",
    "windows-arm64",
    "macos-arm64",
    "macos-x64",
    "linux-x64",
    "linux-aarch64",
)

# The three competitors. "webkit" is Safari, or WebKitGTK/WPE where Safari
# does not run; it may be recorded as not compared only where neither runs.
ENGINES = ("chrome", "firefox", "webkit")
WEBKIT_OPTIONAL_ON = ("windows-x64", "windows-arm64")

# metric -> (direction, rule). "higher" metrics are scores; the rest are
# times, sizes or energy where lower is better.
#   lead10: Rustic at most 0.90 of the best engine, intervals not overlapping.
#   no_worse: Rustic no worse than the best engine (aggregated in `lead10_group`).
METRICS = {
    "speedometer3": ("higher", "lead10"),
    "jetstream2": ("higher", "lead10"),
    "motionmark1.3": ("higher", "lead10"),
    "page_load": ("lower", "lead10"),
    "interaction_p95": ("lower", "no_worse"),
    "scroll_dropped_frames": ("lower", "no_worse"),
    "memory_peak": ("lower", "lead10"),
    "memory_resident": ("lower", "lead10"),
    "energy": ("lower", "lead10"),
}
RESPONSIVENESS = ("interaction_p95", "scroll_dropped_frames")
LEAD = 0.90
SUBTEST_SLACK = 1.05


def ratio(direction: str, rustic: float, best: float) -> float:
    """Rustic relative to the best engine; below 1.0 means Rustic is better."""
    if rustic <= 0 or best <= 0:
        return math.inf
    return best / rustic if direction == "higher" else rustic / best


def best_engine(direction: str, engines: dict) -> tuple[str, dict] | None:
    measured = [(name, cell) for name, cell in engines.items() if name != "rustic" and "median" in cell]
    if not measured:
        return None
    pick = max if direction == "higher" else min
    return pick(measured, key=lambda item: item[1]["median"])


def intervals_separate(direction: str, rustic: dict, best: dict) -> bool:
    """True when Rustic's 95% interval lies entirely on the better side."""
    if direction == "higher":
        return rustic["low"] > best["high"]
    return rustic["high"] < best["low"]


def check_cell(cell: dict, where: str, failures: list[str]) -> bool:
    if "median" not in cell:
        failures.append(f"{where}: not measured ({cell.get('status', 'missing')})")
        return False
    for key in ("low", "high"):
        if key not in cell:
            failures.append(f"{where}: no 95% interval")
            return False
    if not cell["low"] <= cell["median"] <= cell["high"]:
        failures.append(f"{where}: interval does not contain the median")
        return False
    return True


def evaluate_device(label: str, device: dict, exceptions: set[tuple[str, str, str]]) -> tuple[list[dict], list[str]]:
    rows: list[dict] = []
    failures: list[str] = []
    if device.get("settings") != "default":
        failures.append(f"{label}: results must use default compatibility, privacy and security settings")
    metrics = device.get("metrics", {})
    responsiveness = []
    for metric, (direction, rule) in METRICS.items():
        where = f"{label}/{metric}"
        data = metrics.get(metric)
        if data is None:
            failures.append(f"{where}: not measured")
            rows.append({"device": label, "metric": metric, "ratio": None, "pass": False})
            continue
        engines = data.get("engines", {})
        ok = check_cell(engines.get("rustic", {}), f"{where}/rustic", failures)
        for engine in ENGINES:
            cell = engines.get(engine)
            if cell is None and engine == "webkit" and label in WEBKIT_OPTIONAL_ON:
                continue
            ok &= check_cell(cell or {}, f"{where}/{engine}", failures)
        if not ok:
            rows.append({"device": label, "metric": metric, "ratio": None, "pass": False})
            continue
        best_name, best = best_engine(direction, engines)
        r = ratio(direction, engines["rustic"]["median"], best["median"])
        separate = intervals_separate(direction, engines["rustic"], best)
        if rule == "lead10":
            passed = r <= LEAD and separate
            if not passed:
                failures.append(f"{where}: Rustic ÷ best ({best_name}) = {r:.3f}, needs ≤ {LEAD} with separate 95% intervals"
                                + ("" if separate else " (intervals overlap)"))
        else:
            passed = r <= 1.0
            responsiveness.append(r)
            if not passed:
                failures.append(f"{where}: worse than the best engine ({best_name}), ratio {r:.3f}")
        for name, sub in sorted(data.get("subtests", {}).items()):
            sub_best = best_engine(direction, sub)
            if "median" not in sub.get("rustic", {}) or sub_best is None:
                failures.append(f"{where}/{name}: subtest not measured")
                passed = False
                continue
            sr = ratio(direction, sub["rustic"]["median"], sub_best[1]["median"])
            if sr > SUBTEST_SLACK and (label, metric, name) not in exceptions:
                failures.append(f"{where}/{name}: subtest {sr:.3f} of the best engine without a reviewed, published exception")
                passed = False
        rows.append({"device": label, "metric": metric, "ratio": r, "best": best_name, "pass": passed})
    if len(responsiveness) == len(RESPONSIVENESS):
        aggregate = math.prod(responsiveness) ** (1 / len(responsiveness))
        if aggregate > LEAD:
            failures.append(f"{label}/responsiveness: aggregate ratio {aggregate:.3f}, needs ≤ {LEAD}")
    return rows, failures


def load_exceptions(path: Path | None) -> set[tuple[str, str, str]]:
    """Reviewed, published subtest exceptions; unreviewed entries do not count."""
    if path is None:
        return set()
    accepted = set()
    for entry in json.loads(path.read_text(encoding="utf-8")):
        if entry.get("reviewed") is True and str(entry.get("published", "")).startswith("https://"):
            accepted.add((entry["device"], entry["metric"], entry["subtest"]))
    return accepted


def evaluate(results: dict, exceptions: set[tuple[str, str, str]]) -> tuple[list[dict], list[str]]:
    rows: list[dict] = []
    failures: list[str] = []
    devices = results.get("devices", {})
    for label in REQUIRED_DEVICES:
        if label not in devices:
            failures.append(f"{label}: reference device not measured")
            continue
        device_rows, device_failures = evaluate_device(label, devices[label], exceptions)
        rows += device_rows
        failures += device_failures
    return rows, failures


def render(rows: list[dict], failures: list[str]) -> str:
    lines = ["# M12 performance-leadership gate", "",
             f"**Result: {'PASS' if not failures else 'FAIL'}** "
             f"({len(failures)} failing check{'s' if len(failures) != 1 else ''}).", ""]
    if rows:
        lines += ["| Device | Metric | Rustic ÷ best | Best engine | Pass |", "| --- | --- | --- | --- | --- |"]
        for row in rows:
            value = "not measured" if row["ratio"] is None else f"{row['ratio']:.3f}"
            lines.append(f"| {row['device']} | {row['metric']} | {value} | {row.get('best', '—')} | "
                         f"{'yes' if row['pass'] else 'no'} |")
        lines.append("")
    if failures:
        lines += ["Failing checks:", ""] + [f"- {failure}" for failure in failures] + [""]
    return "\n".join(lines)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("results", type=Path)
    parser.add_argument("--exceptions", type=Path)
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    rows, failures = evaluate(json.loads(args.results.read_text(encoding="utf-8")), load_exceptions(args.exceptions))
    text = render(rows, failures)
    if args.output:
        args.output.write_text(text, encoding="utf-8")
    else:
        sys.stdout.write(text)
    return 0 if not failures else 1


if __name__ == "__main__":
    sys.exit(main())
