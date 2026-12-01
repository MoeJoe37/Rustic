//! Offline conformance regression tests for Test262 `$262` host APIs,
//! multi-threaded `$262.agent` + `Atomics`, modules & async `$DONE`, the
//! structured-clone binary wire codec, and language-conformance fixes
//! (TD-139, TD-140, TD-141).

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use rustic_js::runtime::{
    Agent, HostRecord, Serialized, SerializedObject, WireError, WireHostCodec,
};
use rustic_js::test262::{Harness, RunLimits, Verdict, execute, execute_module_tree, metadata};

const MINI_HARNESS: &[(&str, &str)] = &[
    (
        "assert.js",
        "function assert(mustBeTrue, message) { if (mustBeTrue !== true) throw new Test262Error(message || 'Expected true'); }\n\
         assert.sameValue = function (a, b, msg) { if (!Object.is(a, b)) throw new Test262Error((msg ? msg + ': ' : '') + String(a) + ' !== ' + String(b)); };\n\
         assert.throws = function (ctor, fn, msg) { var threw = false; try { fn(); } catch (e) { threw = true; if (!(e instanceof ctor)) throw new Test262Error((msg ? msg + ': ' : '') + 'wrong error ' + e); } if (!threw) throw new Test262Error((msg ? msg + ': ' : '') + 'did not throw'); };",
    ),
    (
        "sta.js",
        "function Test262Error(message) { this.message = message || ''; }\n\
         Test262Error.prototype.toString = function () { return 'Test262Error: ' + this.message; };",
    ),
    (
        "doneprintHandle.js",
        "function $DONE(error) { print(error ? 'Test262:AsyncTestFailure:' + error : 'Test262:AsyncTestComplete'); }",
    ),
    (
        "atomicsHelper.js",
        "if (this.setTimeout === undefined) { this.setTimeout = function (cb) { Promise.resolve().then(cb); }; }\n\
         $262.agent.setTimeout = this.setTimeout;\n\
         $262.agent.getReportAsync = function () { throw new Test262Error('polyfilled getReportAsync must be replaced by native'); };",
    ),
];

fn run_t262(source: &str) -> Verdict {
    let meta = metadata(source).expect("front matter");
    let harness = Harness::from_files(MINI_HARNESS.iter().copied());
    let limits = RunLimits {
        heap_bytes: 32 << 20,
        steps: 500_000,
    };
    execute(source, &meta, &harness, limits)
}

fn eval_text(script: &str) -> String {
    let mut agent = Agent::new().expect("agent");
    let value = agent.evaluate(script).expect("script succeeds");
    agent.display(value)
}

// ---- $262 host object offline tests ----------------------------------------

#[test]
fn host_262_gc_collects_weak_refs_and_runs_finalization_cleanups() {
    let src = r#"/*---
flags: [onlyStrict, async]
includes: [atomicsHelper.js]
---*/
var cleaned = [];
var registry = new FinalizationRegistry(function (held) {
  cleaned.push(held);
});
var wr;
(function () {
  var target = { tag: "ephemeral" };
  wr = new WeakRef(target);
  registry.register(target, "finalized-token");
  assert.sameValue(wr.deref().tag, "ephemeral");
})();
// Within the same turn, WeakRef.prototype.deref() kept the target alive.
$262.gc();
assert.sameValue(wr.deref().tag, "ephemeral");
// Schedule a macrotask turn so ClearKeptObjects runs between turns.
$262.agent.setTimeout(function () {
  try {
    $262.gc();
    assert.sameValue(wr.deref(), undefined);
    $262.agent.setTimeout(function () {
      try {
        assert.sameValue(cleaned.length, 1);
        assert.sameValue(cleaned[0], "finalized-token");
        $DONE();
      } catch (e) {
        $DONE(e);
      }
    }, 0);
  } catch (e) {
    $DONE(e);
  }
}, 0);
"#;
    assert_eq!(run_t262(src), Verdict::Pass);

    // Also verify cleanup callback receives the held value after a GC turn.
    let cleanup_src = r#"/*---
flags: [onlyStrict, async]
---*/
var registry = new FinalizationRegistry(function (held) {
  try {
    assert.sameValue(held, "payload-42");
    $DONE();
  } catch (e) {
    $DONE(e);
  }
});
(function () {
  var obj = {};
  registry.register(obj, "payload-42");
})();
$262.gc();
"#;
    assert_eq!(run_t262(cleanup_src), Verdict::Pass);
}

