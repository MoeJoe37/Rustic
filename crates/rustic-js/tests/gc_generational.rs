//! PERF-05 (`perf.gc`, ADR 0116): the generational, incremental collector
//! against the stop-the-world reference collector.
//!
//! - Differential: each program gives the same result under the reference
//!   collector and under generational collection in stress mode (a minor
//!   collection or an incremental step at every safe point, major cycles
//!   with tiny slices), with the heap verifier run after every step.
//! - Minor collections: promotion, old-to-young edges through the
//!   remembered set, weak references, ephemerons and registries of young
//!   targets.
//! - Incremental cycles: stepping through marking and the lazy sweep with
//!   mutation between steps, verified after each step.
//! - The verifier rejects a missing barrier.

use rustic_js::runtime::{Agent, GcMode, Roots, Value};

fn agent(mode: GcMode) -> Agent {
    let mut agent = Agent::new().expect("a default heap fits the intrinsics");
    agent.heap.set_gc_mode(mode);
    agent
}

fn holding(values: &[Value]) -> Roots<'_> {
    Roots {
        values,
        envs: &[],
        codes: &[],
    }
}

fn run(agent: &mut Agent, source: &str) -> String {
    let value = agent
        .evaluate(source)
        .unwrap_or_else(|e| panic!("{source}: {e:?}"));
    agent.display(value)
}

fn verify(agent: &Agent) {
    if let Err(error) = agent.verify_heap() {
        panic!("heap verifier: {error}");
    }
}

/// Programs whose results do not depend on when collections happen.
const PROGRAMS: &[&str] = &[
    // Cycles and a deep list, kept and dropped.
    "var keep = []; for (var i = 0; i < 400; i++) { var a = { i: i }; var b = { a: a }; a.b = b; \
     if (i % 7 === 0) keep.push(a); } \
     var list = null; for (var i = 0; i < 3000; i++) list = { next: list, v: i }; \
     var n = 0; for (var p = list; p; p = p.next) n += p.v; \
     keep.length + ':' + keep[3].b.a.i + ':' + n",
    // Barrier-heavy: an old array receiving young objects over and over.
    "var old = []; for (var i = 0; i < 300; i++) old.push({ id: i, link: null }); \
     for (var r = 0; r < 20; r++) for (var i = 0; i < 300; i++) { \
       old[i].link = { v: r * i, prev: old[i].link === null ? -1 : old[i].link.v }; \
       if (i % 5 === 0) old[i] = { id: i, link: old[i].link }; } \
     var s = 0; for (var i = 0; i < 300; i++) s += old[i].link.v + old[i].link.prev; s",
    // Closures and scopes mutated through closures.
    "function counter() { var c = 0, h = null; return function () { c++; h = { c: c, h: h }; \
       return h.c + (h.h ? h.h.c : 0); }; } \
     var cs = []; for (var i = 0; i < 50; i++) cs.push(counter()); \
     var t = 0; for (var r = 0; r < 40; r++) for (var i = 0; i < 50; i++) t += cs[i](); t",
    // Weak collections whose keys are held, plus churn of dead keys.
    "var wm = new WeakMap(), ws = new WeakSet(), held = []; \
     for (var i = 0; i < 64; i++) held.push({ k: i }); \
     for (var i = 0; i < 2000; i++) { var k = { k: i }; wm.set(k, { v: i, k: k }); ws.add(k); \
       if (i % 31 === 0) wm.set(held[i % 64], { v: i, chain: { deeper: [i] } }); } \
     var s = 0; for (var i = 0; i < 64; i++) { var e = wm.get(held[i]); \
       s += e ? e.v + (e.chain ? e.chain.deeper[0] : 0) : -1; } \
     var refs = held.map(function (h) { return new WeakRef(h); }); \
     for (var i = 0; i < 500; i++) var junk = [i, { i: i }]; \
     s + ':' + refs.filter(function (r) { return r.deref() !== undefined; }).length",
    // Ephemeron chain: each value is the next key.
    "var wm = new WeakMap(), first = { n: 0 }, k = first; \
     for (var i = 1; i < 200; i++) { var next = { n: i }; wm.set(k, next); k = next; } \
     for (var i = 0; i < 1000; i++) var junk = { i: i }; \
     var c = 0; for (k = first; wm.has(k); k = wm.get(k)) c++; c",
    // Maps, sets and their iterators across collections.
    "var m = new Map(), s = new Set(); for (var i = 0; i < 500; i++) { m.set('k' + i, { i: i }); s.add(i); } \
     var it = m.values(), t = 0; for (var i = 0; i < 250; i++) { t += it.next().value.i; var junk = [i, i]; } \
     for (var i = 0; i < 400; i++) { m.delete('k' + i); s.delete(i); } \
     var rest = 0; for (var v of it) rest += v.i; t + ':' + rest + ':' + m.size + ':' + s.size",
    // Strings, ropes and template objects.
    "var parts = []; for (var i = 0; i < 300; i++) parts.push('p' + i + '-'.repeat(i % 5)); \
     var big = ''; for (var i = 0; i < 300; i++) big += parts[i] + 'x'.repeat(300); \
     function tag(s) { return s; } var ts = []; for (var i = 0; i < 50; i++) ts.push(tag`a${i}b`); \
     big.length + ':' + (ts[0] === ts[49]) + ':' + ts[3].raw[1]",
    // Generators, promises, bound functions, proxies and symbols.
    "function* g(n) { for (var i = 0; i < n; i++) yield { i: i }; } var t = 0; \
     for (var o of g(800)) t += o.i; \
     var syms = []; for (var i = 0; i < 100; i++) syms.push(Symbol('s' + i)); \
     var o = {}; for (var i = 0; i < 100; i++) o[syms[i]] = { v: i }; \
     var b = function (x) { return this.k + x; }.bind({ k: 3 }); \
     var p = new Proxy({}, { get: function (t, k) { return k === 'x' ? 42 : undefined; } }); \
     var u = 0; for (var i = 0; i < 100; i++) u += o[syms[i]].v; \
     t + ':' + u + ':' + b(4) + ':' + p.x + ':' + String(syms[7].description)",
    // BigInts and typed arrays.
    "var acc = 0n; for (var i = 0; i < 300; i++) acc += BigInt(i) ** 3n; \
     var ta = new Float64Array(256); for (var i = 0; i < 256; i++) { ta[i] = i / 2; var junk = { j: [i] }; } \
     acc.toString() + ':' + ta.reduce(function (a, b) { return a + b; }, 0)",
    // Dictionary-mode objects, sparse arrays, deletes.
    "var d = {}; for (var i = 0; i < 300; i++) d['key' + i] = { v: i }; \
     for (var i = 0; i < 300; i += 3) delete d['key' + i]; \
     var sp = []; sp[100000] = { far: true }; for (var i = 0; i < 300; i++) var junk = { i: i }; \
     var s = 0; for (var k in d) s += d[k].v; s + ':' + sp[100000].far + ':' + Object.keys(d).length",
];

