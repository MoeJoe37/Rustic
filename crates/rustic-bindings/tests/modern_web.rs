//! Integration tests for P1 capability `render.modern_web`:
//! - `IntersectionObserver` / `IntersectionObserverEntry`
//! - `XMLHttpRequest` backed by `FetchHost`
//! - `window.history` (`pushState`, `replaceState`, `back`, `forward`, `PopStateEvent`,
//!   same-origin enforcement) & `window.location`
//! - `CSS.supports` & `CSS.escape`
//! - `requestIdleCallback` / `cancelIdleCallback` & `IdleDeadline`
//! - `crypto.randomUUID` & `crypto.getRandomValues` (+ `QuotaExceededError` bound)
//! - `matchMedia().addListener` / `removeListener`
//! - `AbortSignal.timeout` & `AbortSignal.any`

use std::cell::{Cell, Ref, RefCell, RefMut};
use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::Duration;

use rustic_bindings::dom_exception;
use rustic_bindings::page::{
    self, FetchHost, InputEvent, LayoutReadError, Modifiers, NetworkFailure, PageTree,
    ScriptRequest, ScriptResponse,
};
use rustic_css::MediaEnvironment;
use rustic_dom::{Document, DocumentLimits, NodeId};
use rustic_js::runtime::Agent;
use rustic_url::Url;

#[derive(Debug)]
struct TestTree {
    document: RefCell<Document>,
    width: Cell<f64>,
    rects: RefCell<BTreeMap<NodeId, [f64; 4]>>,
}

impl TestTree {
    fn new() -> Rc<Self> {
        Rc::new(Self {
            document: RefCell::new(Document::new(DocumentLimits::default()).expect("doc")),
            width: Cell::new(800.0),
            rects: RefCell::new(BTreeMap::new()),
        })
    }
}

impl PageTree for TestTree {
    fn read(&self) -> Option<Ref<'_, Document>> {
        self.document.try_borrow().ok()
    }

    fn write(&self) -> Option<RefMut<'_, Document>> {
        self.document.try_borrow_mut().ok()
    }

    fn media_environment(&self) -> MediaEnvironment {
        MediaEnvironment::screen(self.width.get(), 600.0)
    }

    fn client_rect(&self, node: NodeId) -> Result<[f64; 4], LayoutReadError> {
        Ok(self
            .rects
            .borrow()
            .get(&node)
            .copied()
            .unwrap_or([10.0, 20.0, 100.0, 50.0]))
    }
}

#[derive(Debug)]
struct MockRoute {
    status: u16,
    body: Vec<u8>,
    headers: Vec<(String, Vec<u8>)>,
}

#[derive(Debug)]
struct MockFetchHost {
    base: Url,
    routes: BTreeMap<String, MockRoute>,
}

impl MockFetchHost {
    fn new(base: &str) -> Self {
        Self {
            base: Url::parse(base, None).expect("valid base URL"),
            routes: BTreeMap::new(),
        }
    }

    fn route(mut self, url: &str, status: u16, content_type: &str, body: &str) -> Self {
        self.routes.insert(
            url.to_owned(),
            MockRoute {
                status,
                body: body.as_bytes().to_vec(),
                headers: vec![
                    ("content-type".to_owned(), content_type.as_bytes().to_vec()),
                    ("x-rustic-test".to_owned(), b"modern-web".to_vec()),
                ],
            },
        );
        self
    }
}

impl FetchHost for MockFetchHost {
    fn base_url(&self) -> Option<Url> {
        Some(self.base.clone())
    }

    fn fetch(&self, request: ScriptRequest) -> Result<ScriptResponse, NetworkFailure> {
        let key = request.url.serialize();
        if let Some(route) = self.routes.get(&key) {
            return Ok(ScriptResponse {
                kind: "basic",
                url: Some(request.url),
                redirected: false,
                status: route.status,
                status_text: b"OK".to_vec(),
                headers: route.headers.clone(),
                body: route.body.clone(),
                reader: None,
            });
        }
        Ok(ScriptResponse {
            kind: "basic",
            url: Some(request.url),
            redirected: false,
            status: 404,
            status_text: b"Not Found".to_vec(),
            headers: Vec::new(),
            body: b"missing".to_vec(),
            reader: None,
        })
    }
}

