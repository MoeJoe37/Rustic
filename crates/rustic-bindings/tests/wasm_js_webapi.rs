//! WebAssembly JS API 3.0 and Web API (WPT `wasm/jsapi` & `wasm/webapi`)
//! conformance tests.

use std::cell::{Ref, RefCell, RefMut};
use std::rc::Rc;

use rustic_bindings::page::{self, PageTree};
use rustic_dom::{Document, DocumentLimits};
use rustic_js::runtime::{Agent, Value};

#[derive(Debug)]
struct Tree(RefCell<Document>);

impl PageTree for Tree {
    fn read(&self) -> Option<Ref<'_, Document>> {
        self.0.try_borrow().ok()
    }

    fn write(&self) -> Option<RefMut<'_, Document>> {
        self.0.try_borrow_mut().ok()
    }
}

fn new_agent() -> Agent {
    let document = Document::new(DocumentLimits::default()).unwrap();
    let mut agent = Agent::new().unwrap();
    if let Err(err) = page::install(&mut agent, Rc::new(Tree(RefCell::new(document)))) {
        if let rustic_js::runtime::Abrupt::Throw(value) = err {
            panic!("page::install threw: {}", agent.describe_value(value));
        }
        panic!("page::install failed: {err:?}");
    }
    agent.heap.set_gc_stress(true);
    agent
}

fn run_script(agent: &mut Agent, source: &str) {
    let outcome = agent.evaluate(source);
    if let Err(rustic_js::EvalError::Throw(value)) = outcome {
        panic!("JS threw: {}", agent.describe_value(value));
    }
    assert_eq!(outcome.unwrap(), Value::TRUE);
}

const HELPERS: &str = r#"
    function assert(ok, msg) { if (!ok) throw new Error('FAIL: ' + msg); }
    function thrown(fn) {
        try { fn(); } catch (e) { return e; }
        throw new Error('expected exception, nothing thrown');
    }
    function rejects(Ctor, fn, msg) {
        const e = thrown(fn);
        if (!(e instanceof Ctor)) {
            throw new Error('FAIL (' + msg + '): expected ' + Ctor.name + ', got ' + e);
        }
    }
    const section = (id, bytes) => [id, bytes.length, ...bytes];
    const body = (code) => [code.length + 1, 0, ...code];
    const name = (s) => [s.length, ...[...s].map(c => c.charCodeAt(0))];
    const wasm = (...sections) => Uint8Array.from([0, 97, 115, 109, 1, 0, 0, 0, ...sections.flat()]);
"#;

#[test]
fn wpt_jsapi_gc_i31ref_signed_31bit_boundary_and_range_errors() {
    let mut agent = new_agent();
    run_script(
        &mut agent,
        &format!(
            "{HELPERS}\n{}",
            r#"
        // Type 0: (i32) -> (i31ref)         [0x60, 1, 0x7f, 1, 0x6c]
        // Type 1: (i31ref) -> (i32)         [0x60, 1, 0x6c, 1, 0x7f]
        // Type 2: (i31ref) -> (i31ref)      [0x60, 1, 0x6c, 1, 0x6c]
        // Type 3: ((ref i31)) -> (i32)      [0x60, 1, 0x64, 0x6c, 1, 0x7f]
        const bytes = wasm(
            section(1, [
                4,
                0x60, 1, 0x7f, 1, 0x6c,
                0x60, 1, 0x6c, 1, 0x7f,
                0x60, 1, 0x6c, 1, 0x6c,
                0x60, 1, 0x64, 0x6c, 1, 0x7f,
            ]),
            section(3, [4, 0, 1, 2, 3]),
            section(7, [
                4,
                ...name('make'), 0, 0,
                ...name('read'), 0, 1,
                ...name('id'), 0, 2,
                ...name('nonnull'), 0, 3,
            ]),
            section(10, [
                4,
                // make: local.get 0; ref.i31; end
                ...body([0x20, 0, 0xfb, 28, 0x0b]),
                // read: local.get 0; ref.is_null; if (result i32) i32.const -999 else local.get 0; i31.get_s end
                ...body([0x20, 0, 0xd1, 0x04, 0x7f, 0x41, 0x99, 0x78, 0x05, 0x20, 0, 0xfb, 29, 0x0b, 0x0b]),
                // id: local.get 0; end
                ...body([0x20, 0, 0x0b]),
                // nonnull: local.get 0; i31.get_s; end
                ...body([0x20, 0, 0xfb, 29, 0x0b]),
            ]),
        );
        const e = new WebAssembly.Instance(new WebAssembly.Module(bytes)).exports;
        assert(e.make(0) === 0, 'i31 zero');
        assert(e.make(1) === 1, 'i31 one');
        assert(e.make(-1) === -1, 'i31 minus one');
        assert(e.make(0x3fffffff) === 1073741823, 'i31 max signed');
        assert(e.make(0x40000000) === -1073741824, 'i31 min signed (sign extended)');
        assert(e.make(-1073741824) === -1073741824, 'i31 negative min');

        assert(e.id(null) === null, 'nullable i31ref accepts null');
        assert(e.read(null) === -999, 'null i31ref is_null');
        assert(e.read(42) === 42, 'JS number to i31ref');
        assert(e.read(-1) === -1, 'JS -1 to i31ref');
        assert(e.read(1073741823) === 1073741823, 'JS max i31');
        assert(e.read(-1073741824) === -1073741824, 'JS min i31');
        assert(e.nonnull(7) === 7, 'non-null i31ref accepts valid i31');

        rejects(TypeError, () => e.nonnull(null), 'non-null i31ref rejects null');
        rejects(TypeError, () => e.id(1073741824), 'i31ref rejects 2^30');
        rejects(TypeError, () => e.id(-1073741825), 'i31ref rejects -2^30 - 1');
        rejects(TypeError, () => e.id(1.5), 'i31ref rejects fraction');
        rejects(TypeError, () => e.id(NaN), 'i31ref rejects NaN');
        rejects(TypeError, () => e.id(Infinity), 'i31ref rejects Infinity');
        rejects(TypeError, () => e.id('42'), 'i31ref rejects string');
        rejects(TypeError, () => e.id({}), 'i31ref rejects object');
        rejects(TypeError, () => e.id(undefined), 'i31ref rejects undefined');
        true
        "#
        ),
    );
}