#[test]
fn programs_agree_with_the_reference_collector_under_stress_and_verification() {
    for &program in PROGRAMS {
        let mut reference = agent(GcMode::Reference);
        let expected = run(&mut reference, program);

        let mut generational = agent(GcMode::Generational);
        generational.heap.set_gc_stress(true);
        generational.heap.set_gc_verify(true);
        let got = run(&mut generational, program);
        assert_eq!(got, expected, "{program}");
        assert!(
            generational.heap.minor_collections() > 0,
            "no minor collection ran: {program}"
        );
        verify(&generational);
    }
}

#[test]
fn stress_runs_complete_major_cycles() {
    let mut a = agent(GcMode::Generational);
    a.heap.set_gc_stress(true);
    a.heap.set_gc_verify(true);
    let program = PROGRAMS[0];
    let mut reference = agent(GcMode::Reference);
    assert_eq!(run(&mut a, program), run(&mut reference, program));
    assert!(a.heap.major_cycles() > 0, "no incremental cycle finished");
}

#[test]
fn programs_agree_without_stress_at_default_pacing() {
    // Enough allocation for several minor collections and a major cycle.
    let program = "var keep = []; var t = 0; \
        for (var i = 0; i < 60000; i++) { var o = { i: i, a: [i, i + 1], s: 's' + (i & 15) }; \
          t = (t + o.a[1] + o.s.length) | 0; if (i % 50 === 0) keep.push(o); } \
        for (var i = 0; i < keep.length; i += 7) keep[i].a.push({ late: i }); \
        var u = 0; for (var i = 0; i < keep.length; i++) u += keep[i].a.length; t + ':' + u";
    let mut reference = agent(GcMode::Reference);
    let expected = run(&mut reference, program);
    let mut a = agent(GcMode::Generational);
    assert_eq!(run(&mut a, program), expected);
    assert!(a.heap.minor_collections() > 0);
    verify(&a);
}

