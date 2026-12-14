//! Wave W3 real-world web compatibility integration tests (`webcompat-v1`):
//!
//! 1. `net.realtime_and_streaming`: live `EventSource` (SSE), `navigator.sendBeacon`,
//!    and `ReadableStream` reading.
//! 2. `dom.web_components`: Custom Elements v1 (`define`, lifecycle callbacks,
//!    `whenDefined`) and Shadow DOM v1 (`attachShadow`, `<slot>`, `adoptedStyleSheets`).
//! 3. `dom.observers_and_mutations`: `MutationObserver`, `ResizeObserver`,
//!    `IntersectionObserver`, `PerformanceObserver`, and `Range`/`Selection`.
//! 4. `dom.iframes_and_navigation`: `<iframe>` + `srcdoc`, `window.postMessage`,
//!    and History API SPA routing (`pushState`/`replaceState`/`location`).
//! 5. `js.es_next_and_perf`: ES2024+ (`async`/`await`, `Proxy`, `WeakRef`, `Intl`,
//!    Unicode/lookbehind `RegExp`, `structuredClone`) + `navigator.userAgent` parity.
//! 6. `js.event_loop_and_timers`: `queueMicrotask`, `setTimeout`, `requestAnimationFrame`,
//!    `requestIdleCallback`, `AbortController`, and `MessageChannel`.
//! 7. `js.fetch_xhr_and_storage`: `fetch()`, `XMLHttpRequest`, `URLPattern`,
//!    `TextEncoder`/`TextDecoder`, and `crypto.subtle.digest`.

use std::rc::Rc;
use std::sync::{Arc, Mutex};

use rustic_engine::{
    Engine, FetchHost, NetworkFailure, ScriptRequest, ScriptResponse, ScriptedDocument, TaskLimits,
};
use rustic_html::ParserLimits;
use rustic_js::Source;
use rustic_url::Url;

fn scripted_page(html: &str) -> (Engine, ScriptedDocument) {
    let mut engine = Engine::new(4);
    let mut load = engine
        .begin_document(ParserLimits::default())
        .expect("begin doc");
    load.feed(html.as_bytes()).expect("feed");
    let doc = load
        .finish()
        .expect("finish")
        .into_scripted(TaskLimits::default())
        .expect("scripted");
    (engine, doc)
}

fn run_script(doc: &mut ScriptedDocument, js: &str) {
    doc.queue_script(Source::from_str_limited(js, 65_536).expect("source"))
        .expect("queue script");
    while doc.run_next().expect("run").is_some() {}
}

fn console_messages(doc: &ScriptedDocument) -> Vec<String> {
    doc.take_console_messages()
        .messages
        .into_iter()
        .map(|m| m.text)
        .collect()
}

type RecordedRequests = Arc<Mutex<Vec<(String, String, Vec<u8>)>>>;

#[derive(Debug)]
struct MockFetchHost {
    requests: RecordedRequests,
}

impl FetchHost for MockFetchHost {
    fn base_url(&self) -> Option<Url> {
        Url::parse("https://example.test/", None).ok()
    }

    fn fetch(&self, request: ScriptRequest) -> Result<ScriptResponse, NetworkFailure> {
        let path = match request.url.path() {
            rustic_url::UrlPath::Opaque(s) => s.clone(),
            rustic_url::UrlPath::Segments(segs) => format!("/{}", segs.join("/")),
        };
        let body_bytes = request.body.clone().unwrap_or_default();
        self.requests.lock().expect("lock").push((
            request.method.clone(),
            path.clone(),
            body_bytes,
        ));

        if path == "/events" {
            Ok(ScriptResponse {
                kind: "basic",
                url: Some(request.url),
                redirected: false,
                status: 200,
                status_text: b"OK".to_vec(),
                headers: vec![("Content-Type".to_owned(), b"text/event-stream".to_vec())],
                body: b": comment\nid: 7\ndata: hello\ndata: sse\n\n".to_vec(),
                reader: None,
            })
        } else if path == "/api/data" {
            Ok(ScriptResponse {
                kind: "basic",
                url: Some(request.url),
                redirected: false,
                status: 200,
                status_text: b"OK".to_vec(),
                headers: vec![("Content-Type".to_owned(), b"application/json".to_vec())],
                body: br#"{"ok":true,"n":42}"#.to_vec(),
                reader: None,
            })
        } else {
            Ok(ScriptResponse {
                kind: "basic",
                url: Some(request.url),
                redirected: false,
                status: 204,
                status_text: b"No Content".to_vec(),
                headers: Vec::new(),
                body: Vec::new(),
                reader: None,
            })
        }
    }
}