#[test]
fn wpt_jsapi_gc_structref_arrayref_anyref_eqref_opaque_handles_and_identity() {
    let mut agent = new_agent();
    run_script(
        &mut agent,
        &format!(
            "{HELPERS}\n{}",
            r#"
        // Type 0: struct { mut i32 }                [0x5f, 1, 0x7f, 1]
        // Type 1: array (mut i32)                   [0x5e, 0x7f, 1]
        // Type 2: (i32) -> (structref)              [0x60, 1, 0x7f, 1, 0x6b]
        // Type 3: (structref) -> (i32)              [0x60, 1, 0x6b, 1, 0x7f]
        // Type 4: (i32) -> (arrayref)               [0x60, 1, 0x7f, 1, 0x6a]
        // Type 5: (arrayref) -> (i32)               [0x60, 1, 0x6a, 1, 0x7f]
        // Type 6: (anyref) -> (anyref)              [0x60, 1, 0x6e, 1, 0x6e]
        // Type 7: (eqref) -> (eqref)                [0x60, 1, 0x6d, 1, 0x6d]
        // Type 8: (nullref) -> (nullref)            [0x60, 1, 0x71, 1, 0x71]
        // Type 9: () -> (structref)                 [0x60, 0, 1, 0x6b]
        // Type 10: (anyref) -> (externref)          [0x60, 1, 0x6e, 1, 0x6f]
        // Type 11: (externref) -> (anyref)          [0x60, 1, 0x6f, 1, 0x6e]
        const bytes = wasm(
            section(1, [
                12,
                0x5f, 1, 0x7f, 1,
                0x5e, 0x7f, 1,
                0x60, 1, 0x7f, 1, 0x6b,
                0x60, 1, 0x6b, 1, 0x7f,
                0x60, 1, 0x7f, 1, 0x6a,
                0x60, 1, 0x6a, 1, 0x7f,
                0x60, 1, 0x6e, 1, 0x6e,
                0x60, 1, 0x6d, 1, 0x6d,
                0x60, 1, 0x71, 1, 0x71,
                0x60, 0, 1, 0x6b,
                0x60, 1, 0x6e, 1, 0x6f,
                0x60, 1, 0x6f, 1, 0x6e,
            ]),
            section(3, [10, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]),
            // Global 0: (mut structref) = ref.null struct
            section(6, [1, 0x6b, 1, 0xd0, 0x6b, 0x0b]),
            section(7, [
                10,
                ...name('newStruct'), 0, 0,
                ...name('readStruct'), 0, 1,
                ...name('newArray'), 0, 2,
                ...name('arrayLen'), 0, 3,
                ...name('idAny'), 0, 4,
                ...name('idEq'), 0, 5,
                ...name('idNull'), 0, 6,
                ...name('singleton'), 0, 7,
                ...name('toExtern'), 0, 8,
                ...name('fromExtern'), 0, 9,
            ]),
            section(10, [
                10,
                // newStruct: local.get 0; struct.new 0; end
                ...body([0x20, 0, 0xfb, 0, 0, 0x0b]),
                // readStruct: local.get 0; ref.cast (ref 0); struct.get 0 0; end
                ...body([0x20, 0, 0xfb, 22, 0, 0xfb, 2, 0, 0, 0x0b]),
                // newArray: local.get 0; array.new_default 1; end
                ...body([0x20, 0, 0xfb, 7, 1, 0x0b]),
                // arrayLen: local.get 0; array.len; end
                ...body([0x20, 0, 0xfb, 15, 0x0b]),
                // idAny
                ...body([0x20, 0, 0x0b]),
                // idEq
                ...body([0x20, 0, 0x0b]),
                // idNull
                ...body([0x20, 0, 0x0b]),
                // singleton: global.get 0; ref.is_null; if i32.const 99; struct.new 0; global.set 0 end; global.get 0
                ...body([0x23, 0, 0xd1, 0x04, 0x40, 0x41, 0xe3, 0x00, 0xfb, 0, 0, 0x24, 0, 0x0b, 0x23, 0, 0x0b]),
                // toExtern: local.get 0; extern.convert_any; end
                ...body([0x20, 0, 0xfb, 27, 0x0b]),
                // fromExtern: local.get 0; any.convert_extern; end
                ...body([0x20, 0, 0xfb, 26, 0x0b]),
            ]),
        );
        const e = new WebAssembly.Instance(new WebAssembly.Module(bytes)).exports;
        const s = e.newStruct(42);
        assert(typeof s === 'object' && s !== null, 'structref exposed as object');
        assert(Object.getPrototypeOf(s) === null, 'GC handle has null prototype');
        assert(!Object.isExtensible(s), 'GC handle is non-extensible');
        rejects(TypeError, () => { 'use strict'; s.x = 1; }, 'GC handle rejects property writes');
        assert(e.readStruct(s) === 42, 'structref round-trip');

        const s1 = e.singleton();
        const s2 = e.singleton();
        assert(s1 === s2, 'same GC object preserves JS === identity');
        assert(e.readStruct(s1) === 99, 'singleton field value');

        const a = e.newArray(5);
        assert(Object.getPrototypeOf(a) === null && !Object.isExtensible(a), 'arrayref opaque handle');
        assert(e.arrayLen(a) === 5, 'arrayref round-trip');
        assert(a !== s, 'distinct GC objects are !==');

        // Type mismatches at the JS boundary throw TypeError.
        rejects(TypeError, () => e.readStruct(a), 'arrayref rejected for structref');
        rejects(TypeError, () => e.arrayLen(s), 'structref rejected for arrayref');
        rejects(TypeError, () => e.readStruct({}), 'plain JS object rejected for structref');
        rejects(TypeError, () => e.arrayLen({}), 'plain JS object rejected for arrayref');

        // eqref accepts GC objects, i31 ints, and null, but rejects plain JS objects/strings.
        assert(e.idEq(s) === s, 'eqref preserves structref');
        assert(e.idEq(a) === a, 'eqref preserves arrayref');
        assert(e.idEq(123) === 123, 'eqref preserves i31');
        assert(e.idEq(null) === null, 'eqref preserves null');
        rejects(TypeError, () => e.idEq({}), 'eqref rejects plain JS object');
        rejects(TypeError, () => e.idEq('hi'), 'eqref rejects string');

        // anyref accepts GC objects, i31 ints, and arbitrary JS values.
        const jsObj = { k: 1 };
        const sym = Symbol('s');
        assert(e.idAny(s) === s, 'anyref preserves structref');
        assert(e.idAny(jsObj) === jsObj, 'anyref preserves JS object');
        assert(e.idAny(sym) === sym, 'anyref preserves symbol');
        assert(e.idAny('hello') === 'hello', 'anyref preserves string');
        assert(e.idAny(-7) === -7, 'anyref preserves i31');
        assert(e.idAny(null) === null, 'anyref preserves null');

        // extern.convert_any / any.convert_extern round-trip GC objects and i31.
        const extStruct = e.toExtern(s);
        assert(extStruct === s, 'extern.convert_any preserves GC object identity');
        assert(e.readStruct(e.fromExtern(extStruct)) === 42, 'any.convert_extern recovers structref');
        assert(e.toExtern(77) === 77, 'extern.convert_any converts i31');

        // nullref accepts only null.
        assert(e.idNull(null) === null, 'nullref accepts null');
        rejects(TypeError, () => e.idNull(s), 'nullref rejects structref');
        rejects(TypeError, () => e.idNull(0), 'nullref rejects number');
        true
        "#
        ),
    );
}

