//! `structuredClone()` under GC stress: graphs, cycles, transfer and
//! DataCloneError.

use std::cell::{Ref, RefCell, RefMut};
use std::rc::Rc;

use rustic_bindings::dom_exception;
use rustic_bindings::page::{self, PageTree};
use rustic_dom::{Document, DocumentLimits};
use rustic_js::runtime::Agent;

#[derive(Debug)]
struct Tree {
    document: RefCell<Document>,
}

impl PageTree for Tree {
    fn read(&self) -> Option<Ref<'_, Document>> {
        self.document.try_borrow().ok()
    }

    fn write(&self) -> Option<RefMut<'_, Document>> {
        self.document.try_borrow_mut().ok()
    }
}

fn agent() -> Agent {
    let tree = Rc::new(Tree {
        document: RefCell::new(Document::new(DocumentLimits::default()).unwrap()),
    });
    let mut agent = Agent::new().unwrap();
    dom_exception::install(&mut agent).unwrap();
    page::install(&mut agent, tree as Rc<dyn PageTree>).unwrap();
    agent.heap.set_gc_stress(true);
    agent
}

fn text(agent: &mut Agent, source: &str) -> String {
    let value = agent.evaluate(source).unwrap();
    let id = agent.to_string(value).unwrap();
    agent.heap.string(id).to_text()
}

#[test]
fn clones_graphs_with_cycles_and_shared_references() {
    let mut agent = agent();
    assert_eq!(
        text(
            &mut agent,
            r#"
            const shared = { n: 1 };
            const source = { a: shared, b: shared, list: [1, , 3], when: new Date(5),
                re: /x+/gi, map: new Map([[shared, 'v']]), set: new Set(['s']),
                big: 12345678901234567890n, wrapped: Object(-0), text: new String('hi'),
                error: new RangeError('bad', { cause: shared }) };
            source.self = source;
            source.list.extra = 'e';
            const copy = structuredClone(source);
            [copy !== source, copy.self === copy, copy.a === copy.b, copy.a !== shared,
             copy.list.length, 1 in copy.list, copy.list.extra, copy.when.getTime(),
             copy.re.source + copy.re.flags, copy.re.lastIndex,
             copy.map.get(copy.a), copy.set.has('s'), copy.big, Object.is(copy.wrapped.valueOf(), -0),
             copy.text.length, copy.error instanceof RangeError, copy.error.message,
             copy.error.cause === copy.a, Object.getPrototypeOf(copy) === Object.prototype].join()
        "#
        ),
        "true,true,true,true,3,false,e,5,x+gi,0,v,true,12345678901234567890,true,2,true,bad,true,true"
    );
}

#[test]
fn transfers_and_detaches_buffers() {
    let mut agent = agent();
    assert_eq!(
        text(
            &mut agent,
            r#"
            const buffer = new ArrayBuffer(8, { maxByteLength: 16 });
            new Uint8Array(buffer)[1] = 7;
            const view = new Uint16Array(buffer, 2);
            const copy = structuredClone({ buffer, view }, { transfer: [buffer] });
            [buffer.detached, copy.buffer.byteLength, copy.buffer.resizable,
             copy.buffer.maxByteLength, new Uint8Array(copy.buffer)[1],
             copy.view.buffer === copy.buffer, copy.view.length,
             (copy.buffer.resize(12), copy.view.length)].join()
        "#
        ),
        "true,8,true,16,7,true,3,5"
    );
}

#[test]
fn refuses_what_cannot_be_cloned() {
    let mut agent = agent();
    assert_eq!(
        text(
            &mut agent,
            r#"
            const name = f => { try { f(); return 'ok'; } catch (e) {
                return e instanceof DOMException ? e.name : e.constructor.name; } };
            const buffer = new ArrayBuffer(1);
            const detached = new ArrayBuffer(1); detached.transfer();
            let deep = {}; for (let i = 0; i < 2000; i++) deep = { deep };
            [name(() => structuredClone(Symbol())), name(() => structuredClone(() => 1)),
             name(() => structuredClone(new WeakMap)), name(() => structuredClone(new Proxy({}, {}))),
             name(() => structuredClone(new Response())), name(() => structuredClone(detached)),
             name(() => structuredClone(1, { transfer: [buffer, buffer] })),
             name(() => structuredClone(1, { transfer: [1] })),
             name(() => structuredClone({ get x() { throw new SyntaxError } })),
             name(() => structuredClone(deep)), buffer.detached,
             name(() => structuredClone(new DOMException('m', 'NotFoundError'))),
             structuredClone(new DOMException('m', 'NotFoundError')).code].join()
        "#
        ),
        "DataCloneError,DataCloneError,DataCloneError,DataCloneError,DataCloneError,\
         DataCloneError,DataCloneError,TypeError,SyntaxError,DataCloneError,false,ok,8"
    );
}

#[test]
fn clones_blobs() {
    let mut agent = agent();
    text(
        &mut agent,
        r#"
        globalThis.result = '';
        const copy = structuredClone(new Blob(['abc'], { type: 'text/plain' }));
        copy.text().then(t => { result = [copy instanceof Blob, copy.type, t].join(); });
    "#,
    );
    agent.run_jobs().unwrap();
    assert_eq!(text(&mut agent, "result"), "true,text/plain,abc");
}
