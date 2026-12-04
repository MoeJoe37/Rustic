//! PERF-12 (`perf.startup`): the script code cache of the real script
//! loading path ([`Agent::evaluate_source`] with [`Agent::set_code_cache`]).
//! A script found in the cache must behave exactly as the same script
//! compiled afresh, entries must stay within their partition, and the
//! cache must stay within its bounds.

use std::cell::RefCell;
use std::rc::Rc;

use rustic_js::runtime::Agent;
use rustic_js::{CodeCache, CodeCacheLimits};

fn shared(limits: CodeCacheLimits) -> Rc<RefCell<CodeCache>> {
    Rc::new(RefCell::new(CodeCache::new(limits)))
}

fn agent_with(cache: &Rc<RefCell<CodeCache>>, partition: &str) -> Agent {
    let mut agent = Agent::new().expect("an agent");
    agent.set_code_cache(Some((Rc::clone(cache), partition)));
    agent
}

fn show(agent: &mut Agent, source: &str) -> String {
    match agent.evaluate(source) {
        Ok(value) => agent.display(value),
        Err(e) => format!("error: {e}"),
    }
}

fn workloads() -> Vec<(String, String)> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("benchmarks");
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .expect("the corpus")
        .map(|e| e.expect("an entry").path())
        .filter(|p| p.extension().is_some_and(|e| e == "js"))
        .collect();
    files.sort();
    files
        .into_iter()
        .map(|p| {
            let text = std::fs::read_to_string(&p).expect("a workload");
            (p.display().to_string(), text)
        })
        .collect()
}