#[test]
fn minor_collections_free_young_garbage_and_promote_survivors() {
    let mut a = agent(GcMode::Generational);
    a.collect_garbage(Roots::default());
    let objects = a.heap.object_count();
    let kept = a.new_object().unwrap();
    for _ in 0..1000 {
        a.new_object().unwrap();
    }
    let stats = a.collect_young(holding(&[Value::object(kept)]));
    assert_eq!(stats.objects_freed, 1000);
    assert_eq!(a.heap.object_count(), objects + 1);
    verify(&a);
    // `kept` is old now: a later minor collection leaves it alone even
    // when nothing names it.
    let stats = a.collect_young(Roots::default());
    assert_eq!(stats.objects_freed, 0);
    assert_eq!(a.heap.object_count(), objects + 1);
    // A full collection frees it.
    a.collect_garbage(Roots::default());
    assert_eq!(a.heap.object_count(), objects);
}

#[test]
fn old_to_young_edges_survive_minor_collections_through_the_remembered_set() {
    let mut a = agent(GcMode::Generational);
    let old = a.new_object().unwrap();
    let root = a.root(Value::object(old)).unwrap();
    a.collect_garbage(Roots::default());
    let key = a.heap.key("child").unwrap();
    for round in 0..20 {
        let young = a.new_object().unwrap();
        let tag = a.heap.key("round").unwrap();
        a.set(young, tag, Value::number(f64::from(round)), true)
            .unwrap();
        // A store into an old object: the barrier remembers `old`.
        a.set(old, key, Value::object(young), true).unwrap();
        for _ in 0..200 {
            a.new_object().unwrap();
        }
        verify(&a);
        a.collect_young(Roots::default());
        verify(&a);
        let child = a.get(old, key).unwrap().as_object().unwrap();
        assert_eq!(a.get(child, tag).unwrap(), Value::number(f64::from(round)));
    }
    a.unroot(root);
}

#[test]
fn weak_references_to_young_targets_clear_in_minor_collections() {
    let mut a = agent(GcMode::Generational);
    let map = a.new_weak_map().unwrap();
    let registry = a.new_finalization_registry().unwrap();
    let held_key = a.new_object().unwrap();
    let roots = [
        Value::object(map),
        Value::object(registry),
        Value::object(held_key),
    ];
    a.collect_garbage(holding(&roots));
    // Young targets: one weakly held only, one also strongly held.
    let dead = a.new_object().unwrap();
    let live = a.new_object().unwrap();
    let weak_dead = a.new_weak_ref(Value::object(dead)).unwrap();
    let weak_live = a.new_weak_ref(Value::object(live)).unwrap();
    let dead_value = a.new_object().unwrap();
    a.weak_map_set(map, Value::object(dead), Value::object(dead_value))
        .unwrap();
    let live_value = a.new_object().unwrap();
    a.weak_map_set(map, Value::object(held_key), Value::object(live_value))
        .unwrap();
    let token = a.heap.alloc_str("token").unwrap();
    a.registry_register(registry, Value::object(dead), Value::string(token), None)
        .unwrap();
    let mut held = roots.to_vec();
    held.extend([
        Value::object(live),
        Value::object(weak_dead),
        Value::object(weak_live),
    ]);
    a.collect_young(holding(&held));
    verify(&a);
    assert_eq!(a.weak_ref_deref(weak_dead), Value::UNDEFINED);
    assert_eq!(a.weak_ref_deref(weak_live), Value::object(live));
    assert_eq!(a.weak_map_len(map), 1);
    // The ephemeron kept the young value of an old key alive.
    assert_eq!(
        a.weak_map_get(map, Value::object(held_key)),
        Value::object(live_value)
    );
    let finalized = a.registry_take_finalized(registry);
    assert_eq!(finalized.len(), 1);
    assert_eq!(a.display(finalized[0]), "token");
}

