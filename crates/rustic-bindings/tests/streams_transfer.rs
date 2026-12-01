//! Transferable streams (Streams §8: ReadableStream, WritableStream,
//! TransformStream via structuredClone and MessagePort) and Response.clone()
//! chunk cloning (`cloneForBranch2`, TD-244).

use std::cell::{Ref, RefCell, RefMut};
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::Duration;

use rustic_bindings::dom_exception;
use rustic_bindings::page::{self, NativeTask, PageTree, TimerHandler, WindowScheduler};
use rustic_dom::{Document, DocumentLimits};
use rustic_js::runtime::{Agent, HostRoot, JsResult, Value};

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

#[derive(Debug, Default)]
struct Tasks(RefCell<VecDeque<(NativeTask, Value, HostRoot)>>);

impl WindowScheduler for Tasks {
    fn set_timer(
        &self,
        agent: &mut Agent,
        _: TimerHandler<'_>,
        _: Duration,
        _: bool,
    ) -> JsResult<i32> {
        agent.type_error("no timers in this test")
    }

    fn clear_timer(&self, _: &mut Agent, _: i32) -> JsResult<()> {
        Ok(())
    }

    fn request_frame(&self, agent: &mut Agent, _: Value) -> JsResult<u32> {
        agent.type_error("no frames in this test")
    }

    fn cancel_frame(&self, _: &mut Agent, _: u32) -> JsResult<()> {
        Ok(())
    }

    fn queue_task(&self, agent: &mut Agent, run: NativeTask, datum: Value) -> JsResult<()> {
        let root = agent.root(datum)?;
        self.0.borrow_mut().push_back((run, datum, root));
        Ok(())
    }
}

fn run(script: &str) -> String {
    let document = Document::new(DocumentLimits::default()).unwrap();
    let tasks = Rc::new(Tasks::default());
    let mut agent = Agent::new().unwrap();
    dom_exception::install(&mut agent).unwrap();
    page::install_with_scheduler(
        &mut agent,
        Rc::new(Tree {
            document: RefCell::new(document),
        }) as Rc<dyn PageTree>,
        Rc::clone(&tasks) as Rc<dyn WindowScheduler>,
    )
    .unwrap();
    let wrapped = format!(
        "let checked = 'pending';
         function eq(a, b) {{ if (a !== b) throw new Error(`${{a}} != ${{b}}`); }}
         (async () => {{ {script} }})().then(() => {{ checked = 'pass'; }},
                                           e => {{ checked = (e && e.name ? e.name + ': ' : '') + String(e && e.message ? e.message : e); }});"
    );
    agent.evaluate(&wrapped).unwrap();
    for _ in 0..500 {
        agent.run_jobs().unwrap();
        let next = tasks.0.borrow_mut().pop_front();
        match next {
            Some((task, datum, root)) => {
                task(&mut agent, datum).unwrap();
                agent.unroot(root);
            }
            None => break,
        }
    }
    agent.run_jobs().unwrap();
    let value = agent.evaluate("checked").unwrap().as_string().unwrap();
    agent.heap.string(value).to_text()
}