#[test]
fn wpt_jsapi_exnref_and_exception_tag_roundtrip() {
    let mut agent = new_agent();
    run_script(
        &mut agent,
        &format!(
            "{HELPERS}\n{}",
            r#"
        // Type 0: (i32) -> ()               tag signature
        // Type 1: (i32) -> (exnref)         catch_exn
        // Type 2: (exnref) -> ()            rethrow_exn
        // Type 3: (exnref) -> (exnref)      id_exn
        // Type 4: ((ref exn)) -> ()         nonnull_exn
        const bytes = wasm(
            section(1, [
                5,
                0x60, 1, 0x7f, 0,
                0x60, 1, 0x7f, 1, 0x69,
                0x60, 1, 0x69, 0,
                0x60, 1, 0x69, 1, 0x69,
                0x60, 1, 0x64, 0x69, 0,
            ]),
            section(2, [1, ...name('m'), ...name('tag'), 4, 0, 0]),
            section(3, [4, 1, 2, 3, 4]),
            section(7, [
                4,
                ...name('catchExn'), 0, 0,
                ...name('rethrowExn'), 0, 1,
                ...name('idExn'), 0, 2,
                ...name('nonnullExn'), 0, 3,
            ]),
            section(10, [
                4,
                // catchExn(v): block (result exnref) try_table (catch_all_ref 0) local.get 0; throw 0 end; ref.null exn end
                ...body([0x02, 0x69, 0x1f, 0x40, 1, 3, 0, 0x20, 0, 0x08, 0, 0x0b, 0xd0, 0x69, 0x0b, 0x0b]),
                // rethrowExn(e): local.get 0; throw_ref; end
                ...body([0x20, 0, 0x0a, 0x0b]),
                // idExn(e): local.get 0; end
                ...body([0x20, 0, 0x0b]),
                // nonnullExn(e): local.get 0; drop; end
                ...body([0x20, 0, 0x1a, 0x0b]),
            ]),
        );
        const tag = new WebAssembly.Tag({ parameters: ['i32'] });
        const e = new WebAssembly.Instance(new WebAssembly.Module(bytes), { m: { tag } }).exports;

        const exnRef = e.catchExn(1234);
        assert(typeof exnRef === 'object' && exnRef !== null, 'exnref exposed as opaque object');
        assert(Object.getPrototypeOf(exnRef) === null, 'exnref has null prototype');
        assert(!Object.isExtensible(exnRef), 'exnref is non-extensible');
        assert(e.idExn(exnRef) === exnRef, 'exnref round-trip preserves identity');
        assert(e.idExn(null) === null, 'nullable exnref accepts null');

        const rethrown = thrown(() => e.rethrowExn(exnRef));
        assert(rethrown instanceof WebAssembly.Exception, 'throw_ref throws WebAssembly.Exception');
        assert(rethrown.is(tag) && rethrown.getArg(tag, 0) === 1234, 'rethrown exception keeps tag and payload');

        // Null exnref traps with RuntimeError on throw_ref; non-null param rejects null with TypeError.
        rejects(WebAssembly.RuntimeError, () => e.rethrowExn(null), 'throw_ref null traps');
        rejects(TypeError, () => e.nonnullExn(null), 'non-null exnref rejects null');
        rejects(TypeError, () => e.idExn({}), 'exnref rejects plain object');
        rejects(TypeError, () => e.idExn(42), 'exnref rejects number');

        // Tag with GC/i31/exnref parameters + Exception payload round-trip.
        const gcTag = new WebAssembly.Tag({ parameters: ['i31ref', 'anyref', 'exnref'] });
        const ex = new WebAssembly.Exception(gcTag, [-5, 'payload', exnRef], { traceStack: true });
        assert(ex.is(gcTag), 'gcTag matches');
        assert(ex.getArg(gcTag, 0) === -5, 'i31ref exception arg');
        assert(ex.getArg(gcTag, 1) === 'payload', 'anyref exception arg');
        assert(ex.getArg(gcTag, 2) === exnRef, 'exnref exception arg');
        assert(typeof ex.stack === 'string', 'traceStack produces string stack');
        rejects(TypeError, () => new WebAssembly.Exception(WebAssembly.JSTag, ['x']), 'JSTag cannot be constructed');
        true
        "#
        ),
    );
}

