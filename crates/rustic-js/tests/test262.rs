//! Test262 gates: the parse phase (JS-01) and execution (JS-07). The suite is not vendored: point
//! `RUSTIC_TEST262_DIR` at a checkout of the revision pinned in
//! `fixtures/test262_expected_failures.txt` and run
//! `cargo test --release -p rustic-js --test test262 -- --ignored`.
//! Every file outside the expected failures must pass, and every expected
//! failure must still fail, so the list never goes stale.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use rustic_js::ParseLimits;
use rustic_js::test262::{
    Harness, RunLimits, Verdict, execute, execute_module_tree, execute_tree, metadata, run_tree,
};

const EXPECTED: &str = include_str!("fixtures/test262_expected_failures.txt");
/// The `test/language` files that pass when executed, without that prefix.
const PASSING: &str = include_str!("fixtures/test262_language_passing.txt");
/// The `test/built-ins` files of [`BUILT_IN_DIRS`] that pass, without
/// that prefix.
const BUILT_INS_PASSING: &str = include_str!("fixtures/test262_built_ins_passing.txt");

const MODULE_VERDICTS: &str = include_str!("fixtures/test262_modules.txt");
const INTL_PASSING: &str = include_str!("fixtures/test262_intl_passing.txt");
const EXCEPTIONS: &str = include_str!("fixtures/test262_exceptions.txt");

fn pinned_revision() -> &'static str {
    EXPECTED
        .lines()
        .find_map(|line| line.strip_prefix("# Revision: "))
        .and_then(|rest| rest.split_whitespace().next())
        .expect("expected failures name a revision")
}

#[test]
fn expected_failures_are_sorted_and_unique() {
    let paths: Vec<&str> = EXPECTED.lines().filter(|l| !l.starts_with('#')).collect();
    assert!(paths.windows(2).all(|w| w[0] < w[1]));
    assert!(paths.iter().all(|p| p.starts_with("test/language/")));
    assert_eq!(pinned_revision().len(), 40);
}

#[test]
#[ignore = "needs a Test262 checkout in RUSTIC_TEST262_DIR"]
fn test262_parse_phase_matches_expected_failures() {
    let root = PathBuf::from(
        std::env::var("RUSTIC_TEST262_DIR").expect("RUSTIC_TEST262_DIR names a Test262 checkout"),
    );
    // A detached checkout names its commit; a branch checkout is trusted.
    if let Ok(head) = std::fs::read_to_string(root.join(".git/HEAD")) {
        let head = head.trim();
        if !head.starts_with("ref:") {
            assert_eq!(
                head,
                pinned_revision(),
                "checkout is not at the pinned revision"
            );
        }
    }
    let report = run_tree(&root, &ParseLimits::default()).expect("Test262 tree is readable");
    let expected: BTreeSet<&str> = EXPECTED.lines().filter(|l| !l.starts_with('#')).collect();
    let actual: BTreeSet<&str> = report.failures.iter().map(|(p, _)| p.as_str()).collect();
    let new: Vec<String> = report
        .failures
        .iter()
        .filter(|(path, _)| !expected.contains(path.as_str()))
        .map(|(path, reason)| format!("{path}: {reason}"))
        .collect();
    let fixed: Vec<&&str> = expected.difference(&actual).collect();
    assert!(new.is_empty(), "new failures:\n{}", new.join("\n"));
    assert!(
        fixed.is_empty(),
        "now passing, remove from the list: {fixed:?}"
    );
    assert!(
        report.passed > 22_000,
        "only {} files passed",
        report.passed
    );
}

#[test]
fn passing_lists_are_sorted_and_name_the_same_revision() {
    for list in [PASSING, BUILT_INS_PASSING] {
        let paths: Vec<&str> = list.lines().filter(|l| !l.starts_with('#')).collect();
        assert!(paths.windows(2).all(|w| w[0] < w[1]));
        assert!(paths.iter().all(|p| p.ends_with(".js")));
        let revision = list
            .lines()
            .find_map(|line| line.strip_prefix("# Revision: "))
            .and_then(|rest| rest.split_whitespace().next());
        assert_eq!(revision, Some(pinned_revision()));
    }
}