#[test]
fn host_262_detach_array_buffer_and_rejects_invalid() {
    let src = r#"/*---
flags: [onlyStrict]
---*/
var ab = new ArrayBuffer(16);
var view = new Uint8Array(ab);
view[0] = 99;
assert.sameValue(ab.byteLength, 16);
assert.sameValue($262.detachArrayBuffer(ab), null);
assert.sameValue(ab.byteLength, 0);
assert.sameValue(ab.detached, true);
assert.sameValue(view.length, 0);
// Invalid arguments throw TypeError.
assert.throws(TypeError, function () { $262.detachArrayBuffer({}); });
assert.throws(TypeError, function () { $262.detachArrayBuffer(new SharedArrayBuffer(8)); });
assert.throws(TypeError, function () { $262.detachArrayBuffer(42); });
"#;
    assert_eq!(run_t262(src), Verdict::Pass);
}

#[test]
fn host_262_create_realm_and_eval_script() {
    let src = r#"/*---
flags: [onlyStrict]
---*/
var other = $262.createRealm();
assert(other !== $262);
assert(other.global !== $262.global);
assert(other.global.Array !== Array);
assert(other.global.Object !== Object);
var otherArr = other.evalScript("var fromOther = [1, 2, 3]; fromOther");
assert.sameValue(otherArr instanceof Array, false);
assert.sameValue(otherArr instanceof other.global.Array, true);
assert.sameValue(other.global.fromOther.length, 3);
assert.sameValue("fromOther" in globalThis, false);
// Nested realm creation works.
var third = other.createRealm();
assert(third.global.Array !== other.global.Array);
assert.sameValue(third.evalScript("10 + 32"), 42);
// UTF-16 lone surrogate preservation in evalScript.
assert.sameValue(
  $262.evalScript("'" + String.fromCharCode(0xDC00) + "'").charCodeAt(0),
  0xDC00
);
"#;
    assert_eq!(run_t262(src), Verdict::Pass);
}

#[test]
fn host_262_is_html_dda_emulates_undefined() {
    let src = r#"/*---
---*/
var dda = $262.IsHTMLDDA;
assert.sameValue(typeof dda, "undefined");
assert.sameValue(dda == undefined, true);
assert.sameValue(dda == null, true);
assert.sameValue(undefined == dda, true);
assert.sameValue(null == dda, true);
assert.sameValue(dda === undefined, false);
assert.sameValue(dda === null, false);
assert.sameValue(Boolean(dda), false);
assert.sameValue(!dda, true);
assert.sameValue(dda(), null);
assert.sameValue(dda(""), null);
"#;
    assert_eq!(run_t262(src), Verdict::Pass);
}

// ---- Multi-threaded $262.agent + Atomics offline tests ---------------------

#[test]
fn host_262_agent_multithreaded_atomics_wait_and_notify() {
    let src = r#"/*---
flags: [onlyStrict]
---*/
var sab = new SharedArrayBuffer(16);
var i32 = new Int32Array(sab);

$262.agent.start(`
  $262.agent.receiveBroadcast(function (sab, extra) {
    var view = new Int32Array(sab);
    Atomics.store(view, 1, extra);
    // Signal readiness and block until main agent wakes index 0.
    Atomics.store(view, 2, 1);
    var res = Atomics.wait(view, 0, 0);
    var seen = Atomics.load(view, 0);
    $262.agent.report(res + ":" + seen + ":" + extra);
    $262.agent.leaving();
  });
`);

$262.agent.broadcast(sab, 77);
while (Atomics.load(i32, 2) !== 1) {
  $262.agent.sleep(1);
}
// Wait until the worker enters Atomics.wait and notify wakes it.
Atomics.store(i32, 0, 123);
var woken = 0;
while (woken === 0) {
  woken = Atomics.notify(i32, 0, 1);
  if (woken === 0) {
    $262.agent.sleep(1);
  }
}
assert.sameValue(woken, 1);
assert.sameValue(Atomics.load(i32, 1), 77);
var report = null;
while ((report = $262.agent.getReport()) === null) {
  $262.agent.sleep(1);
}
assert.sameValue(report, "ok:123:77");
"#;
    assert_eq!(run_t262(src), Verdict::Pass);
}