#[test]
fn wpt_jsapi_global_and_table_gc_and_exnref_types() {
    let mut agent = new_agent();
    run_script(
        &mut agent,
        &format!(
            "{HELPERS}\n{}",
            r#"
        // Standalone GC & exnref globals
        const gAny = new WebAssembly.Global({ value: 'anyref', mutable: true });
        assert(gAny.value === null && gAny.valueOf() === null, 'anyref global defaults to null');
        const obj = { ok: true };
        gAny.value = obj;
        assert(gAny.value === obj, 'anyref global stores JS object');
        gAny.value = -42;
        assert(gAny.value === -42, 'anyref global stores i31');

        const gI31 = new WebAssembly.Global({ value: 'i31ref', mutable: true }, 100);
        assert(gI31.value === 100, 'i31ref global initial');
        gI31.value = -100;
        assert(gI31.value === -100, 'i31ref global update');
        rejects(TypeError, () => { gI31.value = {}; }, 'i31ref global rejects object');
        rejects(TypeError, () => { gI31.value = 1073741824; }, 'i31ref global rejects out-of-range int');

        const gImm = new WebAssembly.Global({ value: 'eqref', mutable: false }, 7);
        assert(gImm.value === 7, 'immutable eqref global');
        rejects(TypeError, () => { gImm.value = 8; }, 'immutable global rejects set');

        const gNull = new WebAssembly.Global({ value: 'nullref', mutable: true });
        assert(gNull.value === null, 'nullref global defaults to null');
        rejects(TypeError, () => { gNull.value = 1; }, 'nullref global rejects non-null');

        // Standalone GC tables (funcref alias, anyref, i31ref, eqref) + table64
        const tFunc = new WebAssembly.Table({ element: 'funcref', initial: 1, maximum: 2 });
        assert(tFunc.length === 1 && tFunc.get(0) === null, 'funcref table alias works');

        const tI31 = new WebAssembly.Table({ element: 'i31ref', initial: 2, maximum: 4 }, 5);
        assert(tI31.length === 2 && tI31.get(0) === 5 && tI31.get(1) === 5, 'i31ref table init');
        tI31.set(1, -9);
        assert(tI31.get(1) === -9, 'i31ref table set/get');
        assert(tI31.grow(2, 11) === 2 && tI31.length === 4 && tI31.get(3) === 11, 'i31ref table grow');
        rejects(TypeError, () => tI31.set(0, {}), 'i31ref table rejects object');
        rejects(RangeError, () => tI31.get(4), 'i31ref table oob get');
        rejects(RangeError, () => tI31.grow(1), 'i31ref table max exceeded');

        const t64 = new WebAssembly.Table({ element: 'anyref', address: 'i64', initial: 1n, maximum: 3n }, 'a');
        assert(t64.length === 1n && t64.get(0n) === 'a', 'table64 anyref');
        assert(t64.grow(2n, 'b') === 1n && t64.length === 3n && t64.get(2n) === 'b', 'table64 grow');
        rejects(TypeError, () => t64.get(0), 'table64 rejects Number index');

        // Export an anyref table from a Wasm module and share live state with JS
        const mod = new WebAssembly.Module(wasm(
            section(1, [2, 0x60, 1, 0x7f, 1, 0x6e, 0x60, 2, 0x7f, 0x6e, 0]),
            section(3, [2, 0, 1]),
            section(4, [1, 0x6e, 1, 2, 4]),
            section(7, [3, ...name('get'), 0, 0, ...name('set'), 0, 1, ...name('t'), 1, 0]),
            section(10, [
                2,
                ...body([0x20, 0, 0x25, 0, 0x0b]),
                ...body([0x20, 0, 0x20, 1, 0x26, 0, 0x0b]),
            ]),
        ));
        const inst = new WebAssembly.Instance(mod).exports;
        const sharedTable = inst.t;
        assert(sharedTable instanceof WebAssembly.Table && sharedTable.length === 2, 'exported anyref table');
        sharedTable.set(0, 17);
        assert(inst.get(0) === 17, 'Wasm reads i31 written by JS into exported anyref table');
        const tagObj = { tag: 'live' };
        inst.set(1, tagObj);
        assert(sharedTable.get(1) === tagObj, 'JS reads host object written by Wasm');

        // Standalone exnref table can be imported into a Wasm module and grown
        const exnTable = new WebAssembly.Table({ element: 'exnref', initial: 1, maximum: 2 });
        const exnMod = new WebAssembly.Module(wasm(
            section(1, [1, 0x60, 1, 0x7f, 1, 0x69]),
            section(2, [1, ...name('m'), ...name('t'), 1, 0x69, 0, 1]),
            section(3, [1, 0]),
            section(7, [2, ...name('get'), 0, 0, ...name('t'), 1, 0]),
            section(10, [1, ...body([0x20, 0, 0x25, 0, 0x0b])]),
        ));
        const exnInst = new WebAssembly.Instance(exnMod, { m: { t: exnTable } }).exports;
        assert(exnInst.t === exnTable && exnInst.get(0) === null, 'imported exnref table');
        assert(exnTable.grow(1) === 1 && exnTable.length === 2 && exnInst.get(1) === null, 'imported exnref table grow');
        true
        "#
        ),
    );
}

