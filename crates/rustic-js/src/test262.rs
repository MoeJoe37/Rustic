//! Parse-phase classification of Test262 files (JS-01 evidence).
//!
//! Test262 (<https://github.com/tc39/test262>) files carry YAML front matter
//! between `/*---` and `---*/`. This module reads the parts that decide how
//! a file is parsed (`flags`) and whether parsing must fail (`negative`
//! with `phase: parse`), and runs the parser in each required mode. It
//! never executes code. [`run_tree`] runs a whole checkout;
//! `tests/test262.rs` compares it with the committed expected failures of
//! the pinned revision.
//!
//! # Execution (JS-07)
//!
//! [`execute`] runs one file the way Test262's `INTERPRETING.md`
//! specifies: a fresh agent per mode, the harness files `assert.js` and
//! `sta.js` plus the file's `includes`, then the test, in sloppy and
//! strict mode unless its flags say otherwise. A `negative` expectation
//! must fail in the named phase with the named error. Every run has a
//! heap limit and a step budget ([`RunLimits`]), so a runaway test fails
//! the same way on every machine instead of timing out. After the test the
//! promise jobs run; an `async` test passes when it prints
//! `Test262:AsyncTestComplete` through `$DONE`. [`execute_tree`] runs script
//! tests from a checkout. [`execute_module_tree`] selects module tests and
//! loads their static dependencies within the checkout.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rustic_base::CancellationToken;

use crate::module::{
    GraphError, GraphLimits, ModuleEvalError, ModuleGraph, ModuleRequest, ModuleSource,
};
use crate::runtime::{
    Abrupt, Agent, BigInt, ErrorKind, HostRoot, JsResult, JsStr, ObjectId, PropertyKey,
    SharedMemory, Value, new_intrinsic_promise, resolve_promise,
};
use crate::{CompileError, EvalError, MAX_SOURCE_UNITS, ParseError, ParseLimits, Source};
use crate::{parse_module, parse_script};

/// Proposal features the parser does not implement yet (TD-89). Files
/// using them are skipped and counted separately, never passed.
pub const UNSUPPORTED_FEATURES: &[&str] = &[
    "await-dictionary",
    "decorators",
    "explicit-resource-management",
    "import-defer",
    "source-phase-imports",
    "source-phase-imports-module-source",
];

/// What a Test262 file's front matter says about parsing it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Metadata {
    /// `flags: [module]`.
    pub module: bool,
    /// `flags: [onlyStrict]`.
    pub only_strict: bool,
    /// `flags: [noStrict]`.
    pub no_strict: bool,
    /// `flags: [raw]`: run the source exactly as written, sloppy only.
    pub raw: bool,
    /// `negative: { phase: parse }`: every mode must fail to parse.
    pub negative_parse: bool,
    /// `features: [...]`.
    pub features: Vec<String>,
    /// `flags: [async]`: the test finishes by calling `$DONE`.
    pub is_async: bool,
    /// `includes: [...]`: harness files to load before the test.
    pub includes: Vec<String>,
    /// `negative:`: the phase that must fail and the error's name.
    pub negative: Option<Negative>,
    /// `flags: [CanBlockIsFalse]`: the agent may not block in
    /// `Atomics.wait`.
    pub cannot_block: bool,
}

/// When a negative test must fail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// While parsing (early errors included).
    Parse,
    /// While resolving module imports.
    Resolution,
    /// While running.
    Runtime,
}

/// A `negative:` expectation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Negative {
    /// The phase that must fail.
    pub phase: Phase,
    /// The name of the error's constructor, such as `SyntaxError`.
    pub error: String,
}

impl Metadata {
    /// Whether the file needs a feature in [`UNSUPPORTED_FEATURES`].
    pub fn unsupported(&self) -> bool {
        self.features
            .iter()
            .any(|f| UNSUPPORTED_FEATURES.contains(&f.as_str()))
    }
}

/// Read the front matter of a Test262 file. Returns `None` without one.
pub fn metadata(text: &str) -> Option<Metadata> {
    let start = text.find("/*---")? + 5;
    let end = start + text[start..].find("---*/")?;
    let yaml = &text[start..end];
    let mut meta = Metadata::default();
    let mut in_negative = false;
    let mut in_features_block = false;
    let mut in_includes_block = false;
    let (mut phase, mut error) = (None, None);
    for line in yaml.lines() {
        let trimmed = line.trim();
        let indented = line.starts_with(' ') || line.starts_with('\t');
        if !indented {
            in_negative = trimmed.starts_with("negative:");
            in_features_block = false;
            in_includes_block = false;
        }
        if let Some(rest) = trimmed.strip_prefix("flags:") {
            for flag in list_items(rest) {
                match flag {
                    "module" => meta.module = true,
                    "onlyStrict" => meta.only_strict = true,
                    "noStrict" => meta.no_strict = true,
                    "raw" => meta.raw = true,
                    "async" => meta.is_async = true,
                    "CanBlockIsFalse" => meta.cannot_block = true,
                    _ => {}
                }
            }
        } else if let Some(rest) = trimmed.strip_prefix("features:") {
            meta.features.extend(list_items(rest).map(str::to_owned));
            in_features_block = rest.trim().is_empty();
        } else if in_features_block && trimmed.starts_with("- ") {
            meta.features.push(trimmed[2..].trim().to_owned());
        } else if let Some(rest) = trimmed.strip_prefix("includes:") {
            meta.includes.extend(list_items(rest).map(str::to_owned));
            in_includes_block = rest.trim().is_empty();
        } else if in_includes_block && trimmed.starts_with("- ") {
            meta.includes.push(trimmed[2..].trim().to_owned());
        } else if in_negative && trimmed.starts_with("phase:") {
            phase = match trimmed["phase:".len()..].trim() {
                "parse" => Some(Phase::Parse),
                "resolution" => Some(Phase::Resolution),
                "runtime" => Some(Phase::Runtime),
                _ => None,
            };
            meta.negative_parse = phase == Some(Phase::Parse);
        } else if in_negative && trimmed.starts_with("type:") {
            error = Some(trimmed["type:".len()..].trim().to_owned());
        }
    }
    if let (Some(phase), Some(error)) = (phase, error) {
        meta.negative = Some(Negative { phase, error });
    }
    Some(meta)
}

