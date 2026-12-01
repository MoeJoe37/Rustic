#!/usr/bin/env python3
"""Replay Rustic's versioned site corpus and triage changes (M9 site compatibility).

tests/corpus/manifest.json lists every page with its scope. Headless pages
run through `rustic dump-dom --run-scripts` with their inputs; a page passes
when its self-checks turned `#status` green (class `pass`). Each page's
`rustic dump-layout` output is hashed so a layout change on a passing page
is caught too. tests/corpus/expectations.json records the reviewed outcome
and layout digest of each headless page; window pages run in the desktop
window test (crates/rustic-cli/tests/view.rs) and are only counted here.

Triage classes, worst first: `regression` (an expected pass that now fails,
errors or times out), `changed` (same outcome, different layout digest),
`improvement` (an expected failure that now passes) and `unchanged`.
Regressions and changes fail the run until reviewed with --record.
"""

import argparse
from collections import Counter
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
CORPUS = ROOT / "tests/corpus"
MANIFEST = CORPUS / "manifest.json"
EXPECTATIONS = CORPUS / "expectations.json"
OUTCOMES = ("pass", "fail", "error", "timeout")
SCOPES = ("headless", "window")
KINDS = ("static", "dynamic")
TIMEOUT = 120
STATUS = re.compile(
    r'local="id" value="status"\n(\s+attribute namespace=null prefix=null local="class" value="([^"]*)")?'
)


def load_manifest(path: Path = MANIFEST) -> dict:
    """Read and validate the manifest: a version, unique sorted ids, known values."""
    manifest = json.loads(path.read_text(encoding="utf-8"))
    if not re.fullmatch(r"sites-v[0-9]+", manifest.get("version", "")):
        raise ValueError("the manifest needs a version sites-vN")
    sites = manifest.get("sites", [])
    ids = [site.get("id") for site in sites]
    if not sites or ids != sorted(set(ids)):
        raise ValueError("site ids must be unique and sorted")
    for site in sites:
        if site.get("kind") not in KINDS or site.get("scope") not in SCOPES:
            raise ValueError(f"{site.get('id')}: unknown kind or scope")
        if not site.get("pattern") or not isinstance(site.get("args"), list):
            raise ValueError(f"{site['id']}: a pattern and an argument list are required")
        if not (path.parent / f"{site['id']}.html").is_file():
            raise ValueError(f"{site['id']}: page is missing")
    return manifest


def status_outcome(dump: str) -> str:
    """`pass` when the dumped DOM's #status element has class `pass`."""
    match = STATUS.search(dump)
    return "pass" if match and match.group(2) and "pass" in match.group(2).split() else "fail"


def run_site(rustic: Path, site: dict) -> dict:
    """Run one headless page: its outcome and layout digest."""
    page = CORPUS / f"{site['id']}.html"
    try:
        dom = subprocess.run(
            [str(rustic), "dump-dom", "--run-scripts", *site["args"], "--", str(page)],
            capture_output=True, timeout=TIMEOUT, check=False,
        )
        layout = subprocess.run(
            [str(rustic), "dump-layout", "--run-scripts", *site["args"], "--", str(page)],
            capture_output=True, timeout=TIMEOUT, check=False,
        )
    except subprocess.TimeoutExpired:
        return {"outcome": "timeout", "layout": None}
    if dom.returncode != 0 or layout.returncode != 0:
        return {"outcome": "error", "layout": None,
                "detail": (dom.stderr or layout.stderr).decode("utf-8", "replace").strip()[:500]}
    text = dom.stdout.decode("utf-8", "replace")
    failures = re.findall(r"corpus check failed: [^\"\n]*", text)
    result = {
        "outcome": status_outcome(text),
        "layout": hashlib.sha256(layout.stdout).hexdigest(),
    }
    if failures:
        result["detail"] = "; ".join(failures)[:500]
    return result


def triage(expected: dict | None, actual: dict) -> str:
    """Classify one page's result against its reviewed expectation."""
    if expected is None:
        return "new"
    if expected["outcome"] == "pass" and actual["outcome"] != "pass":
        return "regression"
    if expected["outcome"] != "pass" and actual["outcome"] == "pass":
        return "improvement"
    if expected["outcome"] != actual["outcome"] or expected.get("layout") != actual.get("layout"):
        return "changed"
    return "unchanged"


def report(manifest: dict, results: dict, classes: dict) -> str:
    """A Markdown triage report with explicit denominators."""
    sites = manifest["sites"]
    headless = [s for s in sites if s["scope"] == "headless"]
    outcomes = Counter(results[s["id"]]["outcome"] for s in headless)
    counts = Counter(classes.values())
    lines = [
        f"# Site corpus {manifest['version']}",
        "",
        f"{len(sites)} pages: {len(headless)} headless, {len(sites) - len(headless)} in the "
        "desktop window test.",
        f"Headless outcomes: " + ", ".join(f"{outcomes[o]} {o}" for o in OUTCOMES) + ".",
        "Triage: " + ", ".join(f"{counts[c]} {c}" for c in
                               ("regression", "changed", "new", "improvement", "unchanged")) + ".",
        "",
        "| Page | Kind | Pattern | Outcome | Triage |",
        "| --- | --- | --- | --- | --- |",
    ]
    for site in sites:
        if site["scope"] == "window":
            lines.append(f"| {site['id']} | {site['kind']} | {site['pattern']} | window test | - |")
            continue
        result = results[site["id"]]
        detail = f" ({result['detail']})" if result.get("detail") else ""
        lines.append(f"| {site['id']} | {site['kind']} | {site['pattern']} | "
                     f"{result['outcome']}{detail} | {classes[site['id']]} |")
    return "\n".join(lines) + "\n"


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--rustic", type=Path, default=ROOT / "target/debug/rustic",
                        help="path to the built CLI executable")
    parser.add_argument("--record", action="store_true",
                        help="replace the expectations with this run, after review")
    parser.add_argument("--report", type=Path, help="also write the Markdown report here")
    args = parser.parse_args()
    manifest = load_manifest()
    expectations = json.loads(EXPECTATIONS.read_text(encoding="utf-8")) if EXPECTATIONS.exists() else {}
    if expectations and expectations.get("version") != manifest["version"]:
        raise SystemExit("expectations.json is for another corpus version; record it again")
    results, classes = {}, {}
    for site in manifest["sites"]:
        if site["scope"] != "headless":
            continue
        results[site["id"]] = run_site(args.rustic, site)
        classes[site["id"]] = triage(expectations.get("sites", {}).get(site["id"]),
                                     results[site["id"]])
    text = report(manifest, results, classes)
    sys.stdout.write(text)
    if args.report:
        args.report.write_text(text, encoding="utf-8")
    if args.record:
        recorded = {
            "version": manifest["version"],
            "sites": {k: {"outcome": v["outcome"], "layout": v["layout"]} for k, v in results.items()},
        }
        EXPECTATIONS.write_text(json.dumps(recorded, indent=2, sort_keys=True) + "\n", encoding="utf-8")
        return 0
    bad = [k for k, c in classes.items() if c in ("regression", "changed", "new")]
    stale = sorted(set(expectations.get("sites", {})) - set(results))
    if stale:
        print(f"expectations list pages the corpus no longer runs: {', '.join(stale)}")
    return 1 if bad or stale else 0


if __name__ == "__main__":
    sys.exit(main())
