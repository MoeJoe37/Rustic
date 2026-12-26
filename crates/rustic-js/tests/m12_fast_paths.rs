//! PERF-02 (`perf.interpreter`): the interpreter fast paths of the real
//! engine — quickening with deoptimization, superinstructions, polymorphic
//! property inline caches and call inline caches — checked against the
//! reference path ([`Agent::set_fast_paths`]`(false)`) on the same programs.

use rustic_js::runtime::Agent;

/// Programs whose results must not depend on the fast paths. Each leaves
/// its result as the completion value; the corpus leans on what the fast
/// paths specialize (Number arithmetic and comparisons, property sites at
/// one and many shapes, calls) and on the type and shape changes that
/// make them fall back.
const CORPUS: &[&str] = &[
    // Number arithmetic that turns into string concatenation mid-loop.
    "var s = 0; for (var i = 0; i < 50; i++) { s = s + i; if (i === 30) s = s + 'x'; } s",
    // A comparison whose operands change type.
    "var r = []; var vs = [1, 2, '3', 4n, 5, {valueOf() { return 6; }}, null, undefined, NaN];
     for (var v of vs) { var n = 0; for (var i = 0; i < 4; i++) { if (i < v) n++; } r.push(n); } r.join()",
    // Increment and decrement of non-Numbers after quickening.
    "function f(x) { x++; x--; x++; return x; } var a = []; for (var i = 0; i < 20; i++) a.push(f(i));
     a.push(f('7'), f(10n), f(null), f(undefined), f([2])); a.map(String).join()",
    // Integer-literal ops after quickening: `&`, `+`, `-` with BigInt throws.
    "function g(x) { return [(x & 255), x + 1, x - 1]; } var out = [];
     for (var i = 0; i < 10; i++) out.push(g(i * 1000));
     try { g(1n); } catch (e) { out.push(e.constructor.name); }
     out.push(g('9').join('/')); out.join()",
    // -0, NaN and Infinity through quickened arithmetic.
    "function h(a, b) { return [a + b, a - b, a * b]; } var o = [];
     for (var i = 0; i < 10; i++) h(i, i);
     o.push(Object.is(h(-0, 0)[0], 0), Object.is(h(-0, -0)[0], -0), h(NaN, 1)[2], h(1e308, 1e308)[0], Object.is(h(-1, 0)[2], -0));
     o.join()",
    // A property site at one shape, then many (polymorphic, then past the
    // polymorphic limit), then a getter and a prototype change.
    "function get(o) { return o.v; } var objs = [];
     for (var k = 0; k < 7; k++) { var o = {}; o['p' + k] = k; o.v = k * 10; objs.push(o); }
     var sum = 0; for (var r = 0; r < 20; r++) for (var j = 0; j < objs.length; j++) sum += get(objs[j]);
     var g = { get v() { return 1000; } }; sum += get(g);
     var proto = { v: 5 }; var child = Object.create(proto); sum += get(child); proto.v = 6; sum += get(child);
     Object.setPrototypeOf(child, { v: 7 }); sum += get(child); delete objs[0].v; sum += String(get(objs[0])).length; sum",
    // Polymorphic writes, including adds and a frozen object.
    "function put(o, x) { o.w = x; return o.w; } var shapes = [{}, {a: 1}, {b: 1, c: 2}, {d: 1}, {e: 1}, []];
     var t = 0; for (var r = 0; r < 10; r++) for (var s of shapes) t += put(s, r);
     var f = Object.freeze({w: 1}); t += put(f, 99); 'use strict'; t",
    // Strict-mode write to a non-writable property after the site is warm.
    "'use strict'; function put(o) { o.q = 3; } var ok = 0; for (var i = 0; i < 10; i++) put({});
     try { put(Object.freeze({q: 1})); } catch (e) { ok = e instanceof TypeError; } ok",
    // A call site that sees one closure, then others, natives, a bound
    // function, a non-callable and a class constructor.
    "function a(x) { return x + 1; } function b(x) { return x * 2; } var fs = [a, a, a, b, Math.abs, a.bind(null, 5), String];
     var out = []; for (var f of fs) out.push(f(-3));
     class C {} try { var k = C; k(); } catch (e) { out.push(e.constructor.name); }
     try { var n = 1; n(); } catch (e) { out.push(e.constructor.name); } out.join()",
    // Sloppy `this` through a cached call: undefined becomes the global.
    "function self() { return this; } var hits = 0; for (var i = 0; i < 5; i++) if (self() === globalThis) hits++;
     var o = { m: self }; for (var i = 0; i < 5; i++) if (o.m() === o) hits++; hits",
    // Strict `this` and primitive receivers through a cached method call.
    "'use strict'; function t() { return typeof this; } var r = [];
     for (var v of [1, 's', true, undefined, null, {}]) { r.push(t.call(v)); }
     var o = { t }; for (var i = 0; i < 3; i++) r.push(o.t()); r.join()",
    // Calls whose callee changes through a variable, and arrow functions
    // (which keep their own `this`).
    "var self = this; var outer = { run() { var f = () => this; var r = []; for (var i = 0; i < 4; i++) r.push(f() === this); return r; } };
     var r = outer.run(); var g = function () { return 1; }; var acc = 0;
     for (var i = 0; i < 6; i++) { acc += g(); if (i === 2) g = function () { return 10; }; } r.join() + acc",
    // Exceptions inside superinstructions report through the right handler.
    "var log = []; function rd(o) { var x = o; return x.p; }
     for (var i = 0; i < 5; i++) { try { log.push(rd(i % 2 ? {p: i} : null)); } catch (e) { log.push(e.constructor.name); } } log.join()",
    // Recursion, generators and async functions through cached calls.
    "function fib(n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); }
     function* gen(n) { for (var i = 0; i < n; i++) yield i * i; }
     var s = 0; for (var v of gen(10)) s += v; fib(18) + s",
    // Getters, setters and Proxy receivers at warm sites.
    "var log = []; var p = new Proxy({}, { get(t, k) { log.push(k); return 1; } });
     function rd(o) { return o.z; } var s = 0; for (var i = 0; i < 6; i++) s += rd(i < 3 ? {z: i} : p); s + log.join()",
    // Arguments objects and `arguments` aliasing through cached calls.
    "function f(a) { arguments[0] = 9; return a; } var s = 0; for (var i = 0; i < 5; i++) s += f(i); s",
];

