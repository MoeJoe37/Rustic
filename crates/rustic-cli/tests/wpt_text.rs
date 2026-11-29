//! css-text and css-fonts reftest WPT comparison (`text.conformance`, M9).
//!
//! `tools/import_wpt_text_reftests.py` copies the pinned web-platform-tests
//! reftests under `css/css-text` and `css/css-fonts` that have no script,
//! with their references, stylesheets and fonts, into
//! `fixtures/wpt-text/files` (flattened, references rewritten). Each test
//! runs through `rustic reftest` at the WPT viewport (800×600) with the
//! bundled test fonts as the installed fonts. `expected_failures.txt` lists
//! the failing tests with a reason; the test fails when a listed test passes
//! or an unlisted one fails, so the list cannot go stale.
//!
//! `RUSTIC_WPT_TEXT_RECORD=<file>` writes every outcome (`PASS`/`FAIL`,
//! path, first failure line) to that file for triage.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

const TESTS: &str = include_str!("fixtures/wpt-text/tests.txt");
const EXPECTED_FAILURES: &str = include_str!("fixtures/wpt-text/expected_failures.txt");

/// Run one test; `Err` with the first failure line.
fn run(directory: &Path, name: &str) -> Result<(), String> {
    let output = Command::new(env!("CARGO_BIN_EXE_rustic"))
        .env_remove("RUSTIC_SANDBOX")
        .args(["reftest", "--single-process", "--viewport", "800x600"])
        .arg(directory.join(name))
        .output()
        .map_err(|e| format!("could not run rustic: {e}"))?;
    if output.status.success() {
        return Ok(());
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let line = stdout
        .lines()
        .chain(stderr.lines())
        .find(|l| l.starts_with("FAIL ") || l.starts_with("rustic"))
        .unwrap_or("failed without a report");
    Err(line.to_owned())
}

#[test]
fn css_text_and_fonts_reftests_match_the_reviewed_expectations() {
    let directory: PathBuf =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/wpt-text/files");
    let tests: Vec<&str> = TESTS.lines().filter(|l| !l.is_empty()).collect();
    assert!(tests.len() > 1000, "the import is missing tests");
    let mut listed = BTreeMap::new();
    for line in EXPECTED_FAILURES.lines() {
        if line.starts_with('#') || line.trim().is_empty() {
            continue;
        }
        let (path, reason) = line.split_once('\t').expect("path<TAB>reason");
        assert!(listed.insert(path, reason).is_none(), "duplicate {path}");
    }
    let results = Mutex::new(vec![None; tests.len()]);
    let next = AtomicUsize::new(0);
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get().min(16));
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(name) = tests.get(i) else { break };
                    let result = run(&directory, name);
                    results.lock().unwrap()[i] = Some(result);
                }
            });
        }
    });
    let results = results.into_inner().unwrap();
    let mut record = String::new();
    let mut unexpected = Vec::new();
    let mut passed = 0;
    for (name, result) in tests.iter().zip(&results) {
        let result = result.as_ref().expect("every test ran");
        match result {
            Ok(()) => record.push_str(&format!("PASS\t{name}\n")),
            Err(e) => record.push_str(&format!("FAIL\t{name}\t{e}\n")),
        }
        match (result, listed.remove(name)) {
            (Ok(()), None) => passed += 1,
            (Err(_), Some(_)) => {}
            (Ok(()), Some(reason)) => {
                unexpected.push(format!("{name} now passes (listed: {reason})"));
            }
            (Err(e), None) => unexpected.push(format!("{name}\t{e}")),
        }
    }
    for path in listed.keys() {
        unexpected.push(format!("{path} is listed but not imported"));
    }
    if let Some(file) = std::env::var_os("RUSTIC_WPT_TEXT_RECORD") {
        std::fs::write(file, record).expect("write the record");
    }
    eprintln!(
        "css-text/css-fonts WPT: {passed} of {} reftests pass",
        tests.len()
    );
    assert!(unexpected.is_empty(), "{}", unexpected.join("\n"));
}