#[test]
fn host_262_agent_multithreaded_bigint_broadcast_and_wait_async() {
    let src = r#"/*---
flags: [onlyStrict, async]
includes: [atomicsHelper.js]
---*/
var sab = new SharedArrayBuffer(32);
var i64 = new BigInt64Array(sab);

$262.agent.start(`
  $262.agent.receiveBroadcast(async function (sab, extra) {
    var view = new BigInt64Array(sab);
    var waiter = Atomics.waitAsync(view, 0, 0n);
    Atomics.store(view, 1, 1n);
    var outcome = await waiter.value;
    $262.agent.report(outcome + ":" + extra.toString());
    $262.agent.leaving();
  });
`);

$262.agent.broadcast(sab, 9007199254740993n);
while (Atomics.load(i64, 1) !== 1n) {
  $262.agent.sleep(1);
}
var notified = 0;
while (notified === 0) {
  notified = Atomics.notify(i64, 0, 1);
  if (notified === 0) {
    $262.agent.sleep(1);
  }
}
assert.sameValue(notified, 1);
$262.agent.getReportAsync().then(function (msg) {
  assert.sameValue(msg, "ok:9007199254740993");
  $DONE();
}).catch($DONE);
"#;
    assert_eq!(run_t262(src), Verdict::Pass);
}

#[test]
fn host_262_agent_wait_async_timeout_respects_duration_and_host_timer() {
    let src = r#"/*---
flags: [onlyStrict, async]
includes: [atomicsHelper.js]
---*/
var sab = new SharedArrayBuffer(16);
var i32 = new Int32Array(sab);
var timeoutMs = 20;
var before = $262.agent.monotonicNow();
var resolved = null;

Atomics.waitAsync(i32, 0, 0, timeoutMs).value.then(function (v) {
  resolved = v;
});

(function poll() {
  if (resolved !== null) {
    try {
      var elapsed = $262.agent.monotonicNow() - before;
      assert.sameValue(resolved, "timed-out");
      assert(elapsed >= timeoutMs, "elapsed " + elapsed + " < " + timeoutMs);
      $DONE();
    } catch (e) {
      $DONE(e);
    }
    return;
  }
  $262.agent.setTimeout(poll, 0);
})();
"#;
    assert_eq!(run_t262(src), Verdict::Pass);
}

// ---- Modules & async $DONE offline tests -----------------------------------

