//! Streams, AbortSignal and their Fetch/Blob/Encoding integrations under
//! GC stress: every allocation may collect, so native state that is not
//! traced or rooted fails these tests.

use std::cell::{Ref, RefCell, RefMut};
use std::rc::Rc;

use rustic_bindings::dom_exception;
use rustic_bindings::page::{self, PageTree};
use rustic_dom::{Document, DocumentLimits};
use rustic_js::runtime::Agent;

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

fn run(script: &str) -> String {
    let document = Document::new(DocumentLimits::default()).unwrap();
    let mut agent = Agent::new().unwrap();
    dom_exception::install(&mut agent).unwrap();
    page::install(&mut agent, Rc::new(Tree(RefCell::new(document)))).unwrap();
    agent.heap.set_gc_stress(true);
    let wrapped = format!(
        "let checked = 'pending';
         function eq(a, b) {{ if (a !== b) throw `${{a}} != ${{b}}`; }}
         (async () => {{ {script} }})().then(() => {{ checked = 'pass'; }},
                                           e => {{ checked = String(e); }});"
    );
    agent.evaluate(&wrapped).unwrap();
    agent.run_jobs().unwrap();
    let value = agent.evaluate("checked").unwrap().as_string().unwrap();
    agent.heap.string(value).to_text()
}

#[test]
fn readable_writable_and_transform_streams_pipe_chunks_in_order() {
    let result = run(r#"
        const source = new ReadableStream({
            start(c) { c.enqueue('a'); c.enqueue('b'); },
            pull(c) { c.enqueue('c'); c.close(); },
        });
        const upper = new TransformStream({ transform(chunk, c) { c.enqueue(chunk.toUpperCase()); } });
        const seen = [];
        await source.pipeThrough(upper).pipeTo(new WritableStream({ write(chunk) { seen.push(chunk); } }));
        eq(seen.join(), 'A,B,C');

        const [left, right] = new ReadableStream({
            start(c) { c.enqueue(1); c.enqueue(2); c.close(); }
        }).tee();
        const values = [];
        for await (const value of left) values.push(value);
        eq(values.join(), '1,2');
        eq((await right.getReader().read()).value, 1);
        eq((await Array.fromAsync(ReadableStream.from([3, 4]))).join(), '3,4');
    "#);
    assert_eq!(result, "pass");
}

#[test]
fn byte_streams_fill_byob_views_and_respect_min() {
    let result = run(r#"
        const stream = new ReadableStream({
            type: 'bytes',
            pull(c) {
                const view = c.byobRequest.view;
                view[0] = 7;
                c.byobRequest.respond(1);
                if (++this.calls === 3) c.close();
            },
            calls: 0,
        });
        const reader = stream.getReader({ mode: 'byob' });
        const { value } = await reader.read(new Uint8Array(4), { min: 3 });
        eq(value.join(), '7,7,7');
        eq(value.byteLength, 3);
        const end = await reader.read(new Uint8Array(1));
        eq(end.done, true);
    "#);
    assert_eq!(result, "pass");
}

#[test]
fn abort_signals_abort_pipes_and_combine() {
    let result = run(r#"
        const controller = new AbortController();
        const any = AbortSignal.any([controller.signal, new AbortController().signal]);
        let events = 0;
        any.addEventListener('abort', () => events++);
        const writable = new WritableStream();
        const piped = new ReadableStream().pipeTo(writable, { signal: controller.signal });
        controller.abort('stop');
        eq(any.aborted, true);
        eq(any.reason, 'stop');
        eq(events, 1);
        try { await piped; throw 'expected rejection'; } catch (e) { eq(e, 'stop'); }
        eq(AbortSignal.abort().reason.name, 'AbortError');
    "#);
    assert_eq!(result, "pass");
}

#[test]
fn bodies_blobs_and_text_streams_share_the_stream_machinery() {
    let result = run(r#"
        const response = new Response('hello');
        const body = response.body;
        eq(body, response.body);
        eq(response.bodyUsed, false);
        const chunk = await body.getReader().read();
        eq(new TextDecoder().decode(chunk.value), 'hello');
        eq(response.bodyUsed, true);
        try { await response.text(); throw 'expected used body'; }
        catch (e) { if (!(e instanceof TypeError)) throw e; }

        const consumed = new Response('x');
        await consumed.text();
        eq(consumed.body.locked, true);
        eq(new Response().body, null);

        const streamed = new Response(new ReadableStream({
            start(c) { c.enqueue(new Uint8Array([104, 105])); c.close(); }
        }));
        eq(streamed.headers.get('Content-Type'), null);
        const clone = streamed.clone();
        eq(await streamed.text(), 'hi');
        eq(await clone.text(), 'hi');
        try {
            await new Response(new ReadableStream({ start(c) { c.enqueue('no'); c.close(); } })).text();
            throw 'expected chunk type error';
        } catch (e) { if (!(e instanceof TypeError)) throw e; }

        const blob = new Blob(['ab', 'cd']);
        const text = blob.stream()
            .pipeThrough(new TextDecoderStream())
            .pipeThrough(new TransformStream({ transform(t, c) { c.enqueue(t + '!'); } }));
        eq((await Array.fromAsync(text)).join(''), 'abcd!');

        const encoder = new TextEncoderStream();
        const writer = encoder.writable.getWriter();
        writer.write('\uD83D');
        writer.write('\uDE00');
        writer.close();
        const bytes = [];
        for await (const part of encoder.readable) bytes.push(...part);
        eq(bytes.join(), '240,159,152,128');
    "#);
    assert_eq!(result, "pass");
}