#[test]
fn module_verdicts_are_sorted_unique_and_pinned() {
    let revision = MODULE_VERDICTS
        .lines()
        .find_map(|line| line.strip_prefix("# Revision: "))
        .and_then(|rest| rest.split_whitespace().next());
    assert_eq!(revision, Some(pinned_revision()));
    let entries: Vec<_> = module_expectations().collect();
    assert!(entries.windows(2).all(|pair| pair[0].0 < pair[1].0));
    assert!(entries.iter().all(
        |(path, verdict)| path.ends_with(".js") && matches!(*verdict, "pass" | "fail" | "skip")
    ));
}

fn module_expectations() -> impl Iterator<Item = (&'static str, &'static str)> {
    MODULE_VERDICTS
        .lines()
        .filter(|line| !line.starts_with('#'))
        .map(|line| line.split_once('\t').expect("path and verdict"))
}

const VALID_EXCEPTION_CATEGORIES: &[&str] = &[
    "class-private-nonextensible",
    "direct-eval-class-context",
    "fn-name-inference",
    "function-toString-source",
    "heap-budget-64m-gate",
    "intl-calendars-and-zones",
    "intl-collation-tailoring",
    "language-edge-semantics",
    "proper-tail-calls",
    "stage3-immutable-arraybuffer",
    "stage3-iterator-helpers",
    "stage3-temporal",
    "step-budget-400m-gate",
];

fn exception_entries()
-> impl Iterator<Item = (&'static str, &'static str, &'static str, &'static str)> {
    EXCEPTIONS
        .lines()
        .filter(|line| !line.starts_with('#') && !line.trim().is_empty())
        .map(|line| {
            let mut cols = line.split('\t');
            let path = cols.next().expect("exception path");
            let category = cols.next().expect("exception category");
            let tracking = cols.next().expect("exception tracking");
            let justification = cols.next().expect("exception justification");
            assert!(cols.next().is_none(), "unexpected extra column in {line}");
            (path, category, tracking, justification)
        })
}

#[test]
fn test262_exceptions_manifest_is_valid_and_disjoint_from_passing_lists() {
    let revision = EXCEPTIONS
        .lines()
        .find_map(|line| line.strip_prefix("# Revision: "))
        .and_then(|rest| rest.split_whitespace().next());
    assert_eq!(revision, Some(pinned_revision()));

    let entries: Vec<_> = exception_entries().collect();
    assert!(!entries.is_empty(), "exceptions manifest must not be empty");
    assert!(
        entries.windows(2).all(|w| w[0].0 < w[1].0),
        "exceptions manifest must be strictly sorted and unique"
    );

    let mut lang_pass: BTreeSet<String> = PASSING
        .lines()
        .filter(|l| !l.starts_with('#'))
        .map(|l| format!("test/language/{l}"))
        .collect();
    let built_ins_pass: BTreeSet<String> = BUILT_INS_PASSING
        .lines()
        .filter(|l| !l.starts_with('#'))
        .map(|l| format!("test/built-ins/{l}"))
        .collect();
    let intl_pass: BTreeSet<String> = INTL_PASSING
        .lines()
        .filter(|l| !l.starts_with('#'))
        .map(|l| format!("test/intl402/{l}"))
        .collect();
    for (path, verdict) in module_expectations() {
        if verdict == "pass" {
            lang_pass.insert(format!("test/language/{path}"));
        }
    }

    let (mut lang_exc, mut built_ins_exc, mut intl_exc) = (0usize, 0usize, 0usize);
    for (path, category, tracking, justification) in &entries {
        assert!(path.ends_with(".js"), "invalid path: {path}");
        assert!(
            VALID_EXCEPTION_CATEGORIES.contains(category),
            "unknown exception category '{category}' for {path}"
        );
        assert!(
            tracking.starts_with("TD-") || tracking.starts_with("bounded-"),
            "exception tracking '{tracking}' must cite a TD-NN or bounded gate for {path}"
        );
        assert!(
            !justification.trim().is_empty(),
            "empty justification for {path}"
        );
        assert!(
            !lang_pass.contains(*path)
                && !built_ins_pass.contains(*path)
                && !intl_pass.contains(*path),
            "exception {path} is also listed as passing"
        );
        if path.starts_with("test/language/") {
            lang_exc += 1;
        } else if path.starts_with("test/built-ins/") {
            built_ins_exc += 1;
        } else if path.starts_with("test/intl402/") {
            intl_exc += 1;
        } else {
            panic!("exception outside gated suites: {path}");
        }
    }
    assert_eq!(lang_exc, 97, "test/language exception count");
    assert_eq!(built_ins_exc, 274, "test/built-ins exception count");
    assert_eq!(intl_exc, 86, "test/intl402 exception count");
}

