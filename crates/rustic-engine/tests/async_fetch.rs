//! Non-blocking asynchronous `fetch()` and `XMLHttpRequest` over `FetchHost`,
//! including concurrent in-flight requests, `AbortController` / `xhr.abort()`
//! cancellation, and bounded concurrency limits.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use rustic_base::ManualClock;
use rustic_engine::{
    AsyncFetchId, AsyncFetchPoll, ClassicScriptLimits, Engine, FetchHost, NetworkFailure,
    ScriptRequest, ScriptResponse, ScriptTurn, ScriptedDocument, TaskLimits,
};
use rustic_html::ParserLimits;
use rustic_js::Source;
use rustic_url::Url;

#[derive(Debug, Default)]
struct AsyncMockHost {
    next_id: Cell<u64>,
    started: RefCell<Vec<(AsyncFetchId, String)>>,
    ready: RefCell<HashMap<AsyncFetchId, Result<ScriptResponse, NetworkFailure>>>,
    aborted: RefCell<Vec<AsyncFetchId>>,
    sync_calls: Cell<usize>,
}

impl AsyncMockHost {
    fn complete_ok(&self, id: AsyncFetchId, url: &str, body: &str) {
        self.ready.borrow_mut().insert(
            id,
            Ok(ScriptResponse {
                kind: "basic",
                url: Url::parse(url, None).ok(),
                redirected: false,
                status: 200,
                status_text: b"OK".to_vec(),
                headers: vec![("content-type".to_owned(), b"text/plain".to_vec())],
                body: body.as_bytes().to_vec(),
                reader: None,
            }),
        );
    }

    fn complete_err(&self, id: AsyncFetchId) {
        self.ready.borrow_mut().insert(id, Err(NetworkFailure));
    }
}

impl FetchHost for AsyncMockHost {
    fn base_url(&self) -> Option<Url> {
        Url::parse("https://app.test/index.html", None).ok()
    }

    fn fetch(&self, _request: ScriptRequest) -> Result<ScriptResponse, NetworkFailure> {
        self.sync_calls.set(self.sync_calls.get() + 1);
        Err(NetworkFailure)
    }

    fn start_fetch(&self, request: ScriptRequest) -> Option<Result<AsyncFetchId, NetworkFailure>> {
        let id = self.next_id.get() + 1;
        self.next_id.set(id);
        self.started
            .borrow_mut()
            .push((id, request.url.serialize()));
        Some(Ok(id))
    }

    fn poll_fetch(&self, id: AsyncFetchId) -> AsyncFetchPoll {
        match self.ready.borrow_mut().remove(&id) {
            Some(outcome) => AsyncFetchPoll::Ready(outcome.map(Box::new)),
            None => AsyncFetchPoll::Pending,
        }
    }

    fn abort_fetch(&self, id: AsyncFetchId) {
        self.aborted.borrow_mut().push(id);
        self.ready.borrow_mut().remove(&id);
    }
}

fn open_doc(engine: &mut Engine, host: Rc<AsyncMockHost>) -> ScriptedDocument<ManualClock> {
    let mut load = engine
        .begin_local_scripted_document_with_clock(
            ParserLimits::default(),
            TaskLimits::default(),
            Url::parse("file:///fixtures/async/index.html", None).unwrap(),
            ClassicScriptLimits::default(),
            ManualClock::default(),
        )
        .unwrap();
    load.close_input().unwrap();
    let mut doc = load.take_document().unwrap().unwrap();
    doc.set_fetch_host(host).unwrap();
    doc
}

fn run_script(doc: &mut ScriptedDocument<ManualClock>, script: &str) {
    doc.queue_script(Source::from_str_limited(script, 16_384).unwrap())
        .unwrap();
    let turn = doc.run_next();
    if turn != Ok(Some(ScriptTurn::Completed)) {
        for message in doc.take_console_messages().messages {
            eprintln!("console: {}", message.text);
        }
    }
    assert_eq!(turn, Ok(Some(ScriptTurn::Completed)), "{script}");
}

fn pump(doc: &mut ScriptedDocument<ManualClock>) {
    for _ in 0..64 {
        doc.poll_host_sources().unwrap();
        let mut ran = false;
        while let Some(turn) = doc.run_next().unwrap() {
            assert_eq!(turn, ScriptTurn::Completed);
            ran = true;
        }
        if !ran {
            return;
        }
    }
    panic!("host tasks did not settle");
}

#[test]
fn async_fetch_does_not_block_interaction_and_settles_out_of_order() {
    let mut engine = Engine::new(1);
    let host = Rc::new(AsyncMockHost::default());
    let mut doc = open_doc(&mut engine, Rc::clone(&host));

    run_script(
        &mut doc,
        r#"
        globalThis.log = [];
        fetch('/slow').then(r => r.text()).then(t => log.push('slow:' + t));
        fetch('/fast').then(r => r.text()).then(t => log.push('fast:' + t));
        log.push('after-start');
        "#,
    );

    // Neither fetch blocked the synchronous script turn, nor fell back to sync fetch().
    assert_eq!(host.sync_calls.get(), 0);
    assert_eq!(host.started.borrow().len(), 2);
    assert!(doc.has_live_host_sources().unwrap());

    // Subsequent user interaction script runs while both fetches are still pending.
    run_script(
        &mut doc,
        r#"
        log.push('typed:a');
        if (log.join(',') !== 'after-start,typed:a') throw new Error(log.join(','));
        "#,
    );

    // Complete /fast before /slow.
    let fast_id = host.started.borrow()[1].0;
    let slow_id = host.started.borrow()[0].0;
    host.complete_ok(fast_id, "https://app.test/fast", "2");
    pump(&mut doc);
    assert!(doc.has_live_host_sources().unwrap());

    run_script(
        &mut doc,
        r#"
        if (log.join(',') !== 'after-start,typed:a,fast:2') throw new Error(log.join(','));
        "#,
    );

    host.complete_ok(slow_id, "https://app.test/slow", "1");
    pump(&mut doc);
    assert!(!doc.has_live_host_sources().unwrap());

    run_script(
        &mut doc,
        r#"
        if (log.join(',') !== 'after-start,typed:a,fast:2,slow:1') throw new Error(log.join(','));
        "#,
    );
}