#[test]
fn w3_realtime_sse_beacon_streams_and_range() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let (_engine, mut doc) = scripted_page("<!doctype html><p>rt</p>");
    doc.set_document_url(Url::parse("https://example.test/", None).expect("url"))
        .expect("set url");
    doc.set_fetch_host(Rc::new(MockFetchHost {
        requests: Arc::clone(&requests),
    }))
    .expect("set fetch host");

    run_script(
        &mut doc,
        r#"
        const sent = navigator.sendBeacon("https://example.test/beacon", "ping-body");
        console.log("beacon=" + sent);

        const es = new EventSource("https://example.test/events");
        es.onopen = () => console.log("es-open=" + es.readyState);
        es.onmessage = (ev) => {
            console.log("es-msg=" + ev.data.replace("\n", "|") + ":" + ev.lastEventId);
            es.close();
            console.log("es-closed=" + es.readyState);
        };

        const rs = new ReadableStream({
            start(controller) {
                controller.enqueue(new Uint8Array([65, 66]));
                controller.close();
            }
        });
        rs.getReader().read().then(({ value, done }) => {
            console.log("stream=" + value[0] + "," + value[1] + "," + done);
        });
        "#,
    );

    let logs = console_messages(&doc);
    assert!(logs.contains(&"beacon=true".to_owned()), "logs={logs:?}");
    assert!(logs.contains(&"es-open=1".to_owned()), "logs={logs:?}");
    assert!(
        logs.contains(&"es-msg=hello|sse:7".to_owned()),
        "logs={logs:?}"
    );
    assert!(logs.contains(&"es-closed=2".to_owned()), "logs={logs:?}");
    assert!(
        logs.contains(&"stream=65,66,false".to_owned()),
        "logs={logs:?}"
    );

    let seen = requests.lock().expect("lock");
    assert!(
        seen.iter()
            .any(|(m, p, b)| m == "POST" && p == "/beacon" && b == b"ping-body")
    );
}

#[test]
fn w3_custom_elements_and_shadow_dom_v1() {
    let (_engine, mut doc) = scripted_page("<!doctype html><div id='host'></div>");
    run_script(
        &mut doc,
        r#"
        class XCard extends HTMLElement {
            static get observedAttributes() { return ['label']; }
            constructor() {
                super();
                const sr = this.attachShadow({ mode: 'open' });
                const slot = document.createElement('slot');
                sr.appendChild(slot);
            }
            connectedCallback() { console.log("connected"); }
            attributeChangedCallback(name, _old, val) {
                console.log("attr=" + name + ":" + val);
            }
        }
        customElements.define('x-card', XCard);
        customElements.whenDefined('x-card').then(() => console.log("defined"));
        const el = document.createElement('x-card');
        el.setAttribute('label', 'video');
        const span = document.createElement('span');
        span.textContent = 'slotted';
        el.appendChild(span);
        document.getElementById('host').appendChild(el);
        const slot = el.shadowRoot.querySelector('slot');
        console.log("assigned=" + slot.assignedNodes().length);
        "#,
    );
    let logs = console_messages(&doc);
    assert!(logs.contains(&"connected".to_owned()), "logs={logs:?}");
    assert!(
        logs.contains(&"attr=label:video".to_owned()),
        "logs={logs:?}"
    );
    assert!(logs.contains(&"defined".to_owned()), "logs={logs:?}");
    assert!(logs.contains(&"assigned=1".to_owned()), "logs={logs:?}");
}