#[test]
#[ignore = "needs a Test262 checkout in RUSTIC_TEST262_DIR"]
fn test262_module_execution_matches_classifications() {
    let root = PathBuf::from(
        std::env::var("RUSTIC_TEST262_DIR").expect("RUSTIC_TEST262_DIR names a Test262 checkout"),
    );
    let report = execute_module_tree(&root, "test/language", RunLimits::default())
        .expect("Test262 module tree is readable");
    let actual = report
        .passed
        .iter()
        .map(|path| (path, "pass"))
        .chain(report.failed.iter().map(|(path, _)| (path, "fail")))
        .chain(report.skipped.iter().map(|(path, _)| (path, "skip")))
        .map(|(path, verdict)| (path.strip_prefix("test/language/").unwrap(), verdict))
        .collect::<BTreeMap<_, _>>();
    let expected = module_expectations().collect::<BTreeMap<_, _>>();
    let mut changes: Vec<_> = expected
        .iter()
        .filter(|(path, verdict)| actual.get(*path) != Some(*verdict))
        .map(|(path, verdict)| format!("{path}: expected {verdict}, got {:?}", actual.get(path)))
        .collect();
    changes.extend(
        actual
            .keys()
            .filter(|path| !expected.contains_key(*path))
            .map(|path| format!("unexpected selection: {path}")),
    );
    assert!(
        changes.is_empty(),
        "module verdicts changed:\n{}",
        changes.join("\n")
    );
}

/// Executes `test/language` and compares the files that pass with the
/// committed list, exactly: a regression and an unrecorded improvement
/// both fail. `RUSTIC_TEST262_BLESS=1` rewrites the list instead.
#[test]
#[ignore = "needs a Test262 checkout in RUSTIC_TEST262_DIR"]
fn test262_language_execution_matches_the_passing_list() {
    check_trees(
        &["test/language"],
        "test/language/",
        PASSING,
        "test262_language_passing.txt",
        "Test262 test/language files that pass when executed (JS-07).",
    );
}