#[test]
fn abort_controller_cancels_inflight_fetch_and_rejects_pre_aborted_signal() {
    let mut engine = Engine::new(1);
    let host = Rc::new(AsyncMockHost::default());
    let mut doc = open_doc(&mut engine, Rc::clone(&host));

    run_script(
        &mut doc,
        r#"
        globalThis.results = [];
        globalThis.c1 = new AbortController();
        fetch('/search?q=a', { signal: c1.signal }).then(
            () => results.push('unexpected-ok'),
            e => results.push('c1:' + e.name)
        );
        // Pre-aborted signal must reject immediately without starting a host fetch.
        var c2 = new AbortController();
        c2.abort('custom-stop');
        fetch('/search?q=b', { signal: c2.signal }).then(
            () => results.push('unexpected-ok-2'),
            e => results.push('c2:' + e)
        );
        "#,
    );

    assert_eq!(host.started.borrow().len(), 1);
    let first_id = host.started.borrow()[0].0;
    assert!(doc.has_live_host_sources().unwrap());

    // Abort the in-flight request.
    run_script(
        &mut doc,
        r#"
        c1.abort();
        "#,
    );

    assert_eq!(*host.aborted.borrow(), vec![first_id]);
    assert!(!doc.has_live_host_sources().unwrap());

    pump(&mut doc);
    run_script(
        &mut doc,
        r#"
        if (results.join(',') !== 'c2:custom-stop,c1:AbortError') {
            throw new Error(results.join(','));
        }
        "#,
    );
}

#[test]
fn async_xhr_is_non_blocking_and_supports_abort() {
    let mut engine = Engine::new(1);
    let host = Rc::new(AsyncMockHost::default());
    let mut doc = open_doc(&mut engine, Rc::clone(&host));

    run_script(
        &mut doc,
        r#"
        globalThis.events = [];
        globalThis.x1 = new XMLHttpRequest();
        x1.open('GET', '/xhr-ok', true);
        x1.addEventListener('load', () => events.push('x1:load:' + x1.status + ':' + x1.responseText));
        x1.addEventListener('error', () => events.push('x1:error'));
        x1.send();

        globalThis.x2 = new XMLHttpRequest();
        x2.open('GET', '/xhr-cancel', true);
        x2.addEventListener('abort', () => events.push('x2:abort'));
        x2.addEventListener('load', () => events.push('x2:load'));
        x2.send();

        globalThis.x3 = new XMLHttpRequest();
        x3.open('GET', '/xhr-fail', true);
        x3.addEventListener('error', () => events.push('x3:error'));
        x3.send();

        events.push('sent');
        "#,
    );

    assert_eq!(host.sync_calls.get(), 0);
    assert_eq!(host.started.borrow().len(), 3);
    assert!(doc.has_live_host_sources().unwrap());

    let id1 = host.started.borrow()[0].0;
    let id2 = host.started.borrow()[1].0;
    let id3 = host.started.borrow()[2].0;

    // Abort x2 while all three are still in flight.
    run_script(&mut doc, "x2.abort();");
    assert_eq!(*host.aborted.borrow(), vec![id2]);

    // Complete x1 with 200 and x3 with network error.
    host.complete_ok(id1, "https://app.test/xhr-ok", "hello");
    host.complete_err(id3);
    pump(&mut doc);

    assert!(!doc.has_live_host_sources().unwrap());
    run_script(
        &mut doc,
        r#"
        if (events.join(',') !== 'sent,x2:abort,x1:load:200:hello,x3:error') {
            throw new Error(events.join(','));
        }
        "#,
    );
}

#[test]
fn async_fetch_enforces_concurrency_cap_and_aborts_overflow() {
    let mut engine = Engine::new(1);
    let host = Rc::new(AsyncMockHost::default());
    let mut doc = open_doc(&mut engine, Rc::clone(&host));

    run_script(
        &mut doc,
        r#"
        globalThis.overflowRejected = false;
        for (var i = 0; i < 64; i++) {
            fetch('/item/' + i);
        }
        fetch('/item/overflow').catch(e => {
            overflowRejected = (e instanceof TypeError);
        });
        "#,
    );

    assert_eq!(host.started.borrow().len(), 65);
    assert_eq!(host.aborted.borrow().len(), 1);
    assert_eq!(host.aborted.borrow()[0], 65);
    run_script(
        &mut doc,
        r#"
        if (!overflowRejected) throw new Error('expected 65th fetch to reject');
        "#,
    );
}