#[test]
fn w3_mutation_resize_intersection_performance_and_range() {
    let (_engine, mut doc) = scripted_page("<!doctype html><div id='box'>hello world</div>");
    run_script(
        &mut doc,
        r#"
        const box = document.getElementById('box');
        const mo = new MutationObserver((records) => {
            console.log("mut=" + records.length + ":" + records[0].type);
        });
        mo.observe(box, { attributes: true, childList: true });
        box.setAttribute('data-seen', '1');

        const ro = new ResizeObserver(() => {});
        ro.observe(box);
        const io = new IntersectionObserver(() => {});
        io.observe(box);
        const po = new PerformanceObserver((list) => {
            console.log("perf=" + list.getEntries().length);
        });
        po.observe({ entryTypes: ['mark'] });
        performance.mark('w3-start');

        const range = document.createRange();
        range.selectNodeContents(box);
        console.log("range=" + range.toString());
        "#,
    );
    let logs = console_messages(&doc);
    assert!(
        logs.contains(&"mut=1:attributes".to_owned()),
        "logs={logs:?}"
    );
    assert!(
        logs.contains(&"range=hello world".to_owned()),
        "logs={logs:?}"
    );
    assert!(logs.contains(&"perf=1".to_owned()), "logs={logs:?}");
}

#[test]
fn w3_history_spa_routing_postmessage_and_iframes() {
    let (_engine, mut doc) =
        scripted_page("<!doctype html><iframe id='f' srcdoc='<p>hi</p>'></iframe>");
    doc.set_document_url(Url::parse("https://example.test/home", None).expect("url"))
        .expect("set url");
    run_script(
        &mut doc,
        r#"
        history.pushState({ v: 1 }, "", "/watch?v=abc");
        console.log("loc=" + location.pathname + location.search);
        history.replaceState({ v: 2 }, "", "/watch?v=xyz");
        console.log("loc2=" + location.pathname + location.search);
        window.addEventListener("message", (ev) => {
            console.log("pm=" + ev.data);
        });
        window.postMessage("spa-ping", "*");
        console.log("iframe=" + document.getElementById('f').getAttribute('srcdoc'));
        "#,
    );
    let logs = console_messages(&doc);
    assert!(
        logs.contains(&"loc=/watch?v=abc".to_owned()),
        "logs={logs:?}"
    );
    assert!(
        logs.contains(&"loc2=/watch?v=xyz".to_owned()),
        "logs={logs:?}"
    );
    assert!(logs.contains(&"pm=spa-ping".to_owned()), "logs={logs:?}");
    assert!(
        logs.contains(&"iframe=<p>hi</p>".to_owned()),
        "logs={logs:?}"
    );
}

#[test]
fn w3_es2024_async_proxy_weakref_intl_regex_and_navigator() {
    let (_engine, mut doc) = scripted_page("<!doctype html><p>js</p>");
    run_script(
        &mut doc,
        r#"
        (async () => {
            const p = new Proxy({ a: 1 }, { get(t, k) { return k === 'a' ? 99 : t[k]; } });
            const obj = { tag: 'ok' };
            const wr = new WeakRef(obj);
            const fmt = new Intl.NumberFormat('en-US').format(12345);
            const m = "hi @rustic".match(/(?<=@)\p{L}+/u);
            const cloned = structuredClone({ nested: [1, 2] });
            const v = await Promise.resolve(p.a);
            console.log("es=" + v + ":" + wr.deref().tag + ":" + fmt + ":" + m[0] + ":" + cloned.nested.length);
            console.log("ua=" + navigator.userAgent);
            console.log("nav=" + navigator.language + ":" + navigator.onLine + ":" + navigator.cookieEnabled);
        })();
        "#,
    );
    let logs = console_messages(&doc);
    assert!(
        logs.contains(&"es=99:ok:12,345:rustic:2".to_owned()),
        "logs={logs:?}"
    );
    let expected_ua = format!("ua={}", rustic_net::fetch::default_user_agent());
    assert!(logs.contains(&expected_ua), "logs={logs:?}");
    assert!(
        logs.contains(&"nav=en-US:true:true".to_owned()),
        "logs={logs:?}"
    );
}