#[test]
fn wpt_jsapi_memory_buffer_detachment_resize_and_memory64() {
    let mut agent = new_agent();
    run_script(
        &mut agent,
        &format!(
            "{HELPERS}\n{}",
            r#"
        // Fixed memory detaches old buffer on grow()
        const mem = new WebAssembly.Memory({ initial: 1, maximum: 3 });
        const b1 = mem.buffer;
        assert(b1.byteLength === 65536 && mem.buffer === b1, 'cached fixed buffer');
        const v1 = new Uint8Array(b1);
        v1[0] = 0xab;
        assert(mem.grow(1) === 1, 'grow returns old page count');
        assert(b1.byteLength === 0, 'old fixed buffer detached on grow');
        const b2 = mem.buffer;
        assert(b2 !== b1 && b2.byteLength === 131072, 'new fixed buffer reflects growth');
        assert(new Uint8Array(b2)[0] === 0xab, 'bytes preserved across grow');
        rejects(RangeError, () => mem.grow(2), 'exceeding maximum throws RangeError');
        rejects(TypeError, () => mem.grow(-1), 'negative grow throws TypeError');

        // Resizable buffer mode + ArrayBuffer.prototype.resize
        const rb = mem.toResizableBuffer();
        assert(b2.byteLength === 0, 'switching to resizable detaches fixed buffer');
        assert(rb.resizable && rb.byteLength === 131072 && rb.maxByteLength === 3 * 65536, 'resizable metadata');
        rb.resize(3 * 65536);
        assert(rb.byteLength === 3 * 65536 && mem.buffer === rb, 'resize grows memory in place');
        rejects(RangeError, () => rb.resize(2 * 65536), 'shrinking Wasm memory throws RangeError');
        const fb = mem.toFixedLengthBuffer();
        assert(rb.byteLength === 0 && !fb.resizable && fb.byteLength === 3 * 65536, 'switch back to fixed');

        // Shared memory exposes SharedArrayBuffer that never detaches
        const smem = new WebAssembly.Memory({ initial: 1, maximum: 2, shared: true });
        const sb1 = smem.buffer;
        assert(sb1 instanceof SharedArrayBuffer && sb1.byteLength === 65536, 'shared buffer');
        assert(smem.grow(1) === 1, 'shared grow');
        assert(sb1.byteLength === 65536, 'shared buffer never detaches');
        assert(smem.buffer.byteLength === 131072, 'refreshed shared buffer has new size');

        // Memory64 uses BigInt counts
        const m64 = new WebAssembly.Memory({ initial: 1n, maximum: 2n, address: 'i64' });
        assert(m64.grow(1n) === 1n && m64.buffer.byteLength === 131072, 'memory64 grow');
        rejects(TypeError, () => m64.grow(1), 'memory64 rejects Number delta');

        // Negative constructor checks
        rejects(TypeError, () => WebAssembly.Memory({ initial: 1 }), 'Memory requires new');
        rejects(TypeError, () => new WebAssembly.Memory({ initial: 1, shared: true }), 'shared requires maximum');
        rejects(RangeError, () => new WebAssembly.Memory({ initial: 3, maximum: 2 }), 'initial > maximum');
        rejects(TypeError, () => WebAssembly.Memory.prototype.grow.call({}, 1), 'brand check');
        true
        "#
        ),
    );
}