#[test]
fn test262_modules_and_async_done_offline() {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!(
        "rustic_js_t262_mod_test_{}_{}",
        std::process::id(),
        unique
    ));
    let harness_dir = dir.join("harness");
    let test_dir = dir.join("test/language/module-code");
    std::fs::create_dir_all(&harness_dir).expect("create harness dir");
    std::fs::create_dir_all(&test_dir).expect("create test dir");

    for &(name, body) in MINI_HARNESS {
        std::fs::write(harness_dir.join(name), body).expect("write harness");
    }
    std::fs::write(
        test_dir.join("dep_FIXTURE.js"),
        "export let count = 1;\nexport function bump() { count += 1; return count; }\n",
    )
    .expect("write fixture");
    std::fs::write(
        test_dir.join("live-tla.js"),
        "/*---\nflags: [module, async]\n---*/\n\
         import { count, bump } from './dep_FIXTURE.js';\n\
         const before = count;\n\
         const after = await Promise.resolve(bump());\n\
         assert.sameValue(before, 1);\n\
         assert.sameValue(after, 2);\n\
         assert.sameValue(count, 2);\n\
         $DONE();\n",
    )
    .expect("write module test");
    std::fs::write(
        test_dir.join("bad-import.js"),
        "/*---\nflags: [module]\nnegative:\n  phase: resolution\n  type: SyntaxError\n---*/\n\
         import { missing } from './dep_FIXTURE.js';\n\
         void missing;\n",
    )
    .expect("write negative module test");

    let report = execute_module_tree(&dir, "test/language/module-code", RunLimits::default())
        .expect("execute_module_tree");
    let _ = std::fs::remove_dir_all(&dir);

    assert!(report.failed.is_empty(), "failures: {:?}", report.failed);
    assert!(report.skipped.is_empty(), "skipped: {:?}", report.skipped);
    assert_eq!(
        report.passed,
        vec![
            "test/language/module-code/bad-import.js",
            "test/language/module-code/live-tla.js",
        ]
    );
}

// ---- Structured-clone binary wire codec public API tests -------------------

#[test]
fn structured_wire_public_api_round_trips_js_graph() {
    let mut sender = Agent::new().expect("sender");
    let value = sender
        .evaluate(
            r#"
            (function () {
              var shared = { label: "shared", lone: String.fromCharCode(0xD83D, 0x0041) };
              var ab = new ArrayBuffer(8);
              var u32 = new Uint32Array(ab);
              u32[0] = 0x11223344;
              u32[1] = 0x55667788;
              var dv = new DataView(ab, 2, 4);
              var m = new Map([[shared, 123n], ["negZero", -0]]);
              var s = new Set([shared, NaN, true, null, undefined]);
              var root = {
                a: shared,
                b: shared,
                arr: [1, -0, 3.5, 9007199254740993n],
                date: new Date(1700000000000),
                re: /abc+/gi,
                buf: ab,
                view: u32,
                dv: dv,
                map: m,
                set: s,
                err: new TypeError("wire boom"),
                boxedStr: new String("boxed"),
                boxedNum: new Number(42.5),
                boxedBool: new Boolean(true)
              };
              root.self = root;
              return root;
            })()
            "#,
        )
        .expect("build js value");

    let serialized = sender
        .structured_serialize(value, false, &mut ())
        .expect("structured_serialize");
    let bytes = serialized.encode_binary(64 * 1024).expect("encode_binary");
    let decoded = Serialized::decode_binary(&bytes, 64 * 1024).expect("decode_binary");
    let reencoded = decoded
        .encode_binary(64 * 1024)
        .expect("reencode decoded binary");
    assert_eq!(reencoded, bytes, "canonical binary encoding must be stable");

    // Reconstruct in a completely separate Agent and verify every invariant.
    let mut receiver = Agent::new().expect("receiver");
    let cloned = receiver
        .structured_deserialize(&decoded, &mut ())
        .expect("structured_deserialize");
    let global = receiver.intrinsics.global;
    let key = receiver.heap.key("CLONED").expect("key");
    receiver
        .create_data_property_or_throw(global, key, cloned)
        .expect("install CLONED");
    let check = receiver
        .evaluate(
            r#"
            (function (r) {
              if (r.self !== r) return "cycle broken";
              if (r.a !== r.b) return "shared identity broken";
              if (r.a.lone.charCodeAt(0) !== 0xD83D || r.a.lone.charCodeAt(1) !== 0x41) return "lone surrogate broken";
              if (!Object.is(r.arr[1], -0)) return "-0 broken";
              if (r.arr[3] !== 9007199254740993n) return "bigint broken";
              if (r.date.getTime() !== 1700000000000) return "date broken";
              if (r.re.source !== "abc+" || r.re.flags !== "gi") return "regexp broken";
              if (r.view.buffer !== r.buf || r.dv.buffer !== r.buf) return "shared buffer broken";
              if (r.view[0] !== 0x11223344 || r.view[1] !== 0x55667788) return "typedarray data broken";
              if (r.dv.byteOffset !== 2 || r.dv.byteLength !== 4) return "dataview bounds broken";
              if (r.map.get(r.a) !== 123n || !Object.is(r.map.get("negZero"), -0)) return "map broken";
              if (!r.set.has(r.a) || !r.set.has(NaN)) return "set broken";
              if (!(r.err instanceof TypeError) || r.err.message !== "wire boom") return "error broken";
              if (r.boxedStr.valueOf() !== "boxed" || r.boxedNum.valueOf() !== 42.5 || r.boxedBool.valueOf() !== true) return "boxed broken";
              return "ok";
            })(CLONED)
            "#,
        )
        .expect("verify cloned");
    assert_eq!(receiver.display(check), "ok");
}

