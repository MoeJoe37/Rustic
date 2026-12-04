//! PERF-12 step 2 (TD-267): agents copy their built-in realm from a
//! per-thread snapshot instead of building it, and a copied realm is
//! indistinguishable from one built from scratch.

use rustic_js::EvalError;
use rustic_js::runtime::{Agent, DEFAULT_HEAP_BYTES, Value};

fn shown(agent: &mut Agent, result: Result<Value, EvalError>) -> String {
    match result {
        Ok(value) => agent.display(value),
        Err(EvalError::Throw(value)) => match agent.to_string(value) {
            Ok(s) => format!("!{}", agent.heap.string(s).to_text()),
            Err(_) => "!<unprintable>".into(),
        },
        Err(other) => format!("!!{other:?}"),
    }
}

fn run(agent: &mut Agent, source: &str) -> String {
    let result = agent.evaluate(source);
    shown(agent, result)
}

/// Programs that look at the whole built-in realm.
const PROBES: &[&str] = &[
    "Object.getOwnPropertyNames(globalThis).sort().join()",
    "Reflect.ownKeys(Array.prototype).map(String).join()",
    "Reflect.ownKeys(Object.prototype).map(String).join()",
    "Object.getOwnPropertyNames(Math).sort().map(k => k + typeof Math[k]).join()",
    "[].concat.name + Function.prototype.toString.call(Array.prototype.map)",
    "Object.getPrototypeOf(Object.getPrototypeOf([][Symbol.iterator]())) === Object.getPrototypeOf(Object.getPrototypeOf((function*(){})()).__proto__ ?? {})",
    "typeof Intl + Object.getOwnPropertyNames(Intl).sort().join()",
    "JSON.stringify(Object.getOwnPropertyDescriptor(globalThis, 'Array'))",
    "Symbol.for('k') === Symbol.for('k') && Symbol.iterator.toString()",
    "[1, 2, 3].map(x => x * 2).reduce((a, b) => a + b) + new Map([[1, 2]]).get(1)",
    "/a(b)c/.exec('xabcx').index + 'abc'.replace(/b/g, 'B') + RegExp.$1",
    "new Error('e').stack === undefined ? 'nostack' : typeof new Error('e').stack",
    "Object.isFrozen(Object.prototype) + ',' + Object.isExtensible(globalThis)",
    "let s = 0; for (const k in globalThis) s++; s",
];

#[test]
fn agents_copy_the_realm_from_the_thread_snapshot() {
    let first = Agent::new().expect("agent");
    let second = Agent::new().expect("agent");
    assert!(first.realm_from_snapshot());
    assert!(second.realm_from_snapshot());
    assert_ne!(first.id(), second.id());
    let fresh = Agent::with_fresh_realm(DEFAULT_HEAP_BYTES).expect("agent");
    assert!(!fresh.realm_from_snapshot());
    // Other limits build their realm.
    let small = Agent::with_heap_limit(64 << 20).expect("agent");
    assert!(!small.realm_from_snapshot());
}

#[test]
fn a_copied_realm_is_indistinguishable_from_a_built_one() {
    let mut copied = Agent::new().expect("agent");
    let mut fresh = Agent::with_fresh_realm(DEFAULT_HEAP_BYTES).expect("agent");
    assert!(copied.realm_from_snapshot());
    assert_eq!(copied.heap.bytes_used(), fresh.heap.bytes_used());
    assert_eq!(copied.heap.object_count(), fresh.heap.object_count());
    assert_eq!(copied.heap.shape_count(), fresh.heap.shape_count());
    assert_eq!(copied.heap.collections(), fresh.heap.collections());
    for probe in PROBES {
        let a = run(&mut copied, probe);
        let b = run(&mut fresh, probe);
        assert_eq!(a, b, "{probe}");
    }
}

#[test]
fn copies_share_nothing_with_each_other() {
    let mut a = Agent::new().expect("agent");
    let mut b = Agent::new().expect("agent");
    run(
        &mut a,
        "Array.prototype.extra = 1; globalThis.marker = 2; Object.freeze(Math); \
         Symbol.for('only-a'); delete String.prototype.at;",
    );
    assert_eq!(run(&mut a, "[].extra + marker"), "3");
    assert_eq!(
        run(&mut b, "typeof [].extra + typeof globalThis.marker"),
        "undefinedundefined"
    );
    assert_eq!(run(&mut b, "Object.isFrozen(Math)"), "false");
    assert_eq!(run(&mut b, "typeof String.prototype.at"), "function");
    // A third copy, made after the first was changed, starts clean too.
    let mut c = Agent::new().expect("agent");
    assert_eq!(
        run(&mut c, "typeof [].extra + Object.isFrozen(Math)"),
        "undefinedfalse"
    );
}

#[test]
fn copied_agents_run_compile_and_collect_independently() {
    let mut a = Agent::new().expect("agent");
    let mut b = Agent::new().expect("agent");
    let program = "function f(n) { let o = []; for (let i = 0; i < n; i++) o.push({i, s: 'v' + i}); return o; } \
                   let t = 0; for (let k = 0; k < 20; k++) t += f(500).length; t";
    assert_eq!(run(&mut a, program), "10000");
    a.collect_garbage(rustic_js::runtime::Roots::default());
    assert_eq!(run(&mut b, program), "10000");
    assert_eq!(run(&mut a, "f(3).map(o => o.s).join()"), "v0,v1,v2");
    assert_eq!(run(&mut b, "f(2).map(o => o.s).join()"), "v0,v1");
}

#[test]
fn every_thread_has_its_own_snapshot() {
    let outputs: Vec<String> = (0..3)
        .map(|_| {
            std::thread::spawn(|| {
                let mut agent = Agent::new().expect("agent");
                assert!(agent.realm_from_snapshot());
                run(&mut agent, "Object.getOwnPropertyNames(globalThis).length")
            })
        })
        .map(|handle| handle.join().expect("thread"))
        .collect();
    assert!(outputs.iter().all(|o| o == &outputs[0]), "{outputs:?}");
}

#[test]
fn minor_collections_in_a_copied_realm_keep_code_constants() {
    // New compiled code in a copied heap must be remembered by the write
    // barrier like in a built one, or a minor collection frees the
    // strings its constants name.
    let program = "let keep = []; let s = ''; for (let i = 0; i < 200000; i++) { \
                   s = 'k' + i; if (i % 1000 == 0) keep.push(s); } keep.join().length + s";
    let mut copied = Agent::new().expect("agent");
    assert!(copied.realm_from_snapshot());
    let mut fresh = Agent::with_fresh_realm(DEFAULT_HEAP_BYTES).expect("agent");
    assert_eq!(run(&mut copied, program), run(&mut fresh, program));
    assert!(copied.heap.collections() > fresh.heap.collections().min(1));
}