/// Scripts that exercise what a template must carry: nested functions,
/// closures, classes, generators, async functions, BigInt and string
/// constants, regular expressions, tagged templates, block scopes,
/// exception handlers, mapped arguments and global declarations.
const PROGRAMS: &[&str] = &[
    "var big = 12345678901234567890123n * 3n; let s = 'caf\\u00e9 \\ud83d\\ude00';
     function outer(a, b) { arguments[0] = 7; return function inner() { return a + b; }; }
     class K { #x = 1; static y = 2; get x() { return this.#x; } m() { return K.y + this.x; } }
     function* g() { yield 1; yield* [2, 3]; } async function af() { return 4; }
     var out = [String(big), s.length, outer(1, 2)(), new K().m(), [...g()].join('')];
     { let block = 5; out.push(block); } try { null.x; } catch (e) { out.push(e.constructor.name); }
     out.push(/a+b/gi.test('xAAB'), String.raw`a\\n${1 + 1}`, typeof af());
     out.join('|')",
    "var counter = 0; function tag(strings) { return strings; } var seen = [];
     for (var i = 0; i < 2; i++) seen.push(tag`x${i}y`); counter += seen[0] === seen[1] ? 1 : 0;
     label: for (var j = 0; j < 3; j++) { switch (j) { case 1: continue label; default: counter += j; } }
     counter + ':' + Object.isFrozen(seen[0])",
];

#[test]
fn a_cached_script_runs_as_the_same_script_compiled_afresh() {
    let cache = shared(CodeCacheLimits::default());
    let mut sources: Vec<(String, String)> = PROGRAMS
        .iter()
        .enumerate()
        .map(|(i, p)| (format!("program {i}"), p.to_string()))
        .collect();
    sources.extend(workloads());
    for (name, source) in &sources {
        let mut fresh = Agent::new().expect("an agent");
        let expected = show(&mut fresh, source);
        assert!(!expected.starts_with("error"), "{name}: {expected}");
        // The first load fills the cache, the second (another agent of the
        // same partition) is served from it.
        let mut first = agent_with(&cache, "https://a.example");
        assert_eq!(show(&mut first, source), expected, "{name} (miss)");
        let hits = cache.borrow().stats().hits;
        let mut second = agent_with(&cache, "https://a.example");
        assert_eq!(show(&mut second, source), expected, "{name} (hit)");
        assert_eq!(
            cache.borrow().stats().hits,
            hits + 1,
            "{name} was not found"
        );
        if source.contains("function run(") {
            let a = show(&mut fresh, "run(500)");
            assert_eq!(show(&mut second, "run(500)"), a, "{name}: run(500)");
        }
    }
}

#[test]
fn a_cached_script_evaluated_twice_gets_fresh_template_objects() {
    let cache = shared(CodeCacheLimits::default());
    let mut agent = agent_with(&cache, "p");
    let src = "var prev = typeof t === 'undefined' ? null : t;
               var t = (function (s) { return s; })`one${0}two`; prev === t";
    assert_eq!(show(&mut agent, src), "false");
    // Each evaluation of a Script is a new parse, so a new template object.
    assert_eq!(show(&mut agent, src), "false");
    assert_eq!(cache.borrow().stats().hits, 1);
}

#[test]
fn entries_are_found_only_by_their_own_partition_and_fast_path_setting() {
    let cache = shared(CodeCacheLimits::default());
    let src = PROGRAMS[1];
    show(&mut agent_with(&cache, "https://a.example"), src);
    show(&mut agent_with(&cache, "https://b.example"), src);
    assert_eq!(cache.borrow().stats().hits, 0, "another partition hit");
    assert_eq!(cache.borrow().len(), 2);
    let mut slow = agent_with(&cache, "https://a.example");
    slow.set_fast_paths(false);
    show(&mut slow, src);
    assert_eq!(cache.borrow().stats().hits, 0, "the reference path hit");
    show(&mut agent_with(&cache, "https://b.example"), src);
    assert_eq!(cache.borrow().stats().hits, 1);
    cache.borrow_mut().clear_partition("https://b.example");
    assert_eq!(cache.borrow().len(), 2);
    show(&mut agent_with(&cache, "https://b.example"), src);
    assert_eq!(cache.borrow().stats().hits, 1);
}

#[test]
fn the_cache_stays_within_its_bounds() {
    let limits = CodeCacheLimits {
        max_entries: 3,
        max_bytes: 1 << 20,
        max_entry_bytes: 1 << 20,
        min_source_units: 16,
    };
    let cache = shared(limits);
    let mut agent = agent_with(&cache, "p");
    for i in 0..10 {
        agent
            .evaluate(&format!("var x{i} = function () {{ return {i}; }}; x{i}()"))
            .expect("runs");
        assert!(cache.borrow().len() <= 3);
    }
    let stats = cache.borrow().stats();
    assert_eq!(stats.inserts, 10);
    assert_eq!(stats.evictions, 7);
    // The least recently used entry goes first: touch x7, add one more,
    // and x7 survives while x8 goes.
    agent
        .evaluate("var x7 = function () { return 7; }; x7()")
        .expect("runs");
    assert_eq!(cache.borrow().stats().hits, 1);
    agent
        .evaluate("var x10 = function () { return 10; }; x10()")
        .expect("runs");
    agent
        .evaluate("var x7 = function () { return 7; }; x7()")
        .expect("runs");
    assert_eq!(cache.borrow().stats().hits, 2);
    agent
        .evaluate("var x8 = function () { return 8; }; x8()")
        .expect("runs");
    assert_eq!(cache.borrow().stats().hits, 2);

    // Byte bound: a tiny budget rejects what does not fit.
    let tiny = shared(CodeCacheLimits {
        max_bytes: 64,
        ..limits
    });
    agent_with(&tiny, "p")
        .evaluate("var y = function () { return 'a longer string constant'; }; y()")
        .expect("runs");
    assert!(tiny.borrow().is_empty());
    assert_eq!(tiny.borrow().stats().rejected, 1);
    assert!(tiny.borrow().bytes() <= 64);
}

#[test]
fn short_scripts_and_failing_scripts_are_not_kept() {
    let cache = shared(CodeCacheLimits::default());
    let mut agent = agent_with(&cache, "p");
    agent.evaluate("1 + 1").expect("runs");
    assert!(
        agent
            .evaluate("this is not javascript at all, but it is long enough to be cached")
            .is_err()
    );
    assert!(cache.borrow().is_empty());
    // A script that compiles but throws is still kept: the code is fine.
    let src = "function thrower() { throw new Error('boom'); } /* padding */ thrower()";
    assert!(agent.evaluate(src).is_err());
    assert!(agent_with(&cache, "p").evaluate(src).is_err());
    assert_eq!(cache.borrow().stats().hits, 1);
}