fn list_items(text: &str) -> impl Iterator<Item = &str> {
    text.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// The outcome of parsing one file in every mode it requires.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Every mode parsed (or failed) as expected.
    Pass,
    /// A mode parsed although the file is a negative parse test.
    UnexpectedSuccess(&'static str),
    /// A mode failed although the file should parse; with the error text.
    UnexpectedFailure(&'static str, String),
}

/// Parse `text` in the modes its metadata requires: module, or sloppy
/// and/or strict script (strict mode by prefixing `"use strict";`, as the
/// Test262 interpreting guide specifies).
pub fn run(text: &str, meta: &Metadata, limits: &ParseLimits) -> Outcome {
    let mut modes: Vec<(&'static str, bool, bool)> = Vec::new();
    if meta.module {
        modes.push(("module", true, false));
    } else {
        if !meta.only_strict {
            modes.push(("sloppy", false, false));
        }
        if !meta.no_strict && !meta.raw {
            modes.push(("strict", false, true));
        }
    }
    for (name, module, strict) in modes {
        let full;
        let source_text = if strict {
            full = format!("\"use strict\";\n{text}");
            &full
        } else {
            text
        };
        let result = match Source::from_str_limited(source_text, usize::MAX) {
            Ok(source) if module => parse_module(&source, limits),
            Ok(source) => parse_script(&source, limits),
            Err(e) => return Outcome::UnexpectedFailure(name, e.to_string()),
        };
        match (result, meta.negative_parse) {
            (Ok(_), true) => return Outcome::UnexpectedSuccess(name),
            (Err(e), false) => {
                let message = match e {
                    ParseError::Syntax(s) => s.to_string(),
                    other => other.to_string(),
                };
                return Outcome::UnexpectedFailure(name, message);
            }
            _ => {}
        }
    }
    Outcome::Pass
}

/// Totals of [`run_tree`].
#[derive(Clone, Debug, Default)]
pub struct Report {
    /// Files whose every mode behaved as expected.
    pub passed: usize,
    /// Files skipped for [`UNSUPPORTED_FEATURES`].
    pub skipped: usize,
    /// Failing files, as paths relative to the checkout with `/`
    /// separators, and the reason, sorted by path.
    pub failures: Vec<(String, String)>,
}

/// Run the parse phase over every test file of a Test262 checkout's
/// `test/language` tree, in path order. `_FIXTURE` files are imported by
/// other tests and are not tests themselves.
pub fn run_tree(root: &Path, limits: &ParseLimits) -> io::Result<Report> {
    let mut files = Vec::new();
    walk(&root.join("test/language"), &mut files)?;
    let mut report = Report::default();
    for path in &files {
        let text = std::fs::read_to_string(path)?;
        let Some(meta) = metadata(&text) else {
            continue;
        };
        if meta.unsupported() {
            report.skipped += 1;
            continue;
        }
        let relative: Vec<String> = path
            .strip_prefix(root)
            .unwrap_or(path)
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        let reason = match run(&text, &meta, limits) {
            Outcome::Pass => {
                report.passed += 1;
                continue;
            }
            Outcome::UnexpectedSuccess(mode) => format!("parsed in {mode} mode"),
            Outcome::UnexpectedFailure(mode, message) => format!("{mode}: {message}"),
        };
        report.failures.push((relative.join("/"), reason));
    }
    Ok(report)
}

/// The harness files of a Test262 checkout, by file name.
#[derive(Clone, Debug, Default)]
pub struct Harness {
    files: std::collections::BTreeMap<String, String>,
}

impl Harness {
    /// Read `harness/*.js` of the checkout at `root`.
    pub fn load(root: &Path) -> io::Result<Self> {
        let mut files = std::collections::BTreeMap::new();
        for entry in std::fs::read_dir(root.join("harness"))? {
            let path = entry?.path();
            if path.extension().is_some_and(|e| e == "js") {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                files.insert(name, std::fs::read_to_string(&path)?);
            }
        }
        Ok(Self { files })
    }

    /// A harness made of the given `(name, source)` files.
    pub fn from_files<'a>(files: impl IntoIterator<Item = (&'a str, &'a str)>) -> Self {
        Self {
            files: files
                .into_iter()
                .map(|(name, text)| (name.to_owned(), text.to_owned()))
                .collect(),
        }
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.files.get(name).map(String::as_str)
    }
}

/// What one test may use.
#[derive(Clone, Copy, Debug)]
pub struct RunLimits {
    /// The agent's heap, in bytes.
    pub heap_bytes: usize,
    /// Safe points (loop iterations and calls) the harness and test may
    /// pass together before the run is cancelled.
    pub steps: u64,
}

impl Default for RunLimits {
    fn default() -> Self {
        Self {
            heap_bytes: 64 << 20,
            steps: 5_000_000,
        }
    }
}

/// The result of running one file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Every mode behaved as the file expects.
    Pass,
    /// A mode did not; with the mode and what happened.
    Fail(String),
    /// The file was not run; with the reason.
    Skip(&'static str),
}

/// Why a file cannot be run yet, if it cannot.
pub fn skip_reason(meta: &Metadata) -> Option<&'static str> {
    if meta.unsupported() {
        Some("proposal")
    } else if meta.module {
        Some("module")
    } else {
        None
    }
}

/// Run `text` in every mode its metadata requires.
pub fn execute(text: &str, meta: &Metadata, harness: &Harness, limits: RunLimits) -> Verdict {
    execute_script(text, meta, harness, limits, None)
}

fn execute_script(
    text: &str,
    meta: &Metadata,
    harness: &Harness,
    limits: RunLimits,
    fixture: Option<(&Path, &Path)>,
) -> Verdict {
    if let Some(reason) = skip_reason(meta) {
        return Verdict::Skip(reason);
    }
    let mut modes: Vec<(&'static str, bool)> = Vec::new();
    if meta.raw {
        modes.push(("raw", false));
    } else {
        if !meta.only_strict {
            modes.push(("sloppy", false));
        }
        if !meta.no_strict {
            modes.push(("strict", true));
        }
    }
    for (mode, strict) in modes {
        let run = std::panic::catch_unwind(|| {
            execute_mode(
                text,
                meta,
                harness,
                limits,
                TestMode::Script { strict, fixture },
            )
        });
        match run {
            Ok(Ok(())) => {}
            Ok(Err(reason)) => return Verdict::Fail(format!("{mode}: {reason}")),
            Err(_) => return Verdict::Fail(format!("{mode}: the engine panicked")),
        }
    }
    Verdict::Pass
}

#[derive(Clone, Copy)]
enum TestMode<'a> {
    Script {
        strict: bool,
        fixture: Option<(&'a Path, &'a Path)>,
    },
    Module {
        path: &'a Path,
        root: &'a Path,
    },
}

#[derive(Debug)]
enum TestError {
    Runtime(EvalError),
    Resolution(String),
    Host(String),
}

impl From<EvalError> for TestError {
    fn from(error: EvalError) -> Self {
        Self::Runtime(error)
    }
}

fn execute_module(
    agent: &mut Agent,
    text: &str,
    path: &Path,
    root: &Path,
) -> Result<Value, TestError> {
    let limits = GraphLimits::default();
    let parse_source = |text: &str| {
        Source::from_str_limited(text, limits.max_source_units).map_err(|_| "module is too large")
    };
    let entry = parse_source(text).map_err(|error| TestError::Host(error.to_owned()))?;
    // Distinguish a syntax error in the test itself from a failed import.
    parse_module(&entry, &limits.parse).map_err(EvalError::Parse)?;
    let entry_key = (path.to_owned(), FixtureKind::JavaScript);
    let graph =
        load_fixture_graph(root, entry_key.clone(), &limits, Some(entry)).map_err(|error| {
            match error {
                GraphError::UnresolvedExport { .. } | GraphError::Parse(ParseError::Syntax(_)) => {
                    TestError::Resolution(format!("{error:?}"))
                }
                GraphError::Host(ref reason) if reason == UNSUPPORTED_ATTRIBUTES => {
                    TestError::Resolution(reason.clone())
                }
                other => TestError::Host(format!("{other:?}")),
            }
        })?;
    let cache = install_fixture_loader(agent, root, path);
    let (namespace, completion) =
        evaluate_fixture_graph(agent, &graph, &limits, &cache).map_err(|error| match error {
            ModuleEvalError::Runtime(abrupt) => TestError::Runtime(abrupt.into()),
            ModuleEvalError::InvalidJson { .. } => TestError::Resolution(error.to_string()),
            other => TestError::Host(other.to_string()),
        })?;
    if !cache.borrow().contains_key(&entry_key) {
        cache_fixture(agent, &cache, entry_key, namespace, completion).map_err(EvalError::from)?;
    }
    let root = agent
        .root(Value::object(completion))
        .map_err(|_| EvalError::OutOfMemory)?;
    let settled = settle(agent);
    let result = match agent.promise_rejected(completion) {
        Some(false) => Ok(Value::UNDEFINED),
        Some(true) => Err(EvalError::Throw(
            agent.promise_result(completion).expect("rejection reason"),
        )
        .into()),
        None => Err(TestError::Host(
            "module evaluation is still pending after jobs ran".into(),
        )),
    };
    agent.unroot(root);
    settled.map_err(EvalError::from)?;
    result
}

type FixtureKey = (PathBuf, FixtureKind);
type FixtureCache = std::rc::Rc<
    std::cell::RefCell<
        std::collections::HashMap<FixtureKey, (crate::runtime::HostRoot, crate::runtime::HostRoot)>,
    >,
>;

fn fixture_referrer(key: &FixtureKey) -> Option<crate::runtime::JsStr> {
    key.0.to_str().map(crate::runtime::JsStr::from_text)
}

fn load_fixture_graph(
    root: &Path,
    entry: FixtureKey,
    limits: &GraphLimits,
    input: Option<Source>,
) -> Result<ModuleGraph<FixtureKey>, GraphError<String>> {
    ModuleGraph::load_sources(
        entry.clone(),
        limits,
        |(referrer, _), request| resolve_fixture(root, referrer, request),
        |key| {
            if *key == entry {
                if let Some(input) = &input {
                    return Ok(ModuleSource::JavaScript(input.clone()));
                }
            }
            if key.1 == FixtureKind::Bytes {
                let mut bytes = Vec::new();
                std::fs::File::open(&key.0)
                    .and_then(|file| {
                        file.take(limits.max_source_units as u64 + 1)
                            .read_to_end(&mut bytes)
                    })
                    .map_err(|error| format!("read module fixture: {error}"))?;
                if bytes.len() > limits.max_source_units {
                    return Err("module is too large".into());
                }
                return Ok(ModuleSource::Bytes(bytes));
            }
            let max_bytes = 3 * limits.max_source_units;
            let mut source = String::new();
            std::fs::File::open(&key.0)
                .and_then(|file| file.take(max_bytes as u64 + 1).read_to_string(&mut source))
                .map_err(|error| format!("read module fixture: {error}"))?;
            if source.len() > max_bytes {
                return Err("module is too large".into());
            }
            let source = Source::from_str_limited(&source, limits.max_source_units)
                .map_err(|error| error.to_string())?;
            Ok(match key.1 {
                FixtureKind::JavaScript => ModuleSource::JavaScript(source),
                FixtureKind::Json => ModuleSource::Json(source),
                FixtureKind::Text => ModuleSource::Text(source),
                FixtureKind::Bytes => unreachable!("byte fixtures use raw input"),
            })
        },
    )
}

fn cache_fixture(
    agent: &mut Agent,
    cache: &FixtureCache,
    key: FixtureKey,
    namespace: crate::runtime::ObjectId,
    completion: crate::runtime::ObjectId,
) -> JsResult<()> {
    let namespace = agent.root(Value::object(namespace))?;
    match agent.root(Value::object(completion)) {
        Ok(completion) => {
            cache.borrow_mut().insert(key, (namespace, completion));
            Ok(())
        }
        Err(error) => {
            agent.unroot(namespace);
            Err(error.into())
        }
    }
}

fn evaluate_fixture_graph(
    agent: &mut Agent,
    graph: &ModuleGraph<FixtureKey>,
    limits: &GraphLimits,
    cache: &FixtureCache,
) -> Result<(crate::runtime::ObjectId, crate::runtime::ObjectId), ModuleEvalError> {
    agent.start_observed_module_evaluation(
        graph,
        limits,
        fixture_referrer,
        |agent, key| {
            let &(namespace, completion) = cache.borrow().get(key)?;
            let object = |root| agent.rooted(root).and_then(Value::as_object);
            Some((object(namespace)?, object(completion)?))
        },
        Some(|agent: &mut Agent, index, namespace, completion| {
            let (key, _) = graph.module(index).expect("evaluated fixture");
            if cache.borrow().contains_key(key) {
                return Ok(());
            }
            if cache.borrow().len() >= limits.max_modules {
                return Err(agent.throw(ErrorKind::RangeError, "module cache limit exceeded"));
            }
            cache_fixture(agent, cache, key.clone(), namespace, completion)
        }),
    )
}

fn install_fixture_loader(agent: &mut Agent, root: &Path, path: &Path) -> FixtureCache {
    let cache = FixtureCache::default();
    let loaded = cache.clone();
    let root = root.to_owned();
    let path = path.to_owned();
    agent.set_dynamic_import_loader(Some(std::rc::Rc::new(move |agent, referrer, request| {
        let referrer = referrer.map(|value| PathBuf::from(value.to_text()));
        let key = resolve_fixture(&root, referrer.as_deref().unwrap_or(&path), request)
            .map_err(|error| agent.throw(ErrorKind::TypeError, &error))?;
        if let Some(&(namespace, completion)) = loaded.borrow().get(&key) {
            let object = |root| {
                agent
                    .rooted(root)
                    .and_then(Value::as_object)
                    .expect("cached module")
            };
            return Ok((object(namespace), object(completion)));
        }
        let limits = GraphLimits::default();
        if loaded.borrow().len() >= limits.max_modules {
            return Err(agent.throw(ErrorKind::RangeError, "module cache limit exceeded"));
        }
        let graph = load_fixture_graph(&root, key.clone(), &limits, None).map_err(|error| {
            let kind = match error {
                GraphError::Parse(_) | GraphError::UnresolvedExport { .. } => {
                    ErrorKind::SyntaxError
                }
                _ => ErrorKind::TypeError,
            };
            agent.throw(kind, &format!("{error:?}"))
        })?;
        let (namespace, completion) = evaluate_fixture_graph(agent, &graph, &limits, &loaded)
            .map_err(|error| match error {
                ModuleEvalError::Runtime(abrupt) => abrupt,
                ModuleEvalError::Compile {
                    error: CompileError::OutOfMemory,
                    ..
                } => Abrupt::OutOfMemory,
                other => agent.throw(ErrorKind::SyntaxError, &other.to_string()),
            })?;
        if !loaded.borrow().contains_key(&key) {
            cache_fixture(agent, &loaded, key, namespace, completion)?;
        }
        Ok((namespace, completion))
    })));
    cache
}

const UNSUPPORTED_ATTRIBUTES: &str = "unsupported Test262 module attributes";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum FixtureKind {
    JavaScript,
    Json,
    Text,
    Bytes,
}

fn resolve_fixture(
    root: &Path,
    referrer: &Path,
    request: &ModuleRequest,
) -> Result<(PathBuf, FixtureKind), String> {
    let kind = match request.attributes() {
        [] => FixtureKind::JavaScript,
        [(key, value)] if key.iter().copied().eq("type".encode_utf16()) => {
            if value.iter().copied().eq("json".encode_utf16()) {
                FixtureKind::Json
            } else if value.iter().copied().eq("text".encode_utf16()) {
                FixtureKind::Text
            } else if value.iter().copied().eq("bytes".encode_utf16()) {
                FixtureKind::Bytes
            } else {
                return Err(UNSUPPORTED_ATTRIBUTES.into());
            }
        }
        _ => return Err(UNSUPPORTED_ATTRIBUTES.into()),
    };
    let specifier = String::from_utf16(request.specifier())
        .map_err(|_| "module specifier is not valid UTF-16")?;
    let relative = specifier
        .strip_prefix("./")
        .ok_or("expected a relative module specifier")?;
    let relative = Path::new(relative);
    if (kind == FixtureKind::JavaScript
        && relative
            .extension()
            .is_none_or(|extension| extension != "js"))
        || relative
            .components()
            .any(|part| !matches!(part, std::path::Component::Normal(_)))
    {
        return Err("expected a module fixture inside the checkout".into());
    }
    let path = referrer
        .parent()
        .ok_or("module has no containing directory")?
        .join(relative)
        .canonicalize()
        .map_err(|error| format!("locate module fixture: {error}"))?;
    if path.strip_prefix(root).is_err() || !path.is_file() {
        return Err("module fixture is outside the checkout or is not a regular file".into());
    }
    Ok((path, kind))
}

fn execute_mode(
    text: &str,
    meta: &Metadata,
    harness: &Harness,
    limits: RunLimits,
    mode: TestMode<'_>,
) -> Result<(), String> {
    let mut agent =
        Agent::with_heap_limit(limits.heap_bytes).map_err(|_| "no memory for an agent")?;
    agent.set_step_budget(Some(limits.steps));
    // The main agent of a Test262 host may block in `Atomics.wait`
    // unless the test asks for one that may not.
    agent.set_can_block(!meta.cannot_block);
    let _cluster = ClusterScope::enter_main(limits);
    install_host_object(&mut agent).map_err(|_| "no memory for $262")?;
    if let TestMode::Script {
        fixture: Some((path, root)),
        ..
    } = mode
    {
        install_fixture_loader(&mut agent, root, path);
    }
    {
        // INTERPRETING.md requires a host `print`; `doneprintHandle.js`
        // reports through it. Keep what it prints on the function itself.
        // A string, not an array: tests may put setters on
        // `Array.prototype`.
        let print = "var print = function (message) { print.out += String(message) + '\\n' }; \
             print.out = '';";
        if let Err(error) = agent.evaluate(print) {
            return Err(format!("print: {}", describe(&mut agent, &error)));
        }
    }
    if !meta.raw {
        let done = meta.is_async.then_some("doneprintHandle.js");
        let names = ["assert.js", "sta.js"]
            .into_iter()
            .chain(done)
            .chain(meta.includes.iter().map(String::as_str));
        for name in names {
            let source = harness
                .get(name)
                .ok_or_else(|| format!("harness file {name} is missing"))?;
            if let Err(error) = agent.evaluate(source) {
                return Err(format!("harness {name}: {}", describe(&mut agent, &error)));
            }
            if name == "atomicsHelper.js" {
                install_native_get_report_async(&mut agent)
                    .map_err(|_| "failed to install $262.agent.getReportAsync")?;
            }
        }
    }
    let result = match mode {
        TestMode::Script { strict: true, .. } => agent
            .evaluate(&format!("\"use strict\";\n{text}"))
            .map_err(TestError::from),
        TestMode::Script { strict: false, .. } => agent.evaluate(text).map_err(TestError::from),
        TestMode::Module { path, root } => execute_module(&mut agent, text, path, root),
    };
    // A microtask checkpoint after evaluation, as a host runs one.
    let result = match mode {
        TestMode::Module { .. } => result,
        TestMode::Script { .. } => result.and_then(|v| {
            settle(&mut agent)
                .map(|()| v)
                .map_err(|error| TestError::Runtime(error.into()))
        }),
    };
    clear_pending_report_roots(&mut agent);
    let reason = |agent: &mut Agent, error: &TestError| match error {
        TestError::Runtime(error) => describe(agent, error),
        TestError::Resolution(error) | TestError::Host(error) => error.clone(),
    };
    match (&meta.negative, result) {
        (None, Ok(_)) if meta.is_async => async_outcome(&mut agent),
        (None, Ok(_)) => Ok(()),
        (None, Err(error)) => Err(reason(&mut agent, &error)),
        (Some(negative), Ok(_)) => Err(format!("ran, but must throw {}", negative.error)),
        (Some(negative), Err(error)) => {
            let (phase, name) = match &error {
                TestError::Runtime(EvalError::Parse(ParseError::Syntax(_))) => {
                    (Phase::Parse, "SyntaxError".to_owned())
                }
                TestError::Runtime(EvalError::Throw(value)) => {
                    (Phase::Runtime, error_name(&mut agent, *value))
                }
                TestError::Resolution(_) => (Phase::Resolution, "SyntaxError".to_owned()),
                _ => return Err(reason(&mut agent, &error)),
            };
            if phase == negative.phase && name == negative.error {
                Ok(())
            } else {
                Err(format!(
                    "{}, but must throw {} in the {:?} phase",
                    reason(&mut agent, &error),
                    negative.error,
                    negative.phase
                ))
            }
        }
    }
}

fn wall_clock_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64() * 1000.0)
}