/// The `test/built-ins` directories of the library areas JS-05 has
/// installed so far. The checkout must include them (see docs/JS.md).
const BUILT_IN_DIRS: &[&str] = &[
    "AggregateError",
    "Array",
    "ArrayBuffer",
    "ArrayIteratorPrototype",
    "AsyncFromSyncIteratorPrototype",
    "AsyncFunction",
    "AsyncGeneratorFunction",
    "AsyncGeneratorPrototype",
    "AsyncIteratorPrototype",
    "Atomics",
    "BigInt",
    "Boolean",
    "DataView",
    "Date",
    "Error",
    "FinalizationRegistry",
    "Function",
    "GeneratorFunction",
    "GeneratorPrototype",
    "Infinity",
    "Iterator",
    "JSON",
    "Map",
    "MapIteratorPrototype",
    "Math",
    "NaN",
    "NativeErrors",
    "Number",
    "Object",
    "Promise",
    "Proxy",
    "Reflect",
    "RegExp",
    "RegExpStringIteratorPrototype",
    "Set",
    "SetIteratorPrototype",
    "SharedArrayBuffer",
    "String",
    "StringIteratorPrototype",
    "Symbol",
    "ThrowTypeError",
    "TypedArray",
    "TypedArrayConstructors",
    "Uint8Array",
    "WeakMap",
    "WeakRef",
    "WeakSet",
    "decodeURI",
    "decodeURIComponent",
    "encodeURI",
    "encodeURIComponent",
    "eval",
    "global",
    "isFinite",
    "isNaN",
    "parseFloat",
    "parseInt",
    "undefined",
];

/// The same exact comparison for the built-ins JS-05 has installed.
#[test]
#[ignore = "needs a Test262 checkout in RUSTIC_TEST262_DIR"]
fn test262_built_ins_execution_matches_the_passing_list() {
    let trees: Vec<String> = BUILT_IN_DIRS
        .iter()
        .map(|d| format!("test/built-ins/{d}"))
        .collect();
    let trees: Vec<&str> = trees.iter().map(String::as_str).collect();
    check_trees(
        &trees,
        "test/built-ins/",
        BUILT_INS_PASSING,
        "test262_built_ins_passing.txt",
        "Test262 test/built-ins files that pass when executed (JS-05).",
    );
}

#[test]
#[ignore = "needs a Test262 checkout in RUSTIC_TEST262_DIR"]
fn test262_uri_decoders_cover_supplementary_scalars() {
    let root = PathBuf::from(
        std::env::var("RUSTIC_TEST262_DIR").expect("RUSTIC_TEST262_DIR names a Test262 checkout"),
    );
    let harness = Harness::load(&root).expect("Test262 harness files");
    // The exhaustive loops in these files exceed the ordinary 5M-step gate.
    let limits = RunLimits {
        steps: 400_000_000,
        ..RunLimits::default()
    };
    for path in [
        "test/built-ins/decodeURI/S15.1.3.1_A2.5_T1.js",
        "test/built-ins/decodeURIComponent/S15.1.3.2_A2.5_T1.js",
    ] {
        let text = std::fs::read_to_string(root.join(path)).expect("pinned Test262 file");
        let meta = metadata(&text).expect("Test262 front matter");
        assert_eq!(
            execute(&text, &meta, &harness, limits),
            Verdict::Pass,
            "{path}"
        );
    }
}

#[test]
#[ignore = "needs a Test262 checkout in RUSTIC_TEST262_DIR"]
fn test262_annex_b_percent_functions_match_the_pinned_directories() {
    let root = PathBuf::from(
        std::env::var("RUSTIC_TEST262_DIR").expect("RUSTIC_TEST262_DIR names a Test262 checkout"),
    );
    for (directory, count) in [
        ("test/annexB/built-ins/escape", 16),
        ("test/annexB/built-ins/unescape", 19),
    ] {
        let report = rustic_js::test262::execute_tree(&root, directory, RunLimits::default())
            .expect("pinned Test262 directory");
        assert!(report.failed.is_empty(), "{:?}", report.failed);
        assert!(report.skipped.is_empty(), "{:?}", report.skipped);
        assert_eq!(report.passed.len(), count, "{directory}");
    }
}