struct EchoHostCodec;

impl WireHostCodec for EchoHostCodec {
    fn encode_host(&mut self, record: &HostRecord) -> Result<(String, Vec<u8>), WireError> {
        let payload = record
            .data
            .downcast_ref::<Vec<u8>>()
            .ok_or_else(|| WireError::HostCodec("expected Vec<u8>".into()))?;
        Ok((record.interface.to_owned(), payload.clone()))
    }

    fn decode_host(&mut self, tag: &str, bytes: &[u8]) -> Result<HostRecord, WireError> {
        if tag != "Blob" {
            return Err(WireError::UnsupportedHost(tag.to_owned()));
        }
        Ok(HostRecord {
            interface: "Blob",
            data: Arc::new(bytes.to_vec()),
        })
    }
}

#[test]
fn structured_wire_host_codec_and_negative_bounds() {
    let host_val = Serialized::Object(Box::new(SerializedObject::Host(HostRecord {
        interface: "Blob",
        data: Arc::new(b"hello-wire".to_vec()),
    })));

    // Without a host codec, encoding fails with UnsupportedHost.
    assert_eq!(
        host_val.encode_binary(4096),
        Err(WireError::UnsupportedHost("Blob".into()))
    );

    // With a host codec, encoding and decoding round-trip cleanly.
    let mut codec = EchoHostCodec;
    let bytes = host_val
        .encode_binary_with(4096, &mut codec)
        .expect("encode host");
    assert_eq!(
        Serialized::decode_binary(&bytes, 4096).unwrap_err(),
        WireError::UnsupportedHost("Blob".into())
    );
    let decoded = Serialized::decode_binary_with(&bytes, 4096, &mut codec).expect("decode host");
    match decoded {
        Serialized::Object(obj) => match *obj {
            SerializedObject::Host(rec) => {
                assert_eq!(rec.interface, "Blob");
                assert_eq!(
                    rec.data.downcast_ref::<Vec<u8>>().map(Vec::as_slice),
                    Some(&b"hello-wire"[..])
                );
            }
            other => panic!("expected host object, got {other:?}"),
        },
        other => panic!("expected serialized object, got {other:?}"),
    }

    // Exact byte budget boundary on encoding and decoding.
    let exact = host_val.encode_binary_with(bytes.len(), &mut codec);
    assert!(exact.is_ok(), "exact budget should succeed");
    assert_eq!(
        host_val.encode_binary_with(bytes.len() - 1, &mut codec),
        Err(WireError::BudgetExceeded)
    );
    assert_eq!(
        Serialized::decode_binary_with(&bytes, 4, &mut codec).unwrap_err(),
        WireError::BudgetExceeded
    );

    // Malformed / hostile payloads fail safely without panicking.
    assert_eq!(
        Serialized::decode_binary(b"NOPE\x01\x00", 1024).unwrap_err(),
        WireError::InvalidHeader
    );
    assert_eq!(
        Serialized::decode_binary(b"RSCL\x99\x00", 1024).unwrap_err(),
        WireError::InvalidHeader
    );
    assert_eq!(
        Serialized::decode_binary(b"RSCL\x01", 1024).unwrap_err(),
        WireError::UnexpectedEof
    );
    assert_eq!(
        Serialized::decode_binary(b"RSCL\x01\x00\x00", 1024).unwrap_err(),
        WireError::TrailingBytes
    );
    assert_eq!(
        Serialized::decode_binary(b"RSCL\x01\xFE", 1024).unwrap_err(),
        WireError::InvalidTag(0xFE)
    );
    // Invalid field value (boolean byte outside 0..=1).
    assert_eq!(
        Serialized::decode_binary(b"RSCL\x01\x10\x02", 1024).unwrap_err(),
        WireError::InvalidValue("non-boolean flag byte")
    );
    // Out-of-range Reference decodes (may reference transferred objects) but
    // fails cleanly on structured_deserialize without a matching transfer.
    let dangling =
        Serialized::decode_binary(b"RSCL\x01\x07\x05\x00\x00\x00", 1024).expect("decode reference");
    let mut receiver = Agent::new().expect("receiver");
    assert!(receiver.structured_deserialize(&dangling, &mut ()).is_err());
}