fn monotonic_now_ms() -> f64 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed().as_secs_f64() * 1000.0
}

fn run_turn_cleanup(agent: &mut Agent) -> JsResult<()> {
    agent.clear_kept_objects();
    if agent.run_finalization_cleanups()? > 0 {
        agent.run_jobs()?;
        agent.clear_kept_objects();
    }
    Ok(())
}

/// Run the promise jobs, flush cross-thread `Atomics.waitAsync` / worker
/// reports, fire host timers, run `FinalizationRegistry` cleanups, and
/// advance waiter timeouts.
fn settle(agent: &mut Agent) -> JsResult<()> {
    deliver_queued_reports(agent)?;
    agent.flush_woken_async_waiters()?;
    agent.run_jobs()?;
    run_turn_cleanup(agent)?;

    if !cluster_has_workers() && !cluster_has_timers() {
        while let Some(deadline) = agent.next_waiter_deadline() {
            agent.expire_waiters(deadline)?;
            agent.run_jobs()?;
            run_turn_cleanup(agent)?;
        }
        return Ok(());
    }

    // With concurrent worker agents or host timers active, poll real-time
    // deadlines and wait on the cluster condition variable so `Atomics.notify`
    // and worker reports wake the main agent immediately without busy-spinning.
    let safety_deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let delivered = deliver_queued_reports(agent)?;
        let woken = agent.flush_woken_async_waiters()?;
        let now = wall_clock_ms();
        let expired = if agent.next_waiter_deadline().is_some_and(|d| d <= now) {
            agent.expire_waiters(now)?
        } else {
            0
        };
        if delivered > 0 || woken > 0 || expired > 0 {
            agent.run_jobs()?;
            run_turn_cleanup(agent)?;
            continue;
        }
        let fired = fire_due_timers(agent)?;
        if fired > 0 {
            agent.run_jobs()?;
            run_turn_cleanup(agent)?;
            continue;
        }
        let has_pending_reports = cluster_has_pending_reports();
        let has_pending_waiters = agent.has_pending_waiters();
        let has_timers = cluster_has_timers();
        let has_live_workers = cluster_has_live_workers();
        if !has_pending_reports && !has_pending_waiters && !has_timers {
            break;
        }
        if !has_live_workers && !has_pending_reports && !has_timers {
            // All worker threads have exited; fast-forward any remaining
            // finite `waitAsync` deadlines cleanly.
            if let Some(deadline) = agent.next_waiter_deadline() {
                agent.expire_waiters(deadline)?;
                agent.run_jobs()?;
                run_turn_cleanup(agent)?;
                continue;
            }
            break;
        }
        if Instant::now() >= safety_deadline {
            return Err(Abrupt::Cancelled);
        }
        let wait_ms = if has_timers { 1 } else { 5 };
        wait_for_cluster_event(Duration::from_millis(wait_ms));
    }
    Ok(())
}