fn setup(url: &str, fetch: Option<Rc<MockFetchHost>>) -> (Agent, Rc<TestTree>) {
    let tree = TestTree::new();
    let mut agent = Agent::with_heap_limit(32 * 1024 * 1024).expect("agent");
    dom_exception::install(&mut agent).expect("dom_exception");
    page::install(&mut agent, Rc::clone(&tree) as Rc<dyn PageTree>).expect("page::install");
    let parsed_url = Url::parse(url, None).expect("url");
    page::set_document_url(&mut agent, parsed_url).expect("set_document_url");
    if let Some(host) = fetch {
        page::attach_fetch(&mut agent, host as Rc<dyn FetchHost>).expect("attach_fetch");
    }
    (agent, tree)
}

fn eval_text(agent: &mut Agent, source: &str) -> String {
    let value = match agent.evaluate(source) {
        Ok(v) => v,
        Err(rustic_js::EvalError::Throw(err)) => {
            panic!("js eval threw: {}", agent.describe_value(err));
        }
        Err(other) => panic!("js eval failed: {other:?}"),
    };
    let id = agent.to_string(value).expect("to_string");
    agent.heap.string(id).to_text()
}

#[test]
fn intersection_observer_delivers_entries_and_disconnects() {
    let (mut agent, _tree) = setup("https://app.example/feed", None);
    let out = eval_text(
        &mut agent,
        r#"
        const box = document.createElement('div');
        document.documentElement ? document.documentElement.appendChild(box) : document.appendChild(box);
        globalThis.entries = [];
        const io = new IntersectionObserver((list, observer) => {
            for (const entry of list) {
                entries.push([
                    entry instanceof IntersectionObserverEntry,
                    entry.target === box,
                    entry.isIntersecting,
                    entry.intersectionRatio > 0,
                    entry.boundingClientRect.width,
                    observer === io,
                ].join(':'));
            }
        }, { rootMargin: '10px 20px', threshold: [0, 0.5, 1] });
        io.observe(box);
        [io.root === null, io.rootMargin, io.thresholds.join(',')].join('|');
        "#,
    );
    assert_eq!(out, "true|10px 20px 10px 20px|0,0.5,1");

    // Microtask delivery of initial observation entry.
    agent.run_jobs().expect("run jobs");
    assert_eq!(
        eval_text(&mut agent, "entries.join(';')"),
        "true:true:true:true:100:true"
    );

    // takeRecords() drains synchronously and disconnect() clears targets.
    assert_eq!(
        eval_text(
            &mut agent,
            r#"
            const box2 = document.createElement('div');
            document.documentElement ? document.documentElement.appendChild(box2) : document.appendChild(box2);
            io.observe(box2);
            const taken = io.takeRecords();
            io.disconnect();
            [taken.length, taken[0].target === box2, io.takeRecords().length].join('|');
            "#,
        ),
        "1|true|0"
    );

    // Invalid rootMargin must throw SyntaxError.
    let invalid = eval_text(
        &mut agent,
        r#"
        let errName = '';
        try { new IntersectionObserver(() => {}, { rootMargin: '10em' }); }
        catch (e) { errName = e.name; }
        errName;
        "#,
    );
    assert_eq!(invalid, "SyntaxError");
}

