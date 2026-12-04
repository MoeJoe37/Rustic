//! Startup costs (PERF-12, `perf.startup`): realm creation (copied from
//! the per-thread realm snapshot, and built from scratch), and loading a
//! classic script compiled afresh, through a cold code cache (a miss that
//! also stores the script) and through a warm one (a hit).
//!
//! ```text
//! cargo run --release -p rustic-js --example startup_bench -- [--runs K]
//! ```
//!
//! Each load runs [`Agent::evaluate_source`] in a fresh agent and is timed
//! alone (agent creation excluded), so the times include running the
//! script's top level. Scripts are the JS-09 corpus concatenated and three
//! real WPT support libraries from the CLI's fixtures (`testharness.js`,
//! `wasm-module-builder.js`, `dom/common.js`). Times come from the host's
//! monotonic clock and describe this machine only.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::time::Instant;

use rustic_js::runtime::{Agent, DEFAULT_HEAP_BYTES};
use rustic_js::{CodeCache, Source};

fn median(mut values: Vec<f64>) -> f64 {
    values.sort_by(f64::total_cmp);
    values[values.len() / 2]
}

/// Milliseconds one load of `source` takes in a fresh agent, with `cache`
/// attached if given; the completion is checked against `expected`.
fn load(
    source: &Source,
    cache: Option<&Rc<RefCell<CodeCache>>>,
    expected: &mut Option<String>,
) -> f64 {
    let mut agent = Agent::new().expect("an agent");
    if let Some(cache) = cache {
        agent.set_code_cache(Some((Rc::clone(cache), "https://bench.example")));
    }
    let start = Instant::now();
    let result = agent.evaluate_source(source);
    let elapsed = start.elapsed().as_secs_f64() * 1e3;
    let shown = match result {
        Ok(value) => agent.display(value),
        Err(e) => format!("error: {e}"),
    };
    match expected {
        Some(first) => assert_eq!(*first, shown, "a cached load behaved differently"),
        None => *expected = Some(shown),
    }
    elapsed
}

fn main() {
    let mut runs = 15_usize;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--runs" {
            runs = args.next().and_then(|v| v.parse().ok()).unwrap_or(runs);
        }
    }
    let runs = runs.max(1);

    let realm: Vec<f64> = (0..runs.max(30))
        .map(|_| {
            let start = Instant::now();
            let agent = Agent::new().expect("an agent");
            let elapsed = start.elapsed().as_secs_f64() * 1e3;
            drop(agent);
            elapsed
        })
        .collect();
    println!(
        "realm creation (Agent::new, copied from the realm snapshot): median {:.3} ms",
        median(realm)
    );
    let built: Vec<f64> = (0..runs.max(30))
        .map(|_| {
            let start = Instant::now();
            let agent = Agent::with_fresh_realm(DEFAULT_HEAP_BYTES).expect("an agent");
            let elapsed = start.elapsed().as_secs_f64() * 1e3;
            drop(agent);
            elapsed
        })
        .collect();
    println!(
        "realm creation (Agent::with_fresh_realm, built): median {:.3} ms",
        median(built)
    );

    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut corpus: Vec<_> = std::fs::read_dir(crate_dir.join("benchmarks"))
        .expect("the corpus")
        .map(|e| e.expect("an entry").path())
        .filter(|p| p.extension().is_some_and(|e| e == "js"))
        .collect();
    corpus.sort();
    let mut scripts = vec![(
        "js09-corpus".to_owned(),
        corpus
            .iter()
            .map(|p| {
                format!(
                    "(function () {{ {} }})();\n",
                    std::fs::read_to_string(p).expect("a workload")
                )
            })
            .collect::<String>(),
    )];
    let wpt = crate_dir.join("../rustic-cli/tests/fixtures/wpt-web/upstream");
    for (name, rel) in [
        ("testharness.js", "resources/testharness.js"),
        (
            "wasm-module-builder.js",
            "wasm/jsapi/wasm-module-builder.js",
        ),
        ("dom/common.js", "dom/common.js"),
    ] {
        if let Ok(text) = std::fs::read_to_string(wpt.join(rel)) {
            scripts.push((name.to_owned(), text));
        }
    }

    println!("{runs} runs each; milliseconds, median");
    println!(
        "{:<24} {:>9} {:>11} {:>11} {:>11} {:>8}  completion",
        "script", "KiB", "no cache", "cache miss", "cache hit", "speedup"
    );
    for (name, text) in scripts {
        let source =
            Source::from_str_limited(&text, rustic_js::MAX_SOURCE_UNITS).expect("a source");
        let mut expected = None;
        let plain: Vec<f64> = (0..runs)
            .map(|_| load(&source, None, &mut expected))
            .collect();
        let miss: Vec<f64> = (0..runs)
            .map(|_| {
                let cache = Rc::new(RefCell::new(CodeCache::default()));
                load(&source, Some(&cache), &mut expected)
            })
            .collect();
        let warm = Rc::new(RefCell::new(CodeCache::default()));
        load(&source, Some(&warm), &mut expected);
        let hit: Vec<f64> = (0..runs)
            .map(|_| load(&source, Some(&warm), &mut expected))
            .collect();
        assert_eq!(
            warm.borrow().stats().hits,
            runs as u64,
            "{name}: not served from the cache"
        );
        let (plain, miss, hit) = (median(plain), median(miss), median(hit));
        let shown = expected.unwrap_or_default();
        println!(
            "{:<24} {:>9.1} {:>11.3} {:>11.3} {:>11.3} {:>7.2}x  {}",
            name,
            text.len() as f64 / 1024.0,
            plain,
            miss,
            hit,
            plain / hit,
            shown.chars().take(40).collect::<String>()
        );
    }
}