// ---- Multi-threaded $262.agent cluster -------------------------------------

#[derive(Clone)]
enum BroadcastExtra {
    Undefined,
    Int32(i32),
    BigInt(BigInt),
}

#[derive(Clone)]
struct BroadcastMessage {
    memory: SharedMemory,
    extra: BroadcastExtra,
}

#[derive(Default)]
struct WorkerState {
    started: bool,
    leaving: bool,
    exited: bool,
    broadcast: Option<BroadcastMessage>,
    broadcast_ack: bool,
}

struct WorkerChannel {
    state: Mutex<WorkerState>,
    cv: Condvar,
}

impl WorkerChannel {
    fn new() -> Self {
        Self {
            state: Mutex::new(WorkerState::default()),
            cv: Condvar::new(),
        }
    }
}

struct ClusterShared {
    reports: Mutex<VecDeque<Vec<u16>>>,
    report_cv: Condvar,
    cancel: CancellationToken,
}

impl ClusterShared {
    fn new() -> Self {
        Self {
            reports: Mutex::new(VecDeque::new()),
            report_cv: Condvar::new(),
            cancel: CancellationToken::default(),
        }
    }
}

struct ScheduledTimer {
    root: HostRoot,
    callback: Value,
    due: Instant,
}

struct MainCluster {
    limits: RunLimits,
    shared: Arc<ClusterShared>,
    workers: Vec<(Arc<WorkerChannel>, JoinHandle<()>)>,
    pending_reports: VecDeque<(HostRoot, ObjectId)>,
    timers: Vec<ScheduledTimer>,
}

struct WorkerContext {
    shared: Arc<ClusterShared>,
    channel: Arc<WorkerChannel>,
}

enum ThreadCluster {
    Main(MainCluster),
    Worker(WorkerContext),
}

thread_local! {
    static CLUSTER: RefCell<Option<ThreadCluster>> = const { RefCell::new(None) };
}

struct ClusterScope;

impl ClusterScope {
    fn enter_main(limits: RunLimits) -> Self {
        let cluster = MainCluster {
            limits,
            shared: Arc::new(ClusterShared::new()),
            workers: Vec::new(),
            pending_reports: VecDeque::new(),
            timers: Vec::new(),
        };
        CLUSTER.with(|cell| {
            *cell.borrow_mut() = Some(ThreadCluster::Main(cluster));
        });
        Self
    }

    fn enter_worker(shared: Arc<ClusterShared>, channel: Arc<WorkerChannel>) -> Self {
        CLUSTER.with(|cell| {
            *cell.borrow_mut() = Some(ThreadCluster::Worker(WorkerContext { shared, channel }));
        });
        Self
    }
}

impl Drop for ClusterScope {
    fn drop(&mut self) {
        let prev = CLUSTER.with(|cell| cell.borrow_mut().take());
        if let Some(ThreadCluster::Main(main)) = prev {
            main.shared.cancel.cancel();
            main.shared.report_cv.notify_all();
            for (channel, _) in &main.workers {
                channel.cv.notify_all();
            }
            for (_, handle) in main.workers {
                let _ = handle.join();
            }
        }
    }
}

struct WorkerExitGuard(Arc<WorkerChannel>, Arc<ClusterShared>);

impl Drop for WorkerExitGuard {
    fn drop(&mut self) {
        if let Ok(mut state) = self.0.state.lock() {
            state.started = true;
            state.leaving = true;
            state.exited = true;
        }
        self.0.cv.notify_all();
        self.1.report_cv.notify_all();
    }
}

fn cluster_has_workers() -> bool {
    CLUSTER.with(|cell| {
        matches!(
            cell.borrow().as_ref(),
            Some(ThreadCluster::Main(main)) if !main.workers.is_empty()
        )
    })
}

fn cluster_has_timers() -> bool {
    CLUSTER.with(|cell| {
        matches!(
            cell.borrow().as_ref(),
            Some(ThreadCluster::Main(main)) if !main.timers.is_empty()
        )
    })
}

fn cluster_has_live_workers() -> bool {
    CLUSTER.with(|cell| match cell.borrow().as_ref() {
        Some(ThreadCluster::Main(main)) => main
            .workers
            .iter()
            .any(|(ch, _)| ch.state.lock().map(|s| !s.exited).unwrap_or(false)),
        _ => false,
    })
}

fn cluster_has_pending_reports() -> bool {
    CLUSTER.with(|cell| {
        matches!(
            cell.borrow().as_ref(),
            Some(ThreadCluster::Main(main)) if !main.pending_reports.is_empty()
        )
    })
}

fn wait_for_cluster_event(timeout: Duration) {
    let shared = CLUSTER.with(|cell| match cell.borrow().as_ref() {
        Some(ThreadCluster::Main(main)) => Some(Arc::clone(&main.shared)),
        _ => None,
    });
    if let Some(shared) = shared {
        let guard = shared.reports.lock().expect("report lock not poisoned");
        if guard.is_empty() {
            let _ = shared.report_cv.wait_timeout(guard, timeout);
        }
    }
}

fn clear_pending_report_roots(agent: &mut Agent) {
    let roots: Vec<HostRoot> = CLUSTER.with(|cell| match cell.borrow_mut().as_mut() {
        Some(ThreadCluster::Main(main)) => {
            let mut roots: Vec<HostRoot> = main
                .pending_reports
                .drain(..)
                .map(|(root, _)| root)
                .collect();
            roots.extend(main.timers.drain(..).map(|t| t.root));
            roots
        }
        _ => Vec::new(),
    });
    for root in roots {
        agent.unroot(root);
    }
}