#[test]
fn xmlhttprequest_fetches_json_headers_and_handles_404() {
    let fetch = Rc::new(
        MockFetchHost::new("https://api.example/")
            .route(
                "https://api.example/data.json",
                200,
                "application/json",
                r#"{"ok":true,"count":42}"#,
            )
            .route(
                "https://api.example/hello.txt",
                200,
                "text/plain",
                "hello xhr",
            ),
    );
    let (mut agent, _tree) = setup("https://api.example/index.html", Some(fetch));

    let out = eval_text(
        &mut agent,
        r#"
        const xhr = new XMLHttpRequest();
        const states = [];
        xhr.onreadystatechange = () => states.push(xhr.readyState);
        xhr.open('GET', '/data.json', false);
        xhr.send();
        const xhr2 = new XMLHttpRequest();
        xhr2.open('GET', '/missing.txt', false);
        xhr2.send();
        const parsed = JSON.parse(xhr.responseText);
        [
            xhr.readyState,
            xhr.status,
            parsed.ok,
            parsed.count,
            xhr.getResponseHeader('x-rustic-test'),
            states.includes(4),
            xhr2.status,
        ].join('|');
        "#,
    );
    assert_eq!(out, "4|200|true|42|modern-web|true|404");
}

#[test]
fn history_and_location_support_spa_routing_and_reject_cross_origin() {
    let (mut agent, _tree) = setup("https://spa.example/home?tab=1#top", None);

    let out = eval_text(
        &mut agent,
        r#"
        globalThis.popped = [];
        window.addEventListener('popstate', (e) => {
            popped.push(`${location.pathname}:${JSON.stringify(e.state)}`);
        });
        const initial = `${location.origin}|${location.pathname}|${location.search}|${location.hash}|${history.length}`;
        history.pushState({ page: 2 }, '', '/items/42?sort=asc');
        const pushed = `${location.pathname}${location.search}|${history.length}|${history.state.page}`;
        history.replaceState({ page: 2, edited: true }, '', '/items/42?sort=desc');
        const replaced = `${location.search}|${history.length}|${history.state.edited}`;
        let crossErr = '';
        try {
            history.pushState({}, '', 'https://evil.example/hijack');
        } catch (e) {
            crossErr = e.name;
        }
        history.back();
        [initial, pushed, replaced, crossErr, location.pathname].join(' || ');
        "#,
    );
    assert_eq!(
        out,
        "https://spa.example|/home|?tab=1|#top|1 || /items/42?sort=asc|2|2 || ?sort=desc|2|true || SecurityError || /home"
    );

    agent.run_jobs().expect("run popstate jobs");
    assert_eq!(eval_text(&mut agent, "popped.length >= 1"), "true");
}

#[test]
fn css_supports_and_escape_handle_valid_invalid_and_combinators() {
    let (mut agent, _tree) = setup("https://site.example/", None);
    let out = eval_text(
        &mut agent,
        r#"
        [
            CSS.supports('display', 'grid'),
            CSS.supports('display', 'flex'),
            CSS.supports('display', 'totally-bogus-value'),
            CSS.supports('not-a-real-prop', '10px'),
            CSS.supports('(display: grid) and (position: sticky)'),
            CSS.supports('(display: bogus) or (display: flex)'),
            CSS.supports('not (display: bogus)'),
            CSS.escape('foo.bar#1'),
            CSS.escape('123abc'),
        ].join('|');
        "#,
    );
    assert_eq!(
        out,
        "true|true|false|false|true|true|true|foo\\.bar\\#1|\\31 23abc"
    );
}