fn run(source: &str, fast: bool) -> String {
    let mut agent = Agent::new().expect("an agent");
    agent.set_fast_paths(fast);
    match agent.evaluate(source) {
        Ok(value) => agent.display(value),
        Err(e) => format!("error: {e}"),
    }
}

#[test]
fn corpus_results_do_not_depend_on_the_fast_paths() {
    for source in CORPUS {
        let reference = run(source, false);
        assert!(!reference.starts_with("error"), "{source}: {reference}");
        assert_eq!(run(source, true), reference, "{source}");
    }
}

#[test]
fn benchmark_corpus_results_do_not_depend_on_the_fast_paths() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("benchmarks");
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .expect("the corpus")
        .map(|e| e.expect("an entry").path())
        .filter(|p| p.extension().is_some_and(|e| e == "js"))
        .collect();
    files.sort();
    assert!(files.len() >= 8);
    for path in files {
        let source = std::fs::read_to_string(&path).expect("a workload");
        let results: Vec<String> = [false, true]
            .into_iter()
            .map(|fast| {
                let mut agent = Agent::new().expect("an agent");
                agent.set_fast_paths(fast);
                agent.evaluate(&source).expect("the workload loads");
                let value = agent.evaluate("run(2000)").expect("the workload runs");
                agent.display(value)
            })
            .collect();
        assert_eq!(results[0], results[1], "{}", path.display());
    }
}

#[test]
fn hot_number_ops_are_quickened_in_place_and_fall_back_on_a_type_change() {
    let mut agent = Agent::new().unwrap();
    let f = agent
        .evaluate("function sum(n) { var s = 0; for (var i = 0; i < n; i++) { s = s + i; } return s; } sum")
        .unwrap();
    let _root = agent.root(f).unwrap();
    assert_eq!(
        agent
            .call_from_host(
                f,
                rustic_js::runtime::Value::UNDEFINED,
                &[rustic_js::runtime::Value::number(10.0)]
            )
            .map(|v| agent.display(v))
            .unwrap(),
        "45"
    );
    let ops = agent.debug_function_ops(f).unwrap().join("\n");
    assert!(ops.contains("JumpUnlessLtNum"), "{ops}");
    assert!(
        ops.contains("AddNum") || ops.contains("BinaryMove"),
        "{ops}"
    );
    assert!(ops.contains("IncLoop") || ops.contains("IncNum"), "{ops}");
    let before = agent.fast_path_stats();
    assert!(before.quickened >= 2, "{before:?}");
    assert_eq!(before.deopts, 0);
    // A string bound makes the quickened comparison's guard fail: it goes
    // back to the generic op, which compares as the language says.
    let value = agent.evaluate("sum('3')").unwrap();
    assert_eq!(agent.display(value), "3");
    let after = agent.fast_path_stats();
    assert!(after.deopts >= 1, "{after:?}");
    let ops = agent.debug_function_ops(f).unwrap().join("\n");
    assert!(ops.contains("JumpUnless { op: Lt"), "{ops}");
}

#[test]
fn the_reference_path_neither_quickens_nor_fuses() {
    let mut agent = Agent::new().unwrap();
    agent.set_fast_paths(false);
    let f = agent
        .evaluate("function sum(n) { var s = 0; for (var i = 0; i < n; i++) { s = s + i; } return s; } sum(100); sum")
        .unwrap();
    let ops = agent.debug_function_ops(f).unwrap().join("\n");
    assert!(!ops.contains("Num {"), "{ops}");
    assert!(!ops.contains("CallIc"), "{ops}");
    assert_eq!(agent.fast_path_stats(), rustic_js::FastPathStats::default());
}