#[test]
fn wpt_jsapi_module_instance_validate_compile_instantiate_and_errors() {
    let mut agent = new_agent();
    run_script(
        &mut agent,
        &format!(
            "{HELPERS}\n{}",
            r#"
        // Module with custom section, import, export, and a trapping export
        const customPayload = [1, 2, 3, 4];
        const customBody = [...name('meta'), ...customPayload];
        const bytes = wasm(
            section(0, customBody),
            section(1, [2, 0x60, 1, 0x7f, 1, 0x7f, 0x60, 0, 0]),
            section(2, [1, ...name('env'), ...name('inc'), 0, 0]),
            section(3, [2, 0, 1]),
            section(7, [2, ...name('callInc'), 0, 1, ...name('trap'), 0, 2]),
            section(10, [
                2,
                ...body([0x20, 0, 0x10, 0, 0x0b]),
                ...body([0x00, 0x0b]),
            ]),
        );

        assert(WebAssembly.validate(bytes), 'valid module');
        assert(!WebAssembly.validate(Uint8Array.of(0, 97, 115, 109)), 'truncated module invalid');
        rejects(TypeError, () => WebAssembly.validate({}), 'validate rejects non-BufferSource');

        const mod = new WebAssembly.Module(bytes);
        const imps = WebAssembly.Module.imports(mod);
        const exps = WebAssembly.Module.exports(mod);
        const secs = WebAssembly.Module.customSections(mod, 'meta');
        assert(imps.length === 1 && imps[0].module === 'env' && imps[0].name === 'inc' && imps[0].kind === 'function', 'imports metadata');
        assert(exps.length === 2 && exps[0].name === 'callInc' && exps[1].name === 'trap', 'exports metadata');
        assert(secs.length === 1 && new Uint8Array(secs[0]).join() === '1,2,3,4', 'customSections');
        assert(WebAssembly.Module.customSections(mod, 'missing').length === 0, 'missing customSection');

        const inst = new WebAssembly.Instance(mod, { env: { inc: x => x + 1 } });
        assert(Object.getPrototypeOf(inst.exports) === null, 'exports null prototype');
        assert(Object.isFrozen(inst.exports), 'exports object frozen');
        assert(inst.exports.callInc(41) === 42, 'imported JS function call');
        rejects(WebAssembly.RuntimeError, () => inst.exports.trap(), 'unreachable traps with RuntimeError');

        // LinkError & TypeError negative tests
        rejects(TypeError, () => new WebAssembly.Instance(mod), 'missing importObject throws TypeError');
        rejects(TypeError, () => new WebAssembly.Instance(mod, { env: 123 }), 'non-object namespace throws TypeError');
        rejects(WebAssembly.LinkError, () => new WebAssembly.Instance(mod, { env: { inc: 42 } }), 'non-callable function import throws LinkError');

        // Error constructors: Error subclass, callable with or without new, cause option
        for (const [Ctor, expectedName] of [
            [WebAssembly.CompileError, 'CompileError'],
            [WebAssembly.LinkError, 'LinkError'],
            [WebAssembly.RuntimeError, 'RuntimeError'],
        ]) {
            const e1 = new Ctor('boom', { cause: 7 });
            const e2 = Ctor('boom2');
            assert(e1 instanceof Error && e1 instanceof Ctor && e1.name === expectedName, expectedName + ' new');
            assert(e1.message === 'boom' && e1.cause === 7, expectedName + ' cause');
            assert(e2 instanceof Ctor && e2.message === 'boom2', expectedName + ' call');
        }

        // v128 function can be exported, but calling from JS throws TypeError
        const v128Mod = new WebAssembly.Module(wasm(
            section(1, [1, 0x60, 0, 1, 0x7b]),
            section(3, [1, 0]),
            section(7, [1, ...name('vec'), 0, 0]),
            section(10, [1, ...body([0xfd, 0x0c, 0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0, 0x0b])]),
        ));
        const v128Inst = new WebAssembly.Instance(v128Mod);
        rejects(TypeError, () => v128Inst.exports.vec(), 'v128 return throws TypeError');

        // Async compile + instantiate (both BufferSource and Module overloads)
        globalThis.asyncResults = [];
        WebAssembly.compile(bytes).then(m => {
            globalThis.asyncResults.push(m instanceof WebAssembly.Module);
            return WebAssembly.instantiate(m, { env: { inc: x => x + 10 } });
        }).then(i => {
            globalThis.asyncResults.push(i instanceof WebAssembly.Instance && i.exports.callInc(5) === 15);
        });
        WebAssembly.instantiate(bytes, { env: { inc: x => x * 2 } }).then(res => {
            globalThis.asyncResults.push(
                res.module instanceof WebAssembly.Module
                && res.instance instanceof WebAssembly.Instance
                && res.instance.exports.callInc(21) === 42
            );
        });
        WebAssembly.compile(Uint8Array.of(1, 2, 3)).catch(e => {
            globalThis.asyncResults.push(e instanceof WebAssembly.CompileError);
        });
        true
        "#
        ),
    );
    agent.run_jobs().unwrap();
    run_script(
        &mut agent,
        "globalThis.asyncResults.length === 4 && globalThis.asyncResults.every(Boolean)",
    );
}