#[test]
fn request_idle_callback_and_crypto_and_abort_signal_work_within_bounds() {
    let (mut agent, _tree) = setup("https://app.example/", None);
    let out = eval_text(
        &mut agent,
        r#"
        const uuid = crypto.randomUUID();
        const uuidOk = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(uuid);
        const bytes = new Uint8Array(32);
        const sameRef = crypto.getRandomValues(bytes) === bytes;
        let nonZero = false;
        for (let i = 0; i < bytes.length; i++) {
            if (bytes[i] !== 0) nonZero = true;
        }
        let quotaErr = '';
        try {
            crypto.getRandomValues(new Uint8Array(65537));
        } catch (e) {
            quotaErr = e.name;
        }

        globalThis.idleLog = [];
        const id1 = requestIdleCallback((deadline) => {
            idleLog.push(`ran:${typeof deadline.timeRemaining === 'function'}:${deadline.timeRemaining() >= 0}`);
        });
        const id2 = requestIdleCallback(() => idleLog.push('cancelled'));
        cancelIdleCallback(id2);

        // AbortSignal.any and AbortSignal.timeout
        const c1 = new AbortController();
        const c2 = new AbortController();
        const combined = AbortSignal.any([c1.signal, c2.signal]);
        const beforeAbort = combined.aborted;
        c2.abort('stop');
        const afterAbort = combined.aborted && combined.reason === 'stop';
        const timed = AbortSignal.timeout(50);

        [uuidOk, sameRef, nonZero, quotaErr, id1 > 0, beforeAbort, afterAbort, timed instanceof AbortSignal].join('|');
        "#,
    );
    assert_eq!(
        out,
        "true|true|true|QuotaExceededError|true|false|true|true"
    );

    page::set_time(&mut agent, Duration::from_millis(100)).expect("advance time");
    agent.run_jobs().expect("run jobs");
    // Idle callback is scheduled via macrotask/timer queue or microtask; verify it doesn't crash on cancel/drain.
    let cancel_missing = eval_text(&mut agent, "idleLog.includes('cancelled')");
    assert_eq!(cancel_missing, "false");
}

#[test]
fn storage_access_api_enforces_activation_and_secure_context() {
    let (mut agent, _tree) = setup("https://accounts.idp.example/embed", None);
    let _ = eval_text(
        &mut agent,
        r#"
        globalThis.saaLog = [];
        document.hasStorageAccess().then((has) => saaLog.push('has:' + has));
        document.requestStorageAccess()
            .then(() => saaLog.push('unactivated:ok'))
            .catch((e) => saaLog.push('unactivated:' + e.name));
        document.requestStorageAccessFor('http://insecure.example')
            .then(() => saaLog.push('insecure:ok'))
            .catch((e) => saaLog.push('insecure:' + e.name));
        'queued';
        "#,
    );
    agent.run_jobs().expect("drain saa jobs");
    assert_eq!(
        eval_text(&mut agent, "saaLog.join('|')"),
        "has:true|unactivated:NotAllowedError|insecure:NotAllowedError"
    );

    // With transient user activation, both requestStorageAccess and requestStorageAccessFor resolve.
    let target = _tree.read().expect("doc").root();
    page::deliver_input(
        &mut agent,
        target,
        &InputEvent::Click {
            client_x: 10,
            client_y: 10,
            modifiers: Modifiers::default(),
        },
    )
    .expect("deliver click");
    let _ = eval_text(
        &mut agent,
        r#"
        globalThis.saaActivated = [];
        document.requestStorageAccess()
            .then(() => saaActivated.push('rsa:ok'))
            .catch((e) => saaActivated.push('rsa:' + e.name));
        document.requestStorageAccessFor('https://sso.partner.example')
            .then(() => saaActivated.push('rsafor:ok'))
            .catch((e) => saaActivated.push('rsafor:' + e.name));
        'queued';
        "#,
    );
    agent.run_jobs().expect("drain activated saa jobs");
    assert_eq!(
        eval_text(&mut agent, "saaActivated.join('|')"),
        "rsa:ok|rsafor:ok"
    );
}

