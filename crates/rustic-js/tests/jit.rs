//! PERF-03: the baseline JIT tier produces exactly the interpreter's
//! results. Every program runs interpreted and with the baseline tier at a
//! low tier-up threshold; results (or thrown errors) must match, and the
//! JIT must actually have run. On a platform without a JIT (ADR 0117) the
//! tier stays off and these tests check nothing.

use rustic_js::runtime::{Agent, Value};
use rustic_js::{EvalError, JitConfig, JitStats, JitTier};

fn describe(agent: &mut Agent, result: Result<Value, EvalError>) -> String {
    match result {
        Ok(value) => agent.display(value),
        Err(EvalError::Throw(value)) => match agent.to_string(value) {
            Ok(s) => format!("!{}", agent.heap.string(s).to_text()),
            Err(_) => "!<unprintable>".into(),
        },
        Err(other) => format!("!!{other:?}"),
    }
}

fn baseline() -> JitConfig {
    JitConfig {
        tier: JitTier::Baseline,
        baseline_after: 1,
        ..JitConfig::default()
    }
}

/// Both tiers, with low thresholds so short programs reach optimized
/// code (PERF-04).
fn optimizing() -> JitConfig {
    JitConfig {
        tier: JitTier::Optimizing,
        baseline_after: 1,
        optimize_after: 40,
    }
}

/// Run `source` (and then `call`, if any) under `config`.
fn run(source: &str, call: Option<&str>, config: JitConfig) -> (String, JitStats) {
    let mut agent = Agent::new().expect("agent");
    agent.set_jit(config);
    let mut result = agent.evaluate(source);
    if let (Ok(_), Some(call)) = (&result, call) {
        result = agent.evaluate(call);
    }
    let shown = describe(&mut agent, result);
    (shown, agent.jit_stats())
}

fn jit_available() -> bool {
    let mut agent = Agent::new().expect("agent");
    agent.set_jit(baseline());
    agent.jit_config().tier != JitTier::Off
}

/// Compare the baseline tier with the interpreter; returns the stats of
/// the baseline run.
fn differential(source: &str, call: Option<&str>) -> JitStats {
    let (expected, _) = run(source, call, JitConfig::default());
    let (compiled, stats) = run(source, call, baseline());
    assert_eq!(compiled, expected, "baseline differs on:\n{source}");
    stats
}