fn fire_due_timers(agent: &mut Agent) -> JsResult<usize> {
    let now = Instant::now();
    let due: Vec<(HostRoot, Value)> = CLUSTER.with(|cell| match cell.borrow_mut().as_mut() {
        Some(ThreadCluster::Main(main)) => {
            let mut ready = Vec::new();
            let mut remaining = Vec::with_capacity(main.timers.len());
            for timer in main.timers.drain(..) {
                if timer.due <= now {
                    ready.push((timer.root, timer.callback));
                } else {
                    remaining.push(timer);
                }
            }
            main.timers = remaining;
            ready
        }
        _ => Vec::new(),
    });
    let count = due.len();
    let mut outcome: JsResult<()> = Ok(());
    for (root, callback) in due {
        if outcome.is_ok() {
            if let Err(err) = agent.call_from_host(callback, Value::UNDEFINED, &[]) {
                outcome = Err(err);
            }
        }
        agent.unroot(root);
    }
    outcome.map(|()| count)
}

fn deliver_queued_reports(agent: &mut Agent) -> JsResult<usize> {
    let mut delivered = 0usize;
    loop {
        let next = CLUSTER.with(|cell| match cell.borrow_mut().as_mut() {
            Some(ThreadCluster::Main(main)) => {
                if main.pending_reports.is_empty() {
                    return None;
                }
                let mut reports = main
                    .shared
                    .reports
                    .lock()
                    .expect("report lock not poisoned");
                let report = reports.pop_front()?;
                let (root, promise) = main.pending_reports.pop_front()?;
                Some((root, promise, report))
            }
            _ => None,
        });
        let Some((root, promise, units)) = next else {
            break;
        };
        let value = agent.string_from(JsStr::from_units(&units))?;
        resolve_promise(agent, promise, value)?;
        agent.unroot(root);
        delivered += 1;
    }
    Ok(delivered)
}

fn sleep_checked(agent: &mut Agent, ms: f64) -> JsResult<()> {
    if !ms.is_finite() || ms <= 0.0 {
        return Ok(());
    }
    let capped_ms = ms.min(30_000.0);
    let target = Instant::now() + Duration::from_secs_f64(capped_ms / 1000.0);
    let cancel = agent.cancellation();
    loop {
        if cancel.as_ref().is_some_and(CancellationToken::is_cancelled) {
            return Err(Abrupt::Cancelled);
        }
        let now = Instant::now();
        if now >= target {
            return Ok(());
        }
        thread::sleep((target - now).min(Duration::from_millis(10)));
    }
}

fn agent_sleep(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let ms = match args.first().copied() {
        Some(val) => agent.to_number(val)?,
        None => 0.0,
    };
    sleep_checked(agent, ms)?;
    Ok(Value::UNDEFINED)
}

fn agent_monotonic_now(_: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(monotonic_now_ms()))
}

fn agent_start(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let source_val = args.first().copied().unwrap_or(Value::UNDEFINED);
    let source_id = agent.to_string(source_val)?;
    agent.heap.flatten(source_id)?;
    let units: Vec<u16> = agent.heap.string(source_id).units().collect();

    let (limits, shared, channel) = CLUSTER
        .with(|cell| {
            let mut borrow = cell.borrow_mut();
            match borrow.as_mut() {
                Some(ThreadCluster::Main(main)) => {
                    let channel = Arc::new(WorkerChannel::new());
                    let shared = Arc::clone(&main.shared);
                    let limits = main.limits;
                    let ch_clone = Arc::clone(&channel);
                    let sh_clone = Arc::clone(&shared);
                    let handle = thread::spawn(move || {
                        run_worker_agent(units, limits, sh_clone, ch_clone);
                    });
                    main.workers.push((Arc::clone(&channel), handle));
                    Ok((limits, shared, channel))
                }
                _ => Err("$262.agent.start is only available in the main agent"),
            }
        })
        .map_err(|msg| agent.throw(ErrorKind::TypeError, msg))?;
    let _ = limits;

    // INTERPRETING.md: `$262.agent.start` blocks until the agent is running.
    let mut state = channel
        .state
        .lock()
        .expect("worker state lock not poisoned");
    while !state.started && !state.exited && !shared.cancel.is_cancelled() {
        let (next, _) = channel
            .cv
            .wait_timeout(state, Duration::from_millis(25))
            .expect("worker state lock not poisoned");
        state = next;
    }
    Ok(Value::UNDEFINED)
}

fn agent_broadcast(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(memory) = args
        .first()
        .and_then(|v| v.as_object())
        .and_then(|o| agent.shared_array_buffer_memory(o))
    else {
        return agent.type_error("$262.agent.broadcast requires a SharedArrayBuffer");
    };
    let extra = match args.get(1).copied() {
        None | Some(Value::UNDEFINED) => BroadcastExtra::Undefined,
        Some(v) => match v.kind() {
            crate::runtime::Kind::BigInt(id) => {
                BroadcastExtra::BigInt(agent.heap.bigint(id).clone())
            }
            _ => BroadcastExtra::Int32(crate::runtime::to_int32(agent.to_number(v)?)),
        },
    };
    let msg = BroadcastMessage { memory, extra };

    let (channels, shared) = CLUSTER
        .with(|cell| match cell.borrow().as_ref() {
            Some(ThreadCluster::Main(main)) => {
                let channels: Vec<Arc<WorkerChannel>> =
                    main.workers.iter().map(|(ch, _)| Arc::clone(ch)).collect();
                Ok((channels, Arc::clone(&main.shared)))
            }
            _ => Err("$262.agent.broadcast is only available in the main agent"),
        })
        .map_err(|msg| agent.throw(ErrorKind::TypeError, msg))?;

    let mut targets = Vec::new();
    for channel in channels {
        let mut state = channel
            .state
            .lock()
            .expect("worker state lock not poisoned");
        if !state.leaving && !state.exited {
            state.broadcast = Some(msg.clone());
            state.broadcast_ack = false;
            drop(state);
            channel.cv.notify_all();
            targets.push(channel);
        }
    }

    // INTERPRETING.md: blocks until all active agents have retrieved the broadcast.
    let cancel = agent.cancellation();
    for channel in targets {
        let mut state = channel
            .state
            .lock()
            .expect("worker state lock not poisoned");
        while !state.broadcast_ack
            && !state.leaving
            && !state.exited
            && !shared.cancel.is_cancelled()
        {
            if cancel.as_ref().is_some_and(CancellationToken::is_cancelled) {
                return Err(Abrupt::Cancelled);
            }
            let (next, _) = channel
                .cv
                .wait_timeout(state, Duration::from_millis(25))
                .expect("worker state lock not poisoned");
            state = next;
        }
    }
    Ok(Value::UNDEFINED)
}

fn agent_get_report(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let report = CLUSTER.with(|cell| match cell.borrow().as_ref() {
        Some(ThreadCluster::Main(main)) => main
            .shared
            .reports
            .lock()
            .expect("report lock not poisoned")
            .pop_front(),
        _ => None,
    });
    match report {
        Some(units) => agent.string_from(JsStr::from_units(&units)),
        None => Ok(Value::NULL),
    }
}

fn agent_get_report_async(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let immediate = CLUSTER.with(|cell| match cell.borrow().as_ref() {
        Some(ThreadCluster::Main(main)) => main
            .shared
            .reports
            .lock()
            .expect("report lock not poisoned")
            .pop_front(),
        _ => None,
    });
    let promise = new_intrinsic_promise(agent)?;
    if let Some(units) = immediate {
        let value = agent.string_from(JsStr::from_units(&units))?;
        resolve_promise(agent, promise, value)?;
        return Ok(Value::object(promise));
    }
    let root = agent.root(Value::object(promise))?;
    CLUSTER.with(|cell| {
        if let Some(ThreadCluster::Main(main)) = cell.borrow_mut().as_mut() {
            main.pending_reports.push_back((root, promise));
        }
    });
    Ok(Value::object(promise))
}

fn agent_receive_broadcast(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let callback = args.first().copied().unwrap_or(Value::UNDEFINED);
    if !agent.is_callable(callback) {
        return agent.type_error("$262.agent.receiveBroadcast requires a callback function");
    }
    let (channel, shared) = CLUSTER
        .with(|cell| match cell.borrow().as_ref() {
            Some(ThreadCluster::Worker(ctx)) => {
                Ok((Arc::clone(&ctx.channel), Arc::clone(&ctx.shared)))
            }
            _ => Err("$262.agent.receiveBroadcast is only available in a worker agent"),
        })
        .map_err(|msg| agent.throw(ErrorKind::TypeError, msg))?;

    let msg = {
        let mut state = channel
            .state
            .lock()
            .expect("worker state lock not poisoned");
        while state.broadcast.is_none() {
            if shared.cancel.is_cancelled()
                || agent.cancellation().is_some_and(|c| c.is_cancelled())
            {
                return Err(Abrupt::Cancelled);
            }
            let (next, _) = channel
                .cv
                .wait_timeout(state, Duration::from_millis(25))
                .expect("worker state lock not poisoned");
            state = next;
        }
        let msg = state.broadcast.take().expect("broadcast present");
        state.broadcast_ack = true;
        drop(state);
        channel.cv.notify_all();
        msg
    };

    let sab = agent.new_shared_array_buffer_from_memory(msg.memory)?;
    let extra = match msg.extra {
        BroadcastExtra::Undefined => Value::UNDEFINED,
        BroadcastExtra::Int32(n) => Value::number(f64::from(n)),
        BroadcastExtra::BigInt(b) => agent.bigint_value(b)?,
    };
    agent.call(callback, Value::UNDEFINED, &[Value::object(sab), extra])?;
    Ok(Value::UNDEFINED)
}