// ---- Language conformance regression tests (TD-139, TD-140, TD-141) --------

#[test]
fn regression_td139_delete_super_and_sloppy_super_assign() {
    let out = eval_text(
        r#"
        var log = [];
        var badKey = { toString() { log.push("toString"); return "x"; } };
        var obj = {
          m() {
            try { delete super[badKey]; } catch (e) { log.push(e.name); }
          }
        };
        obj.m();

        // Uninitialized `this` must throw ReferenceError before evaluating computed key.
        var baseCalled = false;
        class Base { constructor() { baseCalled = true; } }
        class Derived extends Base {
          constructor() {
            try { delete super[(super(), 0)]; } catch (e) { log.push("tdz:" + e.name); }
          }
        }
        try { new Derived(); } catch (e) {}
        log.push("baseCalled:" + baseCalled);

        // Sloppy super assignment to non-writable property must not throw.
        var proto = {};
        Object.defineProperty(proto, "ro", { value: 1, writable: false });
        var child = {
          __proto__: proto,
          setRo() { super.ro = 2; return this.ro; }
        };
        log.push("sloppyRo:" + child.setRo());

        // Compound super[expr] evaluates GetSuperBase before ToPropertyKey.
        var p1 = { x: 10 };
        var p2 = { x: 20 };
        var box = {
          __proto__: p1,
          inc() {
            var k = { toString() { Object.setPrototypeOf(box, p2); return "x"; } };
            super[k] += 5;
          }
        };
        box.inc();
        log.push("superCompound:" + box.x);
        log.join(",")
        "#,
    );
    assert_eq!(
        out,
        "ReferenceError,tdz:ReferenceError,baseCalled:false,sloppyRo:1,superCompound:15"
    );
}

#[test]
fn regression_td139_with_proxy_and_eval_reference_order() {
    let out = eval_text(
        r#"
        // `with` over Proxy calls `has` / `@@unscopables` once per reference.
        var log = [];
        var proxy = new Proxy({ fn() { return 7; }, n: 10 }, {
          has(t, k) { log.push("has:" + String(k)); return Reflect.has(t, k); },
          get(t, k, r) { log.push("get:" + String(k)); return Reflect.get(t, k, r); },
          set(t, k, v, r) { log.push("set:" + String(k)); return Reflect.set(t, k, v, r); }
        });
        var callRes = 0;
        with (proxy) { fn(); }
        callRes = 7;
        var callLog = log.join("|");

        log = [];
        with (proxy) { n++; }
        var incLog = log.join("|");

        // Assignment and compound assignment preserve the pre-RHS declarative reference.
        var x = 3;
        var inner1 = (function () { x = (eval("var x;"), 9); return x; })();
        var xAfter1 = x;
        var inner2 = (function () { x *= (eval("var x = 2;"), 4); return x; })();
        var xAfter2 = x;

        [callRes, callLog, incLog, String(inner1), xAfter1, inner2, xAfter2].join(";")
        "#,
    );
    assert_eq!(
        out,
        "7;has:fn|get:Symbol(Symbol.unscopables)|has:fn|get:fn;\
         has:n|get:Symbol(Symbol.unscopables)|has:n|get:n|has:n|set:n;\
         undefined;9;2;36"
    );
}