#[test]
#[ignore = "needs a Test262 checkout in RUSTIC_TEST262_DIR"]
fn test262_locale_identifiers_and_case_mapping_match_the_passing_list() {
    check_trees(
        &[
            "test/intl402/Intl/getCanonicalLocales",
            "test/intl402/Intl/supportedValuesOf",
            "test/intl402/DateTimeFormat",
            "test/intl402/Date",
            "test/intl402/Locale",
            "test/intl402/ListFormat",
            "test/intl402/Collator",
            "test/intl402/PluralRules",
            "test/intl402/NumberFormat",
            "test/intl402/RelativeTimeFormat",
            "test/intl402/DisplayNames",
            "test/intl402/DurationFormat",
            "test/intl402/Segmenter",
            "test/intl402/Number",
            "test/intl402/BigInt",
            "test/intl402/Array",
            "test/intl402/TypedArray",
            "test/intl402/String/prototype/localeCompare",
            "test/intl402/String/prototype/toLocaleLowerCase",
            "test/intl402/String/prototype/toLocaleUpperCase",
        ],
        "test/intl402/",
        INTL_PASSING,
        "test262_intl_passing.txt",
        "Test262 Intl locale identifiers, Locale objects, list formatting, collation, plural rules, number, relative time and duration formatting, display names, segmentation, date/time formatting, enumeration and casing (JS-08).",
    );
}

fn check_trees(trees: &[&str], prefix: &str, passing: &str, fixture: &str, title: &str) {
    let root = PathBuf::from(
        std::env::var("RUSTIC_TEST262_DIR").expect("RUSTIC_TEST262_DIR names a Test262 checkout"),
    );
    let mut passed: Vec<String> = Vec::new();
    let mut failed: Vec<(String, String)> = Vec::new();
    let mut skipped = 0;
    for tree in trees {
        let report =
            execute_tree(&root, tree, RunLimits::default()).expect("Test262 tree is readable");
        passed.extend(report.passed.iter().cloned());
        failed.extend(report.failed.iter().cloned());
        skipped += report.skipped.len();
    }
    let actual: BTreeSet<&str> = passed
        .iter()
        .map(|p| p.strip_prefix(prefix).expect("inside the tree"))
        .collect();
    if std::env::var_os("RUSTIC_TEST262_BLESS").is_some() {
        let mut text = format!(
            "# {title}\n\
             # Revision: {} of https://github.com/tc39/test262\n\
             # {} pass, {} fail, {} skipped (modules, proposals).\n\
             # Regenerate with RUSTIC_TEST262_BLESS=1; see docs/JS.md.\n",
            pinned_revision(),
            passed.len(),
            failed.len(),
            skipped
        );
        for path in &actual {
            text.push_str(path);
            text.push('\n');
        }
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(fixture);
        std::fs::write(fixture, text).expect("the fixture is writable");
        return;
    }
    let expected: BTreeSet<&str> = passing.lines().filter(|l| !l.starts_with('#')).collect();
    let regressed: Vec<String> = failed
        .iter()
        .filter_map(|(path, reason)| {
            let short = path.strip_prefix(prefix)?;
            expected
                .contains(short)
                .then(|| format!("{short}: {reason}"))
        })
        .collect();
    let missing: Vec<&&str> = expected
        .difference(&actual)
        .filter(|p| !regressed.iter().any(|r| r.starts_with(**p)))
        .collect();
    let improved: Vec<&&str> = actual.difference(&expected).collect();
    let documented_exceptions: BTreeSet<&str> = exception_entries().map(|(p, ..)| p).collect();
    let unexplained: Vec<String> = failed
        .iter()
        .filter(|(path, _)| !documented_exceptions.contains(path.as_str()))
        .map(|(path, reason)| format!("{path}: {reason}"))
        .collect();
    assert!(
        regressed.is_empty(),
        "regressions:\n{}",
        regressed.join("\n")
    );
    assert!(missing.is_empty(), "listed but not run: {missing:?}");
    assert!(
        improved.is_empty(),
        "{} files now pass; bless the list (first: {:?})",
        improved.len(),
        improved.iter().take(10).collect::<Vec<_>>()
    );
    assert!(
        unexplained.is_empty(),
        "unexplained failures missing from test262_exceptions.txt:\n{}",
        unexplained.join("\n")
    );
}