#[test]
fn browser_compat_title_events_svg_and_worker_isolation() {
    let (mut agent, _tree) = setup("https://app.example/page", None);
    let out = eval_text(
        &mut agent,
        r#"
        const html = document.createElement('html');
        const head = document.createElement('head');
        const body = document.createElement('body');
        html.appendChild(head);
        html.appendChild(body);
        document.appendChild(html);

        document.title = '  Hello \n\t  Rustic  ';
        const title = document.title;

        const host = document.createElement('div');
        body.appendChild(host);
        const sr = host.attachShadow({ mode: 'open' });
        const st = document.createElement('style');
        st.textContent = 'p { color: red; }';
        sr.appendChild(st);
        const sheetCount = sr.styleSheets.length;
        const cs = new CSSStyleSheet();
        cs.replaceSync('div { display: block; }');
        document.adoptedStyleSheets = [cs];
        const adoptedCount = document.adoptedStyleSheets.length;

        let gotWheel = false;
        host.addEventListener('wheel', (e) => {
            gotWheel = e instanceof WheelEvent
                && e instanceof MouseEvent
                && e instanceof UIEvent
                && e instanceof Event
                && e.deltaY === 120
                && e.deltaMode === WheelEvent.DOM_DELTA_PIXEL
                && e.getModifierState('Shift') === true
                && typeof e.pageX === 'number'
                && typeof e.which === 'number';
        });
        host.dispatchEvent(new WheelEvent('wheel', { bubbles: true, deltaY: 120, shiftKey: true, button: 0 }));

        const eventsOk = (new ClipboardEvent('copy') instanceof Event)
            && (new StorageEvent('storage', { key: 'k', newValue: 'v' }).key === 'k')
            && (new BeforeUnloadEvent('beforeunload') instanceof Event)
            && (new SecurityPolicyViolationEvent('securitypolicyviolation', { statusCode: 200 }).statusCode === 200)
            && (new FormDataEvent('formdata') instanceof Event)
            && (new KeyboardEvent('keydown', { ctrlKey: true }).keyCode === 0)
            && (new KeyboardEvent('keydown', { ctrlKey: true }).getModifierState('Control') === true);

        const svgOk = (SVGAElement.prototype instanceof SVGElement)
            && (SVGPathElement.prototype instanceof SVGElement);

        document.cookie = 'a=1';
        host.dataset.fooBar = 'baz';
        host.hidden = true;
        const apisOk = document.cookie.includes('a=1')
            && host.getAttribute('data-foo-bar') === 'baz'
            && host.hidden === true
            && typeof window.visualViewport === 'object'
            && typeof window.screen === 'object'
            && typeof window.trustedTypes === 'object'
            && (new Image() instanceof Element)
            && (new Option('lbl', 'val').textContent === 'lbl')
            && typeof new XMLSerializer().serializeToString === 'function'
            && typeof performance.timing === 'object';

        [title, sheetCount, adoptedCount, gotWheel, eventsOk, svgOk, apisOk].join('|');
        "#,
    );
    assert_eq!(out, "Hello Rustic|1|1|true|true|true|true");

    // Verify Window-only compat constructors are not leaked into worker globals.
    let _ = eval_text(
        &mut agent,
        r#"
        globalThis.workerCompatCheck = null;
        const wBlob = new Blob([
            'self.postMessage([typeof WheelEvent, typeof SVGAElement, typeof CSSStyleSheet, typeof XMLSerializer].join("|"));'
        ], { type: 'application/javascript' });
        const w = new Worker(URL.createObjectURL(wBlob));
        w.onmessage = (e) => { globalThis.workerCompatCheck = e.data; };
        'started';
        "#,
    );
    page::pump_workers_with_time(&mut agent, 10).expect("pump worker");
    assert_eq!(
        eval_text(&mut agent, "globalThis.workerCompatCheck"),
        "undefined|undefined|undefined|undefined"
    );
}