const CORPUS: &[&str] = &[
    // Numbers and loops.
    "let s = 0; for (let i = 0; i < 5000; i++) { s += i * i; } s",
    "var s = 0; for (var i = 0; i < 3000; i++) { s = (s + i * 7) % 1000003; } s",
    "let x = 1; for (let i = 0; i < 2000; i++) { x = (x * 31 + i) | 0; } x",
    "let a = 0, b = 1; for (let i = 0; i < 1000; i++) { let t = a + b; a = b; b = t; } a",
    "let r = 0; for (let i = -50; i < 50; i++) { r += (i >> 2) ^ (i << 3) ^ (i >>> 28); } r",
    "let f = 0.5; for (let i = 0; i < 1000; i++) { f = f * 1.0001 + 1 / (i + 1); } f",
    "let n = 0; for (let i = 0; i < 1000; i++) { if (i % 3 === 0 || i % 5 === 0) n += i; } n",
    "let s = 0; let i = 0; while (true) { if (++i > 999) break; if (i & 1) continue; s -= i; } s",
    "let z = 0; for (let i = 0; i < 100; i++) { z += -i; z = -z; } [z, 1/-0, 0 * -1]",
    "let m = 0; for (let i = 0; i < 300; i++) { m = Math.max(m, (i * 37) % 101); } m",
    "let q = 0; for (let i = 0; i < 200; i++) { q += i / 3; q -= Math.floor(q); } q.toFixed(6)",
    "let w = 0; do { w += 3; } while (w < 1000); w",
    "let c = 0; for (let i = 0; i < 100; i++) for (let j = 0; j < 100; j++) c += (i ^ j) & 1; c",
    "let x = 2 ** 10; for (let i = 0; i < 50; i++) x = x ** 1; x",
    "let s = 0; for (let i = 0; i < 100; i++) { s += i % -7; s += -i % 7; s += i % 0.5; } s",
    "let v = 1e300; for (let i = 0; i < 10; i++) v *= 10; [v, -v, v - v, (v - v) | 0]",
    "let t = 0; for (let i = 0; i < 100; i++) t += ~i + !i + !!i + +true; t",
    "let u = 0; for (let i = 0; i < 64; i++) { u += 1 << i; u |= 0; } u",
    "let k = 0; for (let i = 0; i < 70; i++) { k += (2 ** 31 + i) | 0; k += (2 ** 32 + i) >>> 0; } k",
    // Mixed types: strings, booleans, null, undefined, objects.
    "let s = ''; for (let i = 0; i < 300; i++) { s += i % 10; } s.length + s.slice(0, 12)",
    "let s = 0; for (let i = 0; i < 300; i++) { s += i < 150 ? i : '' + i; } s.length",
    "let o = {n: 0}; for (let i = 0; i < 1000; i++) { o.n = o.n + i; } o.n",
    "let a = []; for (let i = 0; i < 1000; i++) { a[i] = i * 2; } let t = 0; for (let i = 0; i < a.length; i++) t += a[i]; t",
    "let a = [1, 2, 3]; let t = 0; for (let i = 0; i < 300; i++) t += a[i % 4] | 0; t",
    "let r = []; for (let i = 0; i < 20; i++) r.push(i == '3', i === 3, null == undefined, i != null); r.join()",
    "let x = null; let n = 0; for (let i = 0; i < 100; i++) { n += x ?? i; x = i % 2 ? null : undefined; } n",
    "let n = 0; for (let i = 0; i < 100; i++) { const v = i % 3 ? {} : null; if (v) n++; } n",
    "let b = 0; for (let i = 0; i < 100; i++) { b += true + i; b += undefined | 0; b += null + 1; } b",
    "let t = 0; for (let i = 0; i < 100; i++) t += ({valueOf() { return i; }}) * 2; t",
    "let t = 0n; for (let i = 0n; i < 100n; i++) t += i * i; String(t)",
    "let s = 0; for (let i = 0; i < 100; i++) { s += [i] * 1 + +'' + -'3'; } s",
    // Functions, closures, recursion, calls in loops.
    "function fib(n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); } fib(20)",
    "function sq(x) { return x * x; } let t = 0; for (let i = 0; i < 2000; i++) t += sq(i); t",
    "function add(a, b) { return a + b; } let t = 0; for (let i = 0; i < 2000; i++) t = add(t, i); t",
    "function mk() { let c = 0; return () => ++c; } let f = mk(); let t = 0; for (let i = 0; i < 1000; i++) t += f(); t",
    "let g = 0; function bump(n) { g += n; return g; } for (let i = 0; i < 500; i++) bump(i); g",
    "function f(a, b) { return a === undefined ? -1 : a + (b | 0); } let t = 0; for (let i = 0; i < 300; i++) t += f(i) + f() + f(i, i, i); t",
    "function poly(x) { return x + 1; } let r = []; for (let i = 0; i < 300; i++) r.push(poly(i % 2 ? i : 's')); r.slice(-4).join()",
    "let fns = [x => x + 1, x => x * 2]; let t = 0; for (let i = 0; i < 400; i++) t += fns[i & 1](i); t",
    "function ack(m, n) { return m === 0 ? n + 1 : n === 0 ? ack(m - 1, 1) : ack(m - 1, ack(m, n - 1)); } ack(2, 3)",
    "function tri(n) { let s = 0; for (let i = 1; i <= n; i++) s += i; return s; } let t = 0; for (let k = 0; k < 200; k++) t += tri(k); t",
    "class P { constructor(x) { this.x = x; } get d() { return this.x * 2; } } let t = 0; for (let i = 0; i < 300; i++) t += new P(i).d; t",
    "function* g() { for (let i = 0; i < 100; i++) yield i * i; } let t = 0; for (const v of g()) t += v; t",
    "async function a() { let t = 0; for (let i = 0; i < 100; i++) t += await i; return t; } let out; a().then(v => out = v); out",
    // Exceptions thrown from JIT code and caught.
    "let n = 0; for (let i = 0; i < 300; i++) { try { if (i % 7 === 0) throw i; n += i; } catch (e) { n -= e; } } n",
    "let n = 0; for (let i = 0; i < 100; i++) { try { n += i < 90 ? i : undefined.x; } catch (e) { n += 1000; } } n",
    "function t(i) { if (i > 250) null.f; return i; } let s = 0; try { for (let i = 0; i < 300; i++) s += t(i); } catch (e) { s = -s; } s",
    "let s = 0; for (let i = 0; i < 100; i++) { try { s += Symbol() + 1; } catch (e) { s += 1; } } s",
    "let x = 0; try { for (let i = 0; i < 100; i++) { x += i; if (i == 50) { y; } } } catch (e) { x = String(e).slice(0, 14) + x; } x",
    "for (let i = 0; i < 100; i++) { if (i == 60) { let q = q2 + 1; let q2; } } 'ok'",
    "const k = 1; let n = 0; try { for (let i = 0; i < 100; i++) { n += k; if (i == 70) k = 2; } } catch (e) { n += 0.5; } n",
    // Environments: captured variables written in loops.
    "let c = 0; let inc = () => c; for (let i = 0; i < 1000; i++) { c = c + 2; } c + inc()",
    "function o() { let a = 0; for (let i = 0; i < 500; i++) { a += i; (() => a)(); } return a; } o()",
    "var gs = 0; for (var i = 0; i < 1000; i++) { gs = gs + i; } gs",
    "let fs = []; for (let i = 0; i < 10; i++) fs.push(() => i); fs.map(f => f()).join()",
];