fn agent_report(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let value = args.first().copied().unwrap_or(Value::UNDEFINED);
    let string_id = agent.to_string(value)?;
    agent.heap.flatten(string_id)?;
    let units: Vec<u16> = agent.heap.string(string_id).units().collect();
    CLUSTER.with(|cell| {
        if let Some(ThreadCluster::Worker(ctx)) = cell.borrow().as_ref() {
            ctx.shared
                .reports
                .lock()
                .expect("report lock not poisoned")
                .push_back(units);
            ctx.shared.report_cv.notify_all();
        }
    });
    Ok(Value::UNDEFINED)
}

fn agent_leaving(_: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    CLUSTER.with(|cell| {
        if let Some(ThreadCluster::Worker(ctx)) = cell.borrow().as_ref() {
            if let Ok(mut state) = ctx.channel.state.lock() {
                state.leaving = true;
            }
            ctx.channel.cv.notify_all();
        }
    });
    Ok(Value::UNDEFINED)
}

fn run_worker_agent(
    units: Vec<u16>,
    limits: RunLimits,
    shared: Arc<ClusterShared>,
    channel: Arc<WorkerChannel>,
) {
    let _exit_guard = WorkerExitGuard(Arc::clone(&channel), Arc::clone(&shared));
    let _scope = ClusterScope::enter_worker(Arc::clone(&shared), Arc::clone(&channel));
    let Ok(mut worker) = Agent::with_heap_limit(limits.heap_bytes) else {
        return;
    };
    worker.set_step_budget(Some(limits.steps));
    worker.set_can_block(true);
    worker.set_cancellation(Some(shared.cancel.clone()));
    if install_worker_host_object(&mut worker).is_err() {
        return;
    }
    if let Ok(mut state) = channel.state.lock() {
        state.started = true;
    }
    channel.cv.notify_all();

    let Ok(source) = Source::from_utf16(units, MAX_SOURCE_UNITS) else {
        return;
    };
    let _ = worker.evaluate_source(&source);
    let _ = settle_worker(&mut worker, &shared.cancel);
}

fn settle_worker(worker: &mut Agent, cancel: &CancellationToken) -> JsResult<()> {
    worker.flush_woken_async_waiters()?;
    worker.run_jobs()?;
    run_turn_cleanup(worker)?;
    let safety_deadline = Instant::now() + Duration::from_secs(30);
    while worker.has_pending_waiters() {
        if cancel.is_cancelled() || Instant::now() >= safety_deadline {
            return Err(Abrupt::Cancelled);
        }
        let woken = worker.flush_woken_async_waiters()?;
        let now = wall_clock_ms();
        let expired = if worker.next_waiter_deadline().is_some_and(|d| d <= now) {
            worker.expire_waiters(now)?
        } else {
            0
        };
        if woken > 0 || expired > 0 {
            worker.run_jobs()?;
            run_turn_cleanup(worker)?;
            continue;
        }
        thread::sleep(Duration::from_millis(1));
    }
    Ok(())
}

fn agent_set_timeout(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let callback = args.first().copied().unwrap_or(Value::UNDEFINED);
    if !agent.is_callable(callback) {
        return agent.type_error("setTimeout requires a callback function");
    }
    let delay = match args.get(1).copied() {
        Some(v) => {
            let n = agent.to_number(v)?;
            if n.is_finite() && n > 0.0 {
                n.min(30_000.0)
            } else {
                0.0
            }
        }
        None => 0.0,
    };
    let root = agent.root(callback)?;
    let due = Instant::now() + Duration::from_secs_f64(delay / 1000.0);
    let scheduled = CLUSTER.with(|cell| {
        if let Some(ThreadCluster::Main(main)) = cell.borrow_mut().as_mut() {
            main.timers.push(ScheduledTimer {
                root,
                callback,
                due,
            });
            true
        } else {
            false
        }
    });
    if !scheduled {
        agent.unroot(root);
    }
    Ok(Value::UNDEFINED)
}

fn install_native_get_report_async(agent: &mut Agent) -> JsResult<()> {
    let global = agent.intrinsics.global;
    let host_key = agent.heap.key("$262")?;
    let host = agent.get(global, host_key)?;
    let Some(host_obj) = host.as_object() else {
        return Ok(());
    };
    let agent_key = agent.heap.key("agent")?;
    let agent_val = agent.get(host_obj, agent_key)?;
    let Some(agent_obj) = agent_val.as_object() else {
        return Ok(());
    };
    let key = agent.heap.key("getReportAsync")?;
    agent.define_method(agent_obj, key, agent_get_report_async, "getReportAsync", 0)?;
    let timeout_key = agent.heap.key("setTimeout")?;
    agent.define_method(agent_obj, timeout_key, agent_set_timeout, "setTimeout", 2)?;
    agent.define_method(global, timeout_key, agent_set_timeout, "setTimeout", 2)
}

fn install_worker_host_object(agent: &mut Agent) -> JsResult<()> {
    let host = agent.new_object()?;
    let agent_obj = agent.new_object()?;
    let key = agent.heap.key("receiveBroadcast")?;
    agent.define_method(
        agent_obj,
        key,
        agent_receive_broadcast,
        "receiveBroadcast",
        1,
    )?;
    let key = agent.heap.key("report")?;
    agent.define_method(agent_obj, key, agent_report, "report", 1)?;
    let key = agent.heap.key("sleep")?;
    agent.define_method(agent_obj, key, agent_sleep, "sleep", 1)?;
    let key = agent.heap.key("leaving")?;
    agent.define_method(agent_obj, key, agent_leaving, "leaving", 0)?;
    let key = agent.heap.key("monotonicNow")?;
    agent.define_method(agent_obj, key, agent_monotonic_now, "monotonicNow", 0)?;
    let key = agent.heap.key("agent")?;
    agent.create_data_property_or_throw(host, key, Value::object(agent_obj))?;
    let key = agent.heap.key("gc")?;
    agent.define_method(host, key, host_gc, "gc", 0)?;
    let global = agent.intrinsics.global;
    let key = agent.heap.key("global")?;
    agent.create_data_property_or_throw(host, key, Value::object(global))?;
    let key = agent.heap.key("$262")?;
    agent.define_property_or_throw(
        global,
        key,
        crate::runtime::PropertyDescriptor::data_with(Value::object(host), true, false, true),
    )
}

fn host_gc(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    agent.request_gc()?;
    Ok(Value::UNDEFINED)
}

/// The full `$262` host object (INTERPRETING.md): `global`, `createRealm`,
/// `detachArrayBuffer`, `evalScript`, `gc`, `IsHTMLDDA` and `agent`.
fn install_host_object(agent: &mut Agent) -> crate::runtime::JsResult<()> {
    fn detach(agent: &mut Agent, _: Value, args: &[Value]) -> crate::runtime::JsResult<Value> {
        let detached = args
            .first()
            .and_then(|v| v.as_object())
            .is_some_and(|buffer| agent.detach_array_buffer(buffer));
        if !detached {
            return agent.type_error("$262.detachArrayBuffer: not an ArrayBuffer");
        }
        Ok(Value::NULL)
    }
    /// `$262.createRealm()`: a new realm with its own `$262`.
    fn create_realm(agent: &mut Agent, _: Value, _: &[Value]) -> crate::runtime::JsResult<Value> {
        let realm = agent.create_realm()?;
        let previous = agent.enter_realm(realm);
        let installed = install_host_object(agent);
        let global = agent.intrinsics.global;
        let host = installed.and_then(|()| {
            let key = agent.heap.key("$262")?;
            agent.get(global, key)
        });
        agent.enter_realm(previous);
        host
    }
    /// `$262.IsHTMLDDA`: returns null for no argument or "".
    fn html_dda(_: &mut Agent, _: Value, _: &[Value]) -> crate::runtime::JsResult<Value> {
        Ok(Value::NULL)
    }
    let host = agent.new_object()?;
    let dda = agent.new_native_function(html_dda, "IsHTMLDDA", 0)?;
    agent.mark_html_dda(dda);
    let key = agent.heap.key("IsHTMLDDA")?;
    agent.create_data_property_or_throw(host, key, Value::object(dda))?;
    let key = agent.heap.key("createRealm")?;
    agent.define_method(host, key, create_realm, "createRealm", 0)?;
    let key = agent.heap.key("detachArrayBuffer")?;
    agent.define_method(host, key, detach, "detachArrayBuffer", 1)?;
    let key = agent.heap.key("evalScript")?;
    agent.define_method(host, key, eval_script, "evalScript", 1)?;
    let key = agent.heap.key("gc")?;
    agent.define_method(host, key, host_gc, "gc", 0)?;
    let agent_obj = agent.new_object()?;
    let key = agent.heap.key("start")?;
    agent.define_method(agent_obj, key, agent_start, "start", 1)?;
    let key = agent.heap.key("broadcast")?;
    agent.define_method(agent_obj, key, agent_broadcast, "broadcast", 2)?;
    let key = agent.heap.key("getReport")?;
    agent.define_method(agent_obj, key, agent_get_report, "getReport", 0)?;
    let key = agent.heap.key("sleep")?;
    agent.define_method(agent_obj, key, agent_sleep, "sleep", 1)?;
    let key = agent.heap.key("monotonicNow")?;
    agent.define_method(agent_obj, key, agent_monotonic_now, "monotonicNow", 0)?;
    let key = agent.heap.key("agent")?;
    agent.create_data_property_or_throw(host, key, Value::object(agent_obj))?;
    let global = agent.intrinsics.global;
    let key = agent.heap.key("global")?;
    agent.create_data_property_or_throw(host, key, Value::object(global))?;
    let key = agent.heap.key("$262")?;
    agent.define_property_or_throw(
        global,
        key,
        crate::runtime::PropertyDescriptor::data_with(Value::object(host), true, false, true),
    )
}