#[test]
fn superinstructions_and_call_caches_are_compiled_into_real_code() {
    let mut agent = Agent::new().unwrap();
    let f = agent
        .evaluate("function f(p, g) { var x = p.a; var y = 1; var z = 0; z += p.b; g(z); return z + x + y; } f")
        .unwrap();
    let ops = agent.debug_function_ops(f).unwrap().join("\n");
    assert!(ops.contains("MoveGetNamed"), "{ops}");
    assert!(ops.contains("IntMove"), "{ops}");
    assert!(ops.contains("BinaryMove"), "{ops}");
    assert!(ops.contains("CallIc"), "{ops}");
    assert!(agent.fast_path_stats().fused >= 3);
}

#[test]
fn a_site_at_several_shapes_becomes_polymorphic() {
    let mut agent = Agent::new().unwrap();
    let value = agent
        .evaluate(
            "function v(o) { return o.v; } var os = [{v: 1}, {a: 0, v: 2}, {b: 0, v: 3}, {c: 0, v: 4}];
             var s = 0; for (var i = 0; i < 400; i++) s += v(os[i & 3]); s",
        )
        .unwrap();
    assert_eq!(agent.display(value), "1000");
    assert!(agent.fast_path_stats().polymorphic_sites >= 1);
}

#[test]
fn call_caches_fill_once_for_a_monomorphic_site() {
    let mut agent = Agent::new().unwrap();
    agent
        .evaluate("function add(a, b) { return a + b; } function run() { var s = 0; for (var i = 0; i < 1000; i++) s = add(s, i); return s; }")
        .unwrap();
    let before = agent.fast_path_stats().call_cache_fills;
    let value = agent.evaluate("run()").unwrap();
    assert_eq!(agent.display(value), "499500");
    // One fill for `add` inside `run`, one for the call of `run` itself:
    // every later call hits.
    let fills = agent.fast_path_stats().call_cache_fills - before;
    assert!(fills <= 2, "{fills}");
}

#[test]
fn quickening_stops_after_repeated_deopts() {
    let mut agent = Agent::new().unwrap();
    let value = agent
        .evaluate(
            "function f(a, b) { return a + b; } var r = 0;
             for (var i = 0; i < 1000; i++) r = f(i % 2 ? 1 : 's', 1);
             r",
        )
        .unwrap();
    assert_eq!(agent.display(value), "2");
    let stats = agent.fast_path_stats();
    // Bounded flip-flopping: the code stops quickening after its budget.
    assert!(stats.deopts <= 64, "{stats:?}");
}

#[test]
fn megamorphic_property_cache_matches_reference_and_respects_readonly() {
    let source = "
        'use strict';
        function read(o) { return o.v; }
        function write(o, x) { o.v = x; }
        var proto = { v: 100 };
        var objects = [];
        for (var s = 0; s < 10; s++) {
            var o = {};
            for (var k = 0; k < s; k++) o['p' + k] = k;
            o.v = s + 1;
            objects.push(o);
        }
        var inh = Object.create(proto);
        objects.push(inh);
        var ro = { a: 1 };
        Object.defineProperty(ro, 'v', { value: 42, writable: false, enumerable: true, configurable: false });
        var sum = 0;
        for (var i = 0; i < 60; i++) {
            var o = objects[i % objects.length];
            sum += read(o);
            if (o !== inh) write(o, i % 7);
        }
        var roErr = false;
        try { write(ro, 9); } catch (e) { roErr = e instanceof TypeError; }
        sum + ':' + read(ro) + ':' + roErr
    ";
    let mut fast = Agent::new().unwrap();
    let fast_val = fast.evaluate(source).unwrap();
    let fast_out = fast.display(fast_val);
    let mut slow = Agent::new().unwrap();
    slow.set_fast_paths(false);
    let slow_val = slow.evaluate(source).unwrap();
    let slow_out = slow.display(slow_val);
    assert_eq!(fast_out, slow_out);
    assert!(fast_out.ends_with(":42:true"), "{fast_out}");
    assert!(
        fast.fast_path_stats().megamorphic_fills > 0,
        "{:?}",
        fast.fast_path_stats()
    );
}

#[test]
fn array_and_string_length_fast_paths_match_reference() {
    let source = "
        function len(x) { return x.length; }
        var a = [1, 2, 3];
        var sparse = [];
        sparse[10] = 1;
        var p = new Proxy(a, {
            get: function (t, k) { return k === 'length' ? 99 : t[k]; }
        });
        var s_empty = '';
        var s_ascii = 'hello';
        var s_utf16 = 'a\\uD83D\\uDE00b';
        [len(a), len(sparse), len(p), len(s_empty), len(s_ascii), len(s_utf16)].join(',')
    ";
    let mut fast = Agent::new().unwrap();
    let fast_val = fast.evaluate(source).unwrap();
    let fast_out = fast.display(fast_val);
    let mut slow = Agent::new().unwrap();
    slow.set_fast_paths(false);
    let slow_val = slow.evaluate(source).unwrap();
    let slow_out = slow.display(slow_val);
    assert_eq!(fast_out, slow_out);
    assert_eq!(fast_out, "3,11,99,0,5,4");
}