#[test]
fn regression_td140_destructuring_assignment_target_order_and_close() {
    let out = eval_text(
        r#"
        // Target reference evaluated before iterator.next(), and iterator closed on target throw.
        var nextCount = 0, returnCount = 0;
        var iterable = {
          [Symbol.iterator]() {
            return {
              next() { nextCount++; return { value: 1, done: false }; },
              return() { returnCount++; return { done: true }; }
            };
          }
        };
        function boom() { throw new Error("target-err"); }
        var caught = "";
        try {
          [ {}[boom()] ] = iterable;
        } catch (e) {
          caught = e.message;
        }

        // Rest target evaluated before draining iterator; generator return() closes iterator.
        var restReturn = 0;
        var restIterable = {
          [Symbol.iterator]() {
            return {
              return() { restReturn++; return { done: true }; }
            };
          }
        };
        function* g() {
          [...{}[yield]] = restIterable;
        }
        var it = g();
        it.next();
        it.return(42);

        // Object destructuring evaluates target reference before reading source property.
        var order = [];
        var src = { get p() { order.push("get"); return 1; } };
        var dst = { set q(v) { order.push("set"); } };
        var sk = { toString() { order.push("sk"); return "p"; } };
        var tk = { toString() { order.push("tk"); return "q"; } };
        ({ [sk]: (order.push("t"), dst)[(order.push("tk-expr"), tk)] } = src);

        [caught, nextCount, returnCount, restReturn, order.join(",")].join(";")
        "#,
    );
    assert_eq!(out, "target-err;0;1;1;sk,t,tk-expr,get,tk,set");
}

#[test]
fn regression_td141_derived_return_override_fn_name_and_eval() {
    let out = eval_text(
        r#"
        // 1. Derived constructor return override inside try/catch is uncatchable.
        class C1 extends class {} {
          constructor() {
            super();
            try { return 0; } catch (e) { return {}; }
          }
        }
        var c1Err = "";
        try { new C1(); } catch (e) { c1Err = e.name; }

        // 2. super() via arrow function in finally initializes `this` before return check.
        class C2 extends class {} {
          constructor() {
            var init = () => super();
            try { return; } finally { init(); }
          }
        }
        var c2Type = typeof new C2();

        // 3. Computed symbol keys set function names per §10.2.9.
        var namedSym = Symbol("demo");
        var anonSym = Symbol();
        var o = {
          [namedSym]: function () {},
          [anonSym]: () => {}
        };
        var o2 = {
          get [anonSym]() {},
          set [namedSym](v) {}
        };
        class M {
          [namedSym]() {}
          get [anonSym]() {}
        }
        var names = [
          o[namedSym].name,
          o[anonSym].name,
          Object.getOwnPropertyDescriptor(o2, anonSym).get.name,
          Object.getOwnPropertyDescriptor(o2, namedSym).set.name,
          M.prototype[namedSym].name,
          Object.getOwnPropertyDescriptor(M.prototype, anonSym).get.name,
          ({ [namedSym]: class {} })[namedSym].name
        ].join("|");

        // 4. Direct eval with spread sees local scope.
        var spreadEval = (function () {
          var secret = 99;
          return eval(...["secret"]);
        })();

        // 5. Parameter default sloppy eval redeclaring a formal parameter throws SyntaxError,
        //    while arrow parameter default declaring `arguments` succeeds.
        var paramErr = "";
        try { (function (a = eval("var a = 1")) {})(); } catch (e) { paramErr = e.name; }
        var arrowArgs = ((a = eval("var arguments = 5; arguments")) => a)();

        [c1Err, c2Type, names, spreadEval, paramErr, String(arrowArgs)].join(";")
        "#,
    );
    assert_eq!(
        out,
        "TypeError;object;[demo]||get |set [demo]|[demo]|get |[demo];99;SyntaxError;5"
    );
}