fn eval_script(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(text) = args.first().and_then(|value| value.as_string()) else {
        return agent.type_error("$262.evalScript expects script text");
    };
    let text = agent.heap.string(text);
    if text.len() > MAX_SOURCE_UNITS {
        return Err(agent.throw(ErrorKind::RangeError, "script source too long"));
    }
    let source = Source::from_utf16(text.units().collect(), MAX_SOURCE_UNITS)
        .expect("script source length checked");
    agent.evaluate_source(&source).map_err(|error| match error {
        EvalError::Throw(value) => Abrupt::Throw(value),
        EvalError::OutOfMemory | EvalError::Compile(CompileError::OutOfMemory) => {
            Abrupt::OutOfMemory
        }
        EvalError::Cancelled => Abrupt::Cancelled,
        EvalError::Parse(_) => agent.throw(ErrorKind::SyntaxError, &error.to_string()),
        EvalError::SourceTooLong | EvalError::Compile(_) => {
            agent.throw(ErrorKind::RangeError, &error.to_string())
        }
    })
}

/// What an async test printed through `$DONE`.
fn async_outcome(agent: &mut Agent) -> Result<(), String> {
    let printed = match agent.evaluate("print.out") {
        Ok(v) => agent.display(v),
        Err(error) => return Err(describe(agent, &error)),
    };
    if printed.lines().any(|l| l == "Test262:AsyncTestComplete") {
        return Ok(());
    }
    match printed
        .lines()
        .find_map(|l| l.strip_prefix("Test262:AsyncTestFailure:"))
    {
        Some(failure) => Err(format!("async failure: {failure}")),
        None => Err("the async test never called $DONE".to_owned()),
    }
}

/// The name of a thrown value's constructor, or of the error itself.
fn error_name(agent: &mut Agent, value: Value) -> String {
    let name_of = |agent: &mut Agent, holder: Value| -> Option<String> {
        let key = PropertyKey::String(agent.names.name);
        let name = agent.get_v(holder, key).ok()?;
        let id = name.as_string()?;
        Some(agent.heap.string(id).to_text())
    };
    if value.as_object().is_none() {
        return String::new();
    }
    let constructor = agent
        .heap
        .intern_str("constructor")
        .ok()
        .and_then(|key| agent.get_v(value, PropertyKey::String(key)).ok())
        .filter(|c| c.as_object().is_some());
    constructor
        .and_then(|c| name_of(agent, c))
        .or_else(|| name_of(agent, value))
        .unwrap_or_default()
}

fn describe(agent: &mut Agent, error: &EvalError) -> String {
    let text = match error {
        EvalError::Throw(value) => {
            let text = agent.to_string(*value).map_or_else(
                |_| "<unprintable>".to_owned(),
                |s| agent.heap.string(s).to_text(),
            );
            format!("threw {text}")
        }
        EvalError::Parse(ParseError::Syntax(e)) => format!("SyntaxError: {e}"),
        EvalError::Cancelled => "ran out of steps".to_owned(),
        other => other.to_string(),
    };
    // One line, bounded: reasons go into reports.
    let line = text.lines().next().unwrap_or_default();
    line.chars().take(160).collect()
}

/// Totals of [`execute_tree`].
#[derive(Clone, Debug, Default)]
pub struct ExecutionReport {
    /// Paths (relative to the checkout, `/` separators) that passed,
    /// sorted.
    pub passed: Vec<String>,
    /// Failing paths and their reasons, sorted by path.
    pub failed: Vec<(String, String)>,
    /// Paths that were not run and why, sorted by path.
    pub skipped: Vec<(String, &'static str)>,
}

/// Run every test file under `directory` (relative to the checkout at
/// `root`, such as `test/language`), in path order.
pub fn execute_tree(
    root: &Path,
    directory: &str,
    limits: RunLimits,
) -> io::Result<ExecutionReport> {
    execute_tree_with(root, directory, limits, false)
}

/// Run only tests flagged `module`, with a local static-module host.
pub fn execute_module_tree(
    root: &Path,
    directory: &str,
    limits: RunLimits,
) -> io::Result<ExecutionReport> {
    execute_tree_with(root, directory, limits, true)
}

fn execute_tree_with(
    root: &Path,
    directory: &str,
    limits: RunLimits,
    modules_only: bool,
) -> io::Result<ExecutionReport> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let root = root.canonicalize()?;
    let harness = Harness::load(&root)?;
    let mut files = Vec::new();
    walk(&root.join(directory), &mut files)?;
    let workers = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1)
        .min(files.len().max(1));
    if workers <= 1 || files.len() < 16 {
        let mut report = ExecutionReport::default();
        for path in &files {
            execute_tree_file(&root, path, &harness, limits, modules_only, &mut report)?;
        }
        return Ok(report);
    }
    let next = AtomicUsize::new(0);
    let results: Vec<io::Result<ExecutionReport>> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                scope.spawn(|| {
                    let mut local = ExecutionReport::default();
                    loop {
                        let idx = next.fetch_add(1, Ordering::Relaxed);
                        let Some(path) = files.get(idx) else {
                            break;
                        };
                        execute_tree_file(&root, path, &harness, limits, modules_only, &mut local)?;
                    }
                    Ok(local)
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("test262 worker thread panicked"))
            .collect()
    });
    let mut report = ExecutionReport::default();
    for part in results {
        let part = part?;
        report.passed.extend(part.passed);
        report.failed.extend(part.failed);
        report.skipped.extend(part.skipped);
    }
    report.passed.sort();
    report.failed.sort();
    report.skipped.sort();
    Ok(report)
}