#[test]
fn tiers_match_the_interpreter_on_the_corpus() {
    if !jit_available() {
        return;
    }
    let mut ran_baseline = 0;
    for source in CORPUS {
        if differential(source, None).baseline_entries > 0 {
            ran_baseline += 1;
        }
    }
    // The JIT really runs: (nearly) every program enters baseline code.
    assert!(ran_baseline >= CORPUS.len() - 2, "{ran_baseline}");
}

#[test]
fn tiers_match_the_interpreter_on_the_benchmark_corpus() {
    if !jit_available() {
        return;
    }
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("benchmarks");
    let mut names: Vec<_> = std::fs::read_dir(&dir)
        .expect("benchmarks")
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "js"))
        .collect();
    names.sort();
    assert!(names.len() >= 5);
    for path in names {
        let source = std::fs::read_to_string(&path).expect("benchmark");
        let base = differential(&source, Some("run(40)"));
        assert!(base.baseline_entries > 0, "{}", path.display());
    }
}

#[test]
fn hot_code_reaches_the_baseline_tier() {
    if !jit_available() {
        return;
    }
    let source = "function k(n) { let s = 0; for (let i = 0; i < n; i++) s += i & 7; return s; } let t = 0; for (let j = 0; j < 50; j++) t += k(100); t";
    let base = differential(source, None);
    assert!(base.baseline_compiles >= 1);
    assert!(base.baseline_entries > 10);
}

#[test]
fn a_step_budget_still_cancels_jit_loops() {
    if !jit_available() {
        return;
    }
    let mut agent = Agent::new().expect("agent");
    agent.set_jit(baseline());
    agent.set_step_budget(Some(10_000));
    let result = agent.evaluate("let i = 0; while (true) { i = i + 1; }");
    assert!(matches!(result, Err(EvalError::Cancelled)));
}