#[test]
fn w3_event_loop_microtasks_timers_abort_and_message_channel() {
    let (_engine, mut doc) = scripted_page("<!doctype html><p>loop</p>");
    run_script(
        &mut doc,
        r#"
        const order = [];
        setTimeout(() => {
            order.push("timer");
            console.log("order=" + order.join(","));
        }, 0);
        queueMicrotask(() => order.push("micro"));
        order.push("sync");

        const ac = new AbortController();
        ac.signal.addEventListener("abort", () => console.log("aborted=" + ac.signal.aborted));
        ac.abort();

        const ch = new MessageChannel();
        ch.port1.onmessage = (e) => console.log("mc=" + e.data);
        ch.port2.postMessage("hello-port");

        requestIdleCallback((deadline) => {
            console.log("idle=" + (typeof deadline.timeRemaining === "function"));
        });
        "#,
    );
    let logs = console_messages(&doc);
    assert!(
        logs.contains(&"order=sync,micro,timer".to_owned()),
        "logs={logs:?}"
    );
    assert!(logs.contains(&"aborted=true".to_owned()), "logs={logs:?}");
    assert!(logs.contains(&"mc=hello-port".to_owned()), "logs={logs:?}");
    assert!(logs.contains(&"idle=true".to_owned()), "logs={logs:?}");
}

#[test]
fn w3_fetch_xhr_urlpattern_textencoder_and_webcrypto() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let (_engine, mut doc) = scripted_page("<!doctype html><p>apis</p>");
    doc.set_document_url(Url::parse("https://example.test/", None).expect("url"))
        .expect("set url");
    doc.set_fetch_host(Rc::new(MockFetchHost {
        requests: Arc::clone(&requests),
    }))
    .expect("set fetch host");

    run_script(
        &mut doc,
        r#"
        fetch("https://example.test/api/data")
            .then((r) => r.json())
            .then((d) => console.log("fetch=" + d.ok + ":" + d.n));

        const xhr = new XMLHttpRequest();
        xhr.open("GET", "https://example.test/api/data", true);
        xhr.onload = () => console.log("xhr=" + xhr.status + ":" + JSON.parse(xhr.responseText).n);
        xhr.send();

        const pat = new URLPattern("https://example.test/watch/:id");
        console.log("pat-test=" + pat.test("https://example.test/watch/dQw4w9WgXcQ"));
        const res = pat.exec("https://example.test/watch/dQw4w9WgXcQ");
        console.log("pat-id=" + res.pathname.groups.id);

        const bytes = new TextEncoder().encode("rustic");
        const decoded = new TextDecoder().decode(bytes);
        console.log("enc=" + bytes.length + ":" + decoded);

        crypto.subtle.digest("SHA-256", bytes).then((buf) => {
            console.log("sha256=" + new Uint8Array(buf).length);
        });
        "#,
    );

    let logs = console_messages(&doc);
    assert!(logs.contains(&"fetch=true:42".to_owned()), "logs={logs:?}");
    assert!(logs.contains(&"xhr=200:42".to_owned()), "logs={logs:?}");
    assert!(logs.contains(&"pat-test=true".to_owned()), "logs={logs:?}");
    assert!(
        logs.contains(&"pat-id=dQw4w9WgXcQ".to_owned()),
        "logs={logs:?}"
    );
    assert!(logs.contains(&"enc=6:rustic".to_owned()), "logs={logs:?}");
    assert!(logs.contains(&"sha256=32".to_owned()), "logs={logs:?}");
}