fn execute_tree_file(
    root: &Path,
    path: &Path,
    harness: &Harness,
    limits: RunLimits,
    modules_only: bool,
    report: &mut ExecutionReport,
) -> io::Result<()> {
    let canonical = if modules_only {
        let canonical = path.canonicalize()?;
        if canonical.strip_prefix(root).is_err() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "module test is outside the checkout",
            ));
        }
        Some(canonical)
    } else {
        None
    };
    let text = std::fs::read_to_string(canonical.as_deref().unwrap_or(path))?;
    let Some(meta) = metadata(&text) else {
        return Ok(());
    };
    if modules_only && !meta.module {
        return Ok(());
    }
    let relative: Vec<String> = path
        .strip_prefix(root)
        .unwrap_or(path)
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    let relative = relative.join("/");
    let verdict = if !modules_only {
        execute_script(&text, &meta, harness, limits, Some((path, root)))
    } else if meta.unsupported() {
        Verdict::Skip("proposal")
    } else {
        let mode = TestMode::Module {
            path: canonical
                .as_deref()
                .expect("module paths were canonicalized"),
            root,
        };
        match std::panic::catch_unwind(|| execute_mode(&text, &meta, harness, limits, mode)) {
            Ok(Ok(())) => Verdict::Pass,
            Ok(Err(reason)) => Verdict::Fail(format!("module: {reason}")),
            Err(_) => Verdict::Fail("module: the engine panicked".into()),
        }
    };
    match verdict {
        Verdict::Pass => report.passed.push(relative),
        Verdict::Fail(reason) => report.failed.push((relative, reason)),
        Verdict::Skip(reason) => report.skipped.push((relative, reason)),
    }
    Ok(())
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<io::Result<_>>()?;
    entries.sort();
    for path in entries {
        if path.is_dir() {
            walk(&path, out)?;
        } else if path.extension().is_some_and(|e| e == "js")
            && !path.to_string_lossy().contains("_FIXTURE")
        {
            out.push(path);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn front_matter_flags_and_negative_phase_are_read() {
        let text = "/*---\nflags: [onlyStrict, module]\nnegative:\n  phase: parse\n  type: SyntaxError\nfeatures: [class-fields-private]\n---*/\n$DONOTEVALUATE();\n";
        let meta = metadata(text).unwrap();
        assert!(meta.module && meta.only_strict && meta.negative_parse && !meta.raw);
        assert_eq!(meta.features, ["class-fields-private"]);
        let runtime = "/*---\nnegative:\n  phase: runtime\n  type: Test262Error\nfeatures:\n  - BigInt\n---*/\n";
        let meta = metadata(runtime).unwrap();
        assert!(!meta.negative_parse);
        assert_eq!(meta.features, ["BigInt"]);
        assert!(metadata("no front matter").is_none());
    }

    const HARNESS: &[(&str, &str)] = &[
        (
            "assert.js",
            "var assert = { sameValue: function (a, b) { if (a !== b) throw new Test262Error(a + ' !== ' + b) } };",
        ),
        (
            "sta.js",
            "function Test262Error(message) { this.message = message } \
             Test262Error.prototype.toString = function () { return 'Test262Error: ' + this.message };",
        ),
        ("helper.js", "var helped = 7;"),
        (
            "doneprintHandle.js",
            "function $DONE(error) { print(error ? 'Test262:AsyncTestFailure:' + error : 'Test262:AsyncTestComplete') }",
        ),
    ];

    fn verdict(text: &str) -> Verdict {
        let meta = metadata(text).expect("front matter");
        let harness = Harness::from_files(HARNESS.iter().copied());
        let limits = RunLimits {
            heap_bytes: 8 << 20,
            steps: 10_000,
        };
        execute(text, &meta, &harness, limits)
    }

    #[test]
    fn execution_follows_the_metadata() {
        assert_eq!(
            verdict("/*---\n---*/\nassert.sameValue(1 + 1, 2);"),
            Verdict::Pass
        );
        assert_eq!(
            verdict("/*---\n---*/\nassert.sameValue(1, 2);"),
            Verdict::Fail("sloppy: threw Test262Error: 1 !== 2".into())
        );
        // Both modes run: `this` is the global object only in sloppy code.
        assert_eq!(
            verdict("/*---\n---*/\nassert.sameValue((function () { return this })(), undefined);"),
            Verdict::Fail("sloppy: threw Test262Error: [object Object] !== undefined".into())
        );
        assert_eq!(
            verdict(
                "/*---\nflags: [onlyStrict]\n---*/\nassert.sameValue((function () { return this })(), undefined);"
            ),
            Verdict::Pass
        );
        assert!(matches!(
            verdict("/*---\nflags: [noStrict]\n---*/\nwith ({}) {}"),
            Verdict::Pass
        ));
        // Includes are loaded; a missing one fails the test.
        assert_eq!(
            verdict("/*---\nincludes: [helper.js]\n---*/\nassert.sameValue(helped, 7);"),
            Verdict::Pass
        );
        assert_eq!(
            verdict("/*---\nincludes:\n  - nope.js\n---*/\n1;"),
            Verdict::Fail("sloppy: harness file nope.js is missing".into())
        );
        // Raw tests run without the harness.
        assert!(matches!(
            verdict("/*---\nflags: [raw]\n---*/\nassert.sameValue(1, 1);"),
            Verdict::Fail(reason) if reason.starts_with("raw: threw ReferenceError")
        ));
    }

    #[test]
    fn negative_tests_need_the_named_error_in_the_named_phase() {
        assert_eq!(
            verdict("/*---\nnegative:\n  phase: parse\n  type: SyntaxError\n---*/\nvar 1;"),
            Verdict::Pass
        );
        assert!(matches!(
            verdict("/*---\nnegative:\n  phase: parse\n  type: SyntaxError\n---*/\nvar x;"),
            Verdict::Fail(reason) if reason.contains("must throw SyntaxError")
        ));
        assert_eq!(
            verdict(
                "/*---\nnegative:\n  phase: runtime\n  type: Test262Error\n---*/\nthrow new Test262Error('x');"
            ),
            Verdict::Pass
        );
        assert_eq!(
            verdict("/*---\nnegative:\n  phase: runtime\n  type: TypeError\n---*/\nnull.x;"),
            Verdict::Pass
        );
        assert!(matches!(
            verdict("/*---\nnegative:\n  phase: runtime\n  type: RangeError\n---*/\nnull.x;"),
            Verdict::Fail(reason) if reason.contains("must throw RangeError in the Runtime phase")
        ));
        // A parse error is not a runtime error.
        assert!(matches!(
            verdict("/*---\nnegative:\n  phase: runtime\n  type: SyntaxError\n---*/\nvar 1;"),
            Verdict::Fail(_)
        ));
    }

    #[test]
    fn eval_script_uses_global_script_declarations_and_exact_utf16() {
        assert_eq!(
            verdict(
                r#"/*---
---*/
function run() {
  let local = 1;
  assert.sameValue($262.evalScript('var globalVar = 2; let globalLexical = 3; typeof local'), 'undefined');
}
run();
assert.sameValue(globalVar, 2);
assert.sameValue(globalLexical, 3);
assert.sameValue(Object.getOwnPropertyDescriptor(globalThis, 'globalVar').configurable, false);
assert.sameValue($262.evalScript("'" + String.fromCharCode(0xD800) + "'").charCodeAt(0), 0xD800);
const sentinel = {};
let thrown;
try { $262.evalScript('throw sentinel'); } catch (e) { thrown = e; }
assert.sameValue(thrown, sentinel);
let duplicate;
try { $262.evalScript('let globalLexical;'); } catch (e) { duplicate = e; }
assert.sameValue(duplicate.constructor, SyntaxError);
Object.defineProperty(globalThis, 'blocked', { value: 1, writable: true });
let blockedError;
try { $262.evalScript('var untouched; let lexicalUntouched; function blocked() {}'); }
catch (e) { blockedError = e; }
assert.sameValue(blockedError.constructor, TypeError);
assert.sameValue('untouched' in globalThis, false);
assert.sameValue($262.evalScript('let lexicalUntouched = 4; lexicalUntouched'), 4);
let setterCalls = 0;
Object.defineProperty(globalThis, 'replaceable', { configurable: true, set() { setterCalls++; } });
assert.sameValue($262.evalScript('function replaceable() { return 1 } function replaceable() { return 2 } replaceable()'), 2);
assert.sameValue(setterCalls, 0);
assert.sameValue(Object.getOwnPropertyDescriptor(globalThis, 'replaceable').configurable, false);
"#,
            ),
            Verdict::Pass
        );
        assert_eq!(
            verdict(
                "/*---\nnegative:\n  phase: runtime\n  type: SyntaxError\n---*/\n$262.evalScript('var 1');"
            ),
            Verdict::Pass
        );
    }

    #[test]
    fn limits_and_skips_are_reported() {
        assert_eq!(
            verdict("/*---\n---*/\nfor (;;) {}"),
            Verdict::Fail("sloppy: ran out of steps".into())
        );
        // The heap limit ends a test that allocates without bound.
        assert_eq!(
            verdict("/*---\n---*/\nvar s = 'x'; for (var i = 0; i < 60; i++) s += s;"),
            Verdict::Fail("sloppy: out of memory".into())
        );
        assert_eq!(
            verdict("/*---\nflags: [module]\n---*/\n1;"),
            Verdict::Skip("module")
        );
        // Async tests finish through `$DONE` once the jobs have run.
        assert_eq!(
            verdict(
                "/*---\nflags: [async]\n---*/\nPromise.resolve(1).then(function () { $DONE() });"
            ),
            Verdict::Pass
        );
        assert_eq!(
            verdict("/*---\nflags: [async]\n---*/\nPromise.reject('no').catch($DONE);"),
            Verdict::Fail("sloppy: async failure: no".into())
        );
        assert_eq!(
            verdict("/*---\nflags: [async]\n---*/\n1;"),
            Verdict::Fail("sloppy: the async test never called $DONE".into())
        );
        assert_eq!(
            verdict("/*---\nfeatures: [decorators]\n---*/\n1;"),
            Verdict::Skip("proposal")
        );
    }

    #[test]
    fn modes_follow_the_flags() {
        let limits = ParseLimits::default();
        let both = Metadata::default();
        assert_eq!(run("var x = 1;", &both, &limits), Outcome::Pass);
        // `with` parses sloppy but not strict.
        assert!(matches!(
            run("with (a) b;", &both, &limits),
            Outcome::UnexpectedFailure("strict", _)
        ));
        let sloppy = Metadata {
            no_strict: true,
            ..Metadata::default()
        };
        assert_eq!(run("with (a) b;", &sloppy, &limits), Outcome::Pass);
        let negative = Metadata {
            negative_parse: true,
            ..Metadata::default()
        };
        assert_eq!(run("var 1;", &negative, &limits), Outcome::Pass);
        assert_eq!(
            run("var x;", &negative, &limits),
            Outcome::UnexpectedSuccess("sloppy")
        );
    }
}