#[test]
fn collections_during_jit_loops_keep_values() {
    if !jit_available() {
        return;
    }
    // Strings made by hooks live only in the frame copy until the code
    // returns; the loop safe points must see them in the frame.
    let source = "let keep = []; let s = ''; for (let i = 0; i < 200000; i++) { s = 'k' + i; if (i % 1000 == 0) keep.push(s); } keep.join().length + s";
    differential(source, None);
    let mut agent = Agent::new().expect("agent");
    agent.set_jit(baseline());
    let value = agent.evaluate(source).expect("runs");
    assert!(agent.heap.collections() > 0, "the loop collected");
    assert!(agent.jit_stats().baseline_entries > 100);
    assert_eq!(agent.display(value), "1486k199999");
}

/// Compare the optimizing tier with the interpreter; returns the stats of
/// the optimizing run.
fn differential_optimizing(source: &str, call: Option<&str>) -> JitStats {
    let (expected, _) = run(source, call, JitConfig::default());
    let (compiled, stats) = run(source, call, optimizing());
    assert_eq!(compiled, expected, "optimizing tier differs on:\n{source}");
    stats
}

#[test]
fn the_optimizing_tier_matches_the_interpreter_on_the_corpus() {
    if !jit_available() {
        return;
    }
    let mut optimized = 0;
    for source in CORPUS {
        if differential_optimizing(source, None).optimized_entries > 0 {
            optimized += 1;
        }
    }
    // Programs with long loops or many calls reach optimized code.
    assert!(optimized >= 8, "{optimized}");
}

#[test]
fn the_optimizing_tier_matches_the_interpreter_on_the_benchmark_corpus() {
    if !jit_available() {
        return;
    }
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("benchmarks");
    let mut names: Vec<_> = std::fs::read_dir(&dir)
        .expect("benchmarks")
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "js"))
        .collect();
    names.sort();
    for path in names {
        let source = std::fs::read_to_string(&path).expect("benchmark");
        differential_optimizing(&source, Some("run(40)"));
    }
}

#[test]
fn hot_loops_enter_optimized_code_by_on_stack_replacement() {
    if !jit_available() {
        return;
    }
    // One long-running top-level loop: the function is never called
    // again, so optimized code can only be entered at the loop header.
    let source = "let s = 0; for (let i = 0; i < 200000; i++) { s = (s + i * 3) % 1000003; } s";
    let stats = differential_optimizing(source, None);
    assert!(stats.optimized_compiles >= 1, "{stats:?}");
    assert!(stats.osr_entries >= 1, "{stats:?}");
}

#[test]
fn a_type_change_deoptimizes_and_the_function_is_reoptimized() {
    if !jit_available() {
        return;
    }
    // `add` is optimized for Numbers, then sees strings: guards fail, the
    // interpreter takes over at the exact op, and after repeated failures
    // the optimized code is thrown away and rebuilt with the new feedback.
    let source = "function add(a, b) { let t = 0; for (let i = 0; i < 50; i++) t = t + a + b; return t; } \
        let r = []; for (let k = 0; k < 400; k++) r.push(k < 200 ? add(k, 1) : add('x', k)); \
        r.slice(195, 205).join()";
    let stats = differential_optimizing(source, None);
    assert!(stats.optimized_compiles >= 1, "{stats:?}");
    assert!(stats.deoptimizations >= 1, "{stats:?}");
    assert!(stats.invalidations >= 1, "{stats:?}");
    assert!(stats.optimized_compiles >= 2, "{stats:?}");
}

#[test]
fn a_step_budget_still_cancels_optimized_loops() {
    if !jit_available() {
        return;
    }
    let mut agent = Agent::new().expect("agent");
    agent.set_jit(optimizing());
    agent.set_step_budget(Some(100_000));
    let result = agent.evaluate("let i = 0; while (true) { i = i + 1; }");
    assert!(matches!(result, Err(EvalError::Cancelled)));
}