#[test]
fn structured_clone_transfers_readable_writable_and_transform_streams() {
    let result = run(r#"
        // 1. ReadableStream transfer via structuredClone
        const rs = new ReadableStream({
            start(c) {
                c.enqueue('hello');
                c.enqueue(42);
                c.enqueue({ nested: [1, 2, 3] });
                c.close();
            }
        });
        eq(rs.locked, false);
        const transferredRs = structuredClone(rs, { transfer: [rs] });
        eq(rs.locked, true);
        eq(transferredRs instanceof ReadableStream, true);
        eq(transferredRs.locked, false);
        const reader = transferredRs.getReader();
        const r1 = await reader.read();
        eq(r1.done, false);
        eq(r1.value, 'hello');
        const r2 = await reader.read();
        eq(r2.done, false);
        eq(r2.value, 42);
        const r3 = await reader.read();
        eq(r3.done, false);
        eq(r3.value.nested.join(','), '1,2,3');
        const r4 = await reader.read();
        eq(r4.done, true);

        // 2. WritableStream transfer via structuredClone
        const written = [];
        let resolveSinkClosed;
        const sinkClosedPromise = new Promise(r => { resolveSinkClosed = r; });
        let sinkClosed = false;
        const ws = new WritableStream({
            write(chunk) { written.push(chunk); },
            close() { sinkClosed = true; resolveSinkClosed(); }
        });
        eq(ws.locked, false);
        const transferredWs = structuredClone(ws, { transfer: [ws] });
        eq(ws.locked, true);
        eq(transferredWs instanceof WritableStream, true);
        const writer = transferredWs.getWriter();
        await writer.write('alpha');
        await writer.write('beta');
        await writer.close();
        await sinkClosedPromise;
        eq(written.join(','), 'alpha,beta');
        eq(sinkClosed, true);

        // 3. TransformStream transfer via structuredClone
        const ts = new TransformStream({
            transform(chunk, controller) {
                controller.enqueue(String(chunk).toUpperCase());
            }
        });
        const transferredTs = structuredClone(ts, { transfer: [ts] });
        eq(ts.readable.locked, true);
        eq(ts.writable.locked, true);
        eq(transferredTs instanceof TransformStream, true);
        const tw = transferredTs.writable.getWriter();
        const tr = transferredTs.readable.getReader();
        const writeDone = (async () => {
            await tw.write('foo');
            await tw.write('bar');
            await tw.close();
        })();
        const out = [];
        while (true) {
            const { value, done } = await tr.read();
            if (done) break;
            out.push(value);
        }
        await writeDone;
        eq(out.join(','), 'FOO,BAR');
    "#);
    assert_eq!(result, "pass");
}

#[test]
fn message_port_transfers_streams_and_rejects_locked_or_untransferred() {
    let result = run(r#"
        // Transfer a ReadableStream over MessageChannel
        const ch = new MessageChannel();
        const rs = new ReadableStream({
            start(c) {
                c.enqueue(new Uint8Array([10, 20, 30]));
                c.close();
            }
        });
        const received = new Promise((resolve) => {
            ch.port2.onmessage = (e) => resolve(e.data);
        });
        ch.port1.postMessage(rs, [rs]);
        eq(rs.locked, true);
        const remoteRs = await received;
        eq(remoteRs instanceof ReadableStream, true);
        const reader = remoteRs.getReader();
        const first = await reader.read();
        eq(first.done, false);
        eq(first.value.length, 3);
        eq(first.value[0], 10);
        eq(first.value[2], 30);
        eq((await reader.read()).done, true);

        // Negative: locked ReadableStream throws DataCloneError
        const lockedRs = new ReadableStream();
        lockedRs.getReader();
        let lockedRsErr = '';
        try {
            structuredClone(lockedRs, { transfer: [lockedRs] });
        } catch (e) {
            lockedRsErr = e.name;
        }
        eq(lockedRsErr, 'DataCloneError');

        // Negative: locked WritableStream throws DataCloneError
        const lockedWs = new WritableStream();
        lockedWs.getWriter();
        let lockedWsErr = '';
        try {
            structuredClone(lockedWs, { transfer: [lockedWs] });
        } catch (e) {
            lockedWsErr = e.name;
        }
        eq(lockedWsErr, 'DataCloneError');

        // Negative: locked TransformStream throws DataCloneError
        const lockedTs = new TransformStream();
        lockedTs.readable.getReader();
        let lockedTsErr = '';
        try {
            structuredClone(lockedTs, { transfer: [lockedTs] });
        } catch (e) {
            lockedTsErr = e.name;
        }
        eq(lockedTsErr, 'DataCloneError');

        // Negative: cloning a stream without putting it in transfer throws DataCloneError
        const plainRs = new ReadableStream();
        let noTransferErr = '';
        try {
            structuredClone(plainRs);
        } catch (e) {
            noTransferErr = e.name;
        }
        eq(noTransferErr, 'DataCloneError');
    "#);
    assert_eq!(result, "pass");
}

#[test]
fn response_clone_tees_with_cloned_chunks_and_rejects_used_or_locked() {
    let result = run(r#"
        const sharedChunk = new Uint8Array([1, 2, 3, 4]);
        const stream = new ReadableStream({
            start(c) {
                c.enqueue(sharedChunk);
                c.close();
            }
        });
        const resp1 = new Response(stream);
        const resp2 = resp1.clone();

        const r1 = resp1.body.getReader();
        const r2 = resp2.body.getReader();
        const a = await r1.read();
        const b = await r2.read();
        eq(a.done, false);
        eq(b.done, false);
        // Branch 2 must have received a structured-cloned chunk with a distinct buffer!
        eq(a.value.buffer !== b.value.buffer, true);
        a.value[0] = 99;
        eq(b.value[0], 1);
        eq(b.value[3], 4);
        eq((await r1.read()).done, true);
        eq((await r2.read()).done, true);

        // Negative: cloning a Response whose body is already locked throws TypeError
        const lockedStream = new ReadableStream({ start(c) { c.enqueue(new Uint8Array([5])); c.close(); } });
        const respLocked = new Response(lockedStream);
        respLocked.body.getReader();
        let lockedCloneErr = '';
        try {
            respLocked.clone();
        } catch (e) {
            lockedCloneErr = e.name;
        }
        eq(lockedCloneErr, 'TypeError');

        // Negative: cloning a Response whose body is already disturbed/used throws TypeError
        const respUsed = new Response('already read');
        await respUsed.text();
        let usedCloneErr = '';
        try {
            respUsed.clone();
        } catch (e) {
            usedCloneErr = e.name;
        }
        eq(usedCloneErr, 'TypeError');
    "#);
    assert_eq!(result, "pass");
}