#[test]
fn incremental_cycles_survive_mutation_between_slices() {
    let mut a = agent(GcMode::Generational);
    run(
        &mut a,
        "var table = []; for (var i = 0; i < 2000; i++) table.push({ i: i, next: null }); \
         var wm = new WeakMap(); var keys = [];",
    );
    let mut steps = 0;
    let mut cycles = a.heap.major_cycles();
    // Start a cycle early from idle time, then step it with tiny budgets,
    // moving values between black and white cells in between.
    for round in 0..400 {
        if !a.collect_idle(Roots::default(), 32) && a.heap.major_cycles() > cycles {
            cycles = a.heap.major_cycles();
            if cycles >= 3 {
                break;
            }
        }
        verify(&a);
        steps += 1;
        run(
            &mut a,
            &format!(
                "var j = {round} % 2000; var fresh = {{ r: {round}, kid: {{ deep: [{round}] }} }}; \
                 var moved = table[(j + 1000) % 2000].next; table[(j + 1000) % 2000].next = null; \
                 table[j].next = moved || fresh; \
                 var k = {{ key: {round} }}; keys.push(k); wm.set(k, {{ val: {round} }}); \
                 if (keys.length > 50) keys.shift(); 0"
            ),
        );
    }
    assert!(steps > 3);
    let total = run(
        &mut a,
        "var s = 0; for (var i = 0; i < 2000; i++) { var n = table[i].next; \
         if (n) s += (n.r !== undefined ? n.kid.deep[0] : 0) + 1; } \
         var w = 0; for (var i = 0; i < keys.length; i++) w += wm.get(keys[i]).val - keys[i].key; s + ':' + w",
    );
    // Same mutations under the reference collector.
    let mut reference = agent(GcMode::Reference);
    run(
        &mut reference,
        "var table = []; for (var i = 0; i < 2000; i++) table.push({ i: i, next: null }); \
         var wm = new WeakMap(); var keys = [];",
    );
    for round in 0..steps {
        run(
            &mut reference,
            &format!(
                "var j = {round} % 2000; var fresh = {{ r: {round}, kid: {{ deep: [{round}] }} }}; \
                 var moved = table[(j + 1000) % 2000].next; table[(j + 1000) % 2000].next = null; \
                 table[j].next = moved || fresh; \
                 var k = {{ key: {round} }}; keys.push(k); wm.set(k, {{ val: {round} }}); \
                 if (keys.length > 50) keys.shift(); 0"
            ),
        );
    }
    let expected = run(
        &mut reference,
        "var s = 0; for (var i = 0; i < 2000; i++) { var n = table[i].next; \
         if (n) s += (n.r !== undefined ? n.kid.deep[0] : 0) + 1; } \
         var w = 0; for (var i = 0; i < keys.length; i++) w += wm.get(keys[i]).val - keys[i].key; s + ':' + w",
    );
    assert_eq!(total, expected);
    assert!(a.heap.major_cycles() > 0, "no cycle completed");
}

#[test]
fn a_full_collection_during_an_incremental_cycle_is_exact() {
    let mut a = agent(GcMode::Generational);
    run(
        &mut a,
        "var keep = []; for (var i = 0; i < 3000; i++) keep.push([i]);",
    );
    // Run the loop below once first: its global and constants stay, so
    // the baseline has them.
    run(&mut a, "for (var i = 0; i < 100; i++) var junk = [i];");
    let baseline = a.collect_garbage(Roots::default()).bytes_after;
    // Start marking, then abandon it for the reference collector.
    while !a.heap.gc_cycle_active() {
        run(&mut a, "for (var i = 0; i < 100; i++) var junk = [i];");
        a.collect_idle(Roots::default(), 16);
    }
    verify(&a);
    let after = a.collect_garbage(Roots::default()).bytes_after;
    assert!(!a.heap.gc_cycle_active());
    assert_eq!(after, baseline);
    verify(&a);
    let mut reference = agent(GcMode::Reference);
    run(
        &mut reference,
        "var keep = []; for (var i = 0; i < 3000; i++) keep.push([i]);",
    );
    run(
        &mut reference,
        "for (var i = 0; i < 100; i++) var junk = [i];",
    );
    assert_eq!(
        reference.collect_garbage(Roots::default()).bytes_after,
        after
    );
}

#[test]
fn switching_to_the_reference_collector_finishes_a_lazy_sweep() {
    let mut a = agent(GcMode::Generational);
    run(
        &mut a,
        "var keep = []; for (var i = 0; i < 3000; i++) keep.push({ i: i });",
    );
    // Drive a cycle until it is sweeping.
    for _ in 0..10_000 {
        a.collect_idle(Roots::default(), 64);
        if a.heap.gc_cycle_active() && a.heap.major_cycles() == 0 {
            continue;
        }
        if a.heap.major_cycles() > 0 {
            break;
        }
    }
    verify(&a);
    a.heap.set_gc_mode(GcMode::Reference);
    assert!(!a.heap.gc_cycle_active());
    verify(&a);
    assert_eq!(run(&mut a, "keep[2999].i"), "2999");
}

#[test]
fn collections_are_timed_and_kinded() {
    let mut a = agent(GcMode::Generational);
    fn clock() -> u64 {
        use std::sync::OnceLock;
        use std::time::Instant;
        static START: OnceLock<Instant> = OnceLock::new();
        START.get_or_init(Instant::now).elapsed().as_nanos() as u64
    }
    a.heap.set_gc_clock(Some(clock));
    run(
        &mut a,
        "for (var i = 0; i < 100000; i++) var o = { i: i, a: [i] }; 0",
    );
    let pauses = a.heap.gc_pauses();
    assert!(!pauses.is_empty());
    assert!(
        pauses
            .iter()
            .any(|p| p.kind == rustic_js::runtime::GcPauseKind::Minor)
    );
}