#[test]
fn wpt_webapi_compile_and_instantiate_streaming_conformance() {
    let mut agent = new_agent();
    run_script(
        &mut agent,
        &format!(
            "{HELPERS}\n{}",
            r#"
        const validBytes = wasm(
            section(1, [1, 0x60, 0, 1, 0x7f]),
            section(3, [1, 0]),
            section(7, [1, ...name('answer'), 0, 0]),
            section(10, [1, ...body([0x41, 42, 0x0b])]),
        );
        const makeResp = (body, mime, status = 200) => {
            const headers = mime === null ? {} : { 'Content-Type': mime };
            return new Response(body, { status, headers });
        };

        globalThis.streamChecks = [];
        const record = (label, p, pred) =>
            p.then(
                v => globalThis.streamChecks.push([label, pred(true, v)]),
                e => globalThis.streamChecks.push([label, pred(false, e)]),
            );

        // Valid compileStreaming & instantiateStreaming (exact MIME, case-insensitive, whitespace-trimmed)
        const r1 = makeResp(validBytes, 'application/wasm');
        record('compile_ok', WebAssembly.compileStreaming(r1), (ok, m) => ok && m instanceof WebAssembly.Module && r1.bodyUsed);
        record('compile_used', WebAssembly.compileStreaming(r1), (ok, e) => !ok && e instanceof TypeError);
        record('compile_case', WebAssembly.compileStreaming(Promise.resolve(makeResp(validBytes, '  APPLICATION/WASM\t'))), (ok, m) => ok && m instanceof WebAssembly.Module);
        record('instantiate_ok', WebAssembly.instantiateStreaming(makeResp(validBytes, 'application/wasm')), (ok, res) =>
            ok && res.module instanceof WebAssembly.Module && res.instance.exports.answer() === 42);

        // Invalid MIME types (including parameters) -> TypeError without disturbing body
        for (const [label, mime] of [
            ['mime_missing', null],
            ['mime_text', 'text/plain'],
            ['mime_octet', 'application/octet-stream'],
            ['mime_param', 'application/wasm; charset=utf-8'],
        ]) {
            const r = makeResp(validBytes, mime);
            record(label, WebAssembly.compileStreaming(r), (ok, e) => !ok && e instanceof TypeError && !r.bodyUsed);
        }

        // Non-OK statuses -> TypeError without disturbing body
        for (const status of [404, 500]) {
            const r = makeResp(validBytes, 'application/wasm', status);
            record('status_' + status, WebAssembly.instantiateStreaming(r), (ok, e) => !ok && e instanceof TypeError && !r.bodyUsed);
        }

        // Non-Response / forged object -> TypeError; rejected Promise -> exact reason
        record('forged', WebAssembly.compileStreaming({ status: 200, headers: { 'Content-Type': 'application/wasm' } }), (ok, e) => !ok && e instanceof TypeError);
        const reason = { custom: 'abort' };
        record('rejected_promise', WebAssembly.instantiateStreaming(Promise.reject(reason)), (ok, e) => !ok && e === reason);

        // Invalid Wasm bytes with valid MIME/status -> CompileError
        record('bad_wasm', WebAssembly.compileStreaming(makeResp(Uint8Array.of(0, 1, 2, 3), 'application/wasm')), (ok, e) => !ok && e instanceof WebAssembly.CompileError);
        true
        "#
        ),
    );
    agent.run_jobs().unwrap();
    run_script(
        &mut agent,
        r#"
        const failed = globalThis.streamChecks.filter(([, ok]) => !ok);
        if (failed.length > 0) throw new Error('stream failures: ' + JSON.stringify(failed));
        globalThis.streamChecks.length === 13
        "#,
    );

    // CSP blocking compilation rejects both compileStreaming and instantiateStreaming with CompileError,
    // while WebAssembly.validate stays allowed.
    page::set_wasm_compilation_policy(
        &mut agent,
        rustic_net::csp::Verdict {
            blocked: true,
            ..Default::default()
        },
    )
    .unwrap();
    run_script(
        &mut agent,
        r#"
        const b = Uint8Array.of(0, 97, 115, 109, 1, 0, 0, 0);
        globalThis.cspBlocked = 0;
        const onFail = e => { if (e instanceof WebAssembly.CompileError) globalThis.cspBlocked++; };
        WebAssembly.compile(b).catch(onFail);
        WebAssembly.instantiate(b).catch(onFail);
        WebAssembly.compileStreaming(new Response(b, { headers: { 'Content-Type': 'application/wasm' } })).catch(onFail);
        WebAssembly.instantiateStreaming(new Response(b, { headers: { 'Content-Type': 'application/wasm' } })).catch(onFail);
        WebAssembly.validate(b)
        "#,
    );
    agent.run_jobs().unwrap();
    run_script(&mut agent, "globalThis.cspBlocked === 4");
}