#[test]
fn named_node_map_attr_and_attribute_helpers() {
    let (mut agent, _tree) = setup("https://app.example/page", None);
    let out = eval_text(
        &mut agent,
        r#"
        const el = document.createElement('div');
        const emptyCheck = el.hasAttributes() === false && el.attributes.length === 0;
        el.setAttribute('id', 'hero');
        el.setAttribute('data-x', '42');
        const attrs = el.attributes;
        const lenOk = el.hasAttributes() === true
            && attrs instanceof NamedNodeMap
            && attrs.length === 2
            && attrs[0] instanceof Attr
            && attrs[0] instanceof Node
            && attrs[0].nodeType === 2
            && attrs[0].name === 'id'
            && attrs[0].value === 'hero'
            && attrs[0].ownerElement === el
            && attrs[0].specified === true
            && attrs['data-x'].value === '42'
            && attrs.item(1).name === 'data-x'
            && attrs.getNamedItem('data-x').value === '42';
        const spread = [...el.attributes].map(a => a.name + '=' + a.value).join(',');
        attrs[1].value = '99';
        const liveWrite = el.getAttribute('data-x') === '99';
        const removed = attrs.removeNamedItem('id');
        const removeOk = removed.name === 'id'
            && removed.value === 'hero'
            && removed.ownerElement === null
            && !el.hasAttribute('id')
            && attrs.length === 1;
        const t1 = el.toggleAttribute('disabled') === true && el.hasAttribute('disabled');
        const t2 = el.toggleAttribute('disabled', true) === true && el.hasAttribute('disabled');
        const t3 = el.toggleAttribute('disabled', false) === false && !el.hasAttribute('disabled');
        const t4 = el.toggleAttribute('disabled') === true && el.toggleAttribute('disabled') === false;
        const created = document.createAttribute('FOO');
        created.value = 'bar';
        const replaced = el.setAttributeNode(created);
        const createOk = created.name === 'foo'
            && created.ownerElement === el
            && replaced === null
            && el.getAttribute('foo') === 'bar';
        [emptyCheck, lenOk, spread, liveWrite, removeOk, t1 && t2 && t3 && t4, createOk].join('|');
        "#,
    );
    assert_eq!(out, "true|true|id=hero,data-x=42|true|true|true|true");
}

#[test]
fn html_hyperlink_element_utils() {
    let (mut agent, _tree) = setup("https://app.example/page", None);
    let out = eval_text(
        &mut agent,
        r#"
        const emptyA = document.createElement('a');
        const emptyOk = emptyA.href === ''
            && emptyA.origin === ''
            && emptyA.protocol === ''
            && emptyA.host === ''
            && emptyA.hostname === ''
            && emptyA.port === ''
            && emptyA.pathname === ''
            && emptyA.search === ''
            && emptyA.hash === ''
            && emptyA.toString() === '';

        const a = document.createElement('a');
        a.href = '/watch?v=abc#t=10';
        const readOk = a.href === 'https://app.example/watch?v=abc#t=10'
            && a.origin === 'https://app.example'
            && a.protocol === 'https:'
            && a.host === 'app.example'
            && a.hostname === 'app.example'
            && a.port === ''
            && a.pathname === '/watch'
            && a.search === '?v=abc'
            && a.hash === '#t=10'
            && a.toString() === a.href;

        a.pathname = '/results';
        a.search = '?q=rust';
        a.hash = '#top';
        const writeOk = a.href === 'https://app.example/results?q=rust#top'
            && a.getAttribute('href') === 'https://app.example/results?q=rust#top'
            && a.pathname === '/results';

        const area = document.createElement('area');
        area.href = 'https://other.example:8443/p?x=1#h';
        const areaOk = area.origin === 'https://other.example:8443'
            && area.host === 'other.example:8443'
            && area.port === '8443'
            && area.pathname === '/p'
            && area.search === '?x=1'
            && area.hash === '#h'
            && area.toString() === area.href;

        [emptyOk, readOk, writeOk, areaOk].join('|');
        "#,
    );
    assert_eq!(out, "true|true|true|true");
}

#[test]
fn url_create_object_url_accepts_media_source() {
    let (mut agent, _tree) = setup("https://app.example/watch", None);
    let out = eval_text(
        &mut agent,
        r#"
        const ms = new MediaSource();
        const msUrl = URL.createObjectURL(ms);
        const isBlobUrl = typeof msUrl === 'string' && msUrl.startsWith('blob:null/');
        URL.revokeObjectURL(msUrl);

        let threw = false;
        try {
            URL.createObjectURL({});
        } catch (e) {
            threw = e instanceof TypeError;
        }
        [isBlobUrl, threw].join('|');
        "#,
    );
    assert_eq!(out, "true|true");
}
