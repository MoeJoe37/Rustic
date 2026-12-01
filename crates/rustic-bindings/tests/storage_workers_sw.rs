//! Integration & WPT-style conformance tests for:
//! - IndexedDB 3.0 DOM bindings (`storage.indexeddb`)
//! - Web Workers & SharedWorkers (`storage.workers`)
//! - Cache API, Service Workers & StorageManager (`storage.offline`)
//! - Cross-origin / third-party partition isolation & Clear-Site-Data (`storage.conformance`)

use std::cell::{Ref, RefCell, RefMut};
use std::collections::HashMap;
use std::rc::Rc;

use rustic_bindings::dom_exception;
use rustic_bindings::page::{
    self, FetchHost, NetworkFailure, PageTree, ScriptRequest, ScriptResponse, WorkerLimits,
};
use rustic_dom::{Document, DocumentLimits};
use rustic_js::runtime::{Agent, Value};
use rustic_storage::{Profile, Quotas, StorageKey};
use rustic_url::Url;

#[derive(Debug)]
struct TestTree {
    doc: RefCell<Document>,
}

impl TestTree {
    fn new() -> Rc<Self> {
        Rc::new(Self {
            doc: RefCell::new(Document::new(DocumentLimits::default()).expect("test document")),
        })
    }
}

impl PageTree for TestTree {
    fn read(&self) -> Option<Ref<'_, Document>> {
        self.doc.try_borrow().ok()
    }

    fn write(&self) -> Option<RefMut<'_, Document>> {
        self.doc.try_borrow_mut().ok()
    }
}

type RouteResponse = (u16, String, Vec<(String, Vec<u8>)>);

#[derive(Debug)]
struct MockFetchHost {
    base: Url,
    routes: RefCell<HashMap<String, RouteResponse>>,
}

impl MockFetchHost {
    fn new(base: &str) -> Rc<Self> {
        Rc::new(Self {
            base: Url::parse(base, None).expect("valid base url"),
            routes: RefCell::new(HashMap::new()),
        })
    }

    fn add_text(&self, url: &str, body: &str) {
        self.routes.borrow_mut().insert(
            url.to_owned(),
            (
                200,
                body.to_owned(),
                vec![(
                    "content-type".to_owned(),
                    b"application/javascript".to_vec(),
                )],
            ),
        );
    }
}

impl FetchHost for MockFetchHost {
    fn base_url(&self) -> Option<Url> {
        Some(self.base.clone())
    }

    fn fetch(&self, request: ScriptRequest) -> Result<ScriptResponse, NetworkFailure> {
        let key = request.url.serialize();
        let routes = self.routes.borrow();
        let Some((status, body, headers)) = routes.get(&key) else {
            return Ok(ScriptResponse {
                kind: "basic",
                url: Some(request.url),
                redirected: false,
                status: 404,
                status_text: b"Not Found".to_vec(),
                headers: Vec::new(),
                body: b"not found".to_vec(),
                reader: None,
            });
        };
        Ok(ScriptResponse {
            kind: "basic",
            url: Some(request.url),
            redirected: false,
            status: *status,
            status_text: b"OK".to_vec(),
            headers: headers.clone(),
            body: body.as_bytes().to_vec(),
            reader: None,
        })
    }
}

fn setup_page(
    origin: &str,
    top_level_site: &str,
    profile: Rc<RefCell<Profile>>,
    fetch_host: Option<Rc<MockFetchHost>>,
) -> Agent {
    let mut agent = Agent::with_heap_limit(32 * 1024 * 1024).expect("agent");
    dom_exception::install(&mut agent).expect("dom_exception");
    page::install(&mut agent, TestTree::new()).expect("page::install");
    let key = StorageKey::new(origin, top_level_site).expect("valid storage key");
    page::attach_profile(&mut agent, profile, key).expect("attach_profile");
    if let Some(host) = fetch_host {
        page::attach_fetch(&mut agent, host).expect("attach_fetch");
    }
    agent
}

fn eval_str(agent: &mut Agent, code: &str) -> String {
    let val = agent.evaluate(code).expect("eval succeeded");
    let _ = agent.run_jobs();
    let Some(sid) = val.as_string() else {
        panic!("expected string value, got {val:?}");
    };
    String::from_utf16_lossy(&agent.heap.string(sid).to_units())
}

fn eval_bool(agent: &mut Agent, code: &str) -> bool {
    let val = agent.evaluate(code).expect("eval succeeded");
    let _ = agent.run_jobs();
    val == Value::TRUE
}

fn eval_void(agent: &mut Agent, code: &str) {
    if let Err(err) = agent.evaluate(code) {
        if let rustic_js::EvalError::Throw(val) = err {
            let msg = agent
                .to_string(val)
                .map(|s| String::from_utf16_lossy(&agent.heap.string(s).to_units()))
                .unwrap_or_else(|_| format!("{val:?}"));
            panic!("eval threw JS exception: {msg}");
        }
        panic!("eval failed: {err:?}");
    }
    let _ = agent.run_jobs();
}

// ===========================================================================
// 1. IndexedDB 3.0 conformance & integration tests
// ===========================================================================

#[test]
fn idb_upgrade_crud_indexes_cursors_and_key_ranges() {
    let profile = Rc::new(RefCell::new(Profile::ephemeral(Quotas::default())));
    let mut agent = setup_page(
        "https://app.example",
        "https://app.example",
        Rc::clone(&profile),
        None,
    );

    eval_void(
        &mut agent,
        r#"
        globalThis.log = [];
        globalThis.done = false;

        const openReq = indexedDB.open("usersDb", 1);
        openReq.onupgradeneeded = (e) => {
            log.push("upgrade:" + e.oldVersion + "->" + e.newVersion);
            const db = e.target.result;
            const store = db.createObjectStore("users", { keyPath: "id", autoIncrement: true });
            store.createIndex("byEmail", "email", { unique: true });
            store.createIndex("byTag", "tags", { multiEntry: true });
        };
        openReq.onsuccess = (e) => {
            const db = e.target.result;
            log.push("opened:" + db.name + ":v" + db.version);
            const tx = db.transaction("users", "readwrite");
            const store = tx.objectStore("users");
            store.add({ email: "alice@example.com", name: "Alice", tags: ["admin", "dev"], bin: new Uint8Array([1, 2, 3]) });
            store.add({ email: "bob@example.com", name: "Bob", tags: ["dev"], bin: new Uint8Array([4, 5]) });
            store.add({ email: "carol@example.com", name: "Carol", tags: ["ops"], bin: new Uint8Array([6]) });
            tx.oncomplete = () => {
                log.push("write_complete");
                const rtx = db.transaction("users", "readonly");
                const rstore = rtx.objectStore("users");
                const cReq = rstore.count();
                cReq.onsuccess = () => log.push("count:" + cReq.result);

                const byEmail = rstore.index("byEmail");
                const eReq = byEmail.get("bob@example.com");
                eReq.onsuccess = () => log.push("byEmail:" + eReq.result.name + ":" + eReq.result.bin[1]);

                const byTag = rstore.index("byTag");
                const tReq = byTag.getAll("dev");
                tReq.onsuccess = () => log.push("byTag_dev:" + tReq.result.length);

                // Cursor in reverse order over IDBKeyRange.bound(1, 3)
                const range = IDBKeyRange.bound(1, 3, false, false);
                log.push("range_inc_2:" + range.includes(2) + ":range_inc_4:" + range.includes(4));
                const names = [];
                const curReq = rstore.openCursor(range, "prev");
                curReq.onsuccess = (ce) => {
                    const cursor = ce.target.result;
                    if (cursor) {
                        names.push(cursor.value.name);
                        cursor.continue();
                    } else {
                        log.push("prev:" + names.join(","));
                        globalThis.done = true;
                    }
                };
            };
        };
        "#,
    );

    assert!(eval_bool(&mut agent, "globalThis.done === true"));
    let log = eval_str(&mut agent, "globalThis.log.join('|')");
    assert!(log.contains("upgrade:0->1"), "log was: {log}");
    assert!(log.contains("opened:usersDb:v1"), "log was: {log}");
    assert!(log.contains("write_complete"), "log was: {log}");
    assert!(log.contains("count:3"), "log was: {log}");
    assert!(log.contains("byEmail:Bob:5"), "log was: {log}");
    assert!(log.contains("byTag_dev:2"), "log was: {log}");
    assert!(
        log.contains("range_inc_2:true:range_inc_4:false"),
        "log was: {log}"
    );
    assert!(log.contains("prev:Carol,Bob,Alice"), "log was: {log}");

    // Verify indexedDB.cmp ordering: number < string < array
    assert!(eval_bool(
        &mut agent,
        r#"indexedDB.cmp(1, "a") === -1 && indexedDB.cmp("a", [1]) === -1 && indexedDB.cmp(42, 42) === 0"#
    ));
}

#[test]
fn idb_errors_abort_rollback_and_versionchange() {
    let profile = Rc::new(RefCell::new(Profile::ephemeral(Quotas::default())));
    let mut agent = setup_page(
        "https://app.example",
        "https://app.example",
        Rc::clone(&profile),
        None,
    );

    eval_void(
        &mut agent,
        r#"
        globalThis.errs = [];
        globalThis.finalCount = -1;
        globalThis.deleted = false;

        const req = indexedDB.open("atomicDb", 1);
        req.onupgradeneeded = (e) => {
            const db = e.target.result;
            const s = db.createObjectStore("items", { keyPath: "id" });
            s.createIndex("uniq", "code", { unique: true });
        };
        req.onsuccess = (e) => {
            const db = e.target.result;

            // 1. Seed one valid record
            const tx1 = db.transaction("items", "readwrite");
            tx1.objectStore("items").add({ id: 1, code: "A" });
            tx1.oncomplete = () => {
                // 2. ReadOnlyError when writing in readonly tx
                const rtx = db.transaction("items", "readonly");
                try {
                    rtx.objectStore("items").put({ id: 2, code: "B" });
                } catch (err) {
                    errs.push(err.name);
                }

                rtx.oncomplete = () => {
                    // 3. DataError on missing key
                    const wtx = db.transaction("items", "readwrite");
                    try {
                        wtx.objectStore("items").put({ code: "NO_ID" });
                    } catch (err) {
                        errs.push(err.name);
                    }

                    // 4. Write + explicit abort -> must roll back cleanly!
                    wtx.objectStore("items").put({ id: 2, code: "B" });
                    wtx.abort();

                    // 5. TransactionInactiveError / InvalidStateError after abort
                    try {
                        wtx.objectStore("items").get(1);
                    } catch (err) {
                        errs.push(err.name);
                    }

                    // 6. Verify rollback: count must still be 1!
                    const checkTx = db.transaction("items", "readonly");
                    const c = checkTx.objectStore("items").count();
                    c.onsuccess = () => {
                        globalThis.finalCount = c.result;
                        db.close();
                        const del = indexedDB.deleteDatabase("atomicDb");
                        del.onsuccess = () => { globalThis.deleted = true; };
                    };
                };
            };
        };
        "#,
    );

    let errs = eval_str(&mut agent, "globalThis.errs.join(',')");
    assert!(errs.contains("ReadOnlyError"), "errs: {errs}");
    assert!(errs.contains("DataError"), "errs: {errs}");
    assert!(
        errs.contains("InvalidStateError") || errs.contains("TransactionInactiveError"),
        "errs: {errs}"
    );
    assert!(eval_bool(&mut agent, "globalThis.finalCount === 1"));
    assert!(eval_bool(&mut agent, "globalThis.deleted === true"));
}

// ===========================================================================
// 2. Web Workers & SharedWorkers tests
// ===========================================================================

#[test]
fn workers_classic_module_transfer_import_scripts_and_apis() {
    let profile = Rc::new(RefCell::new(Profile::ephemeral(Quotas::default())));
    let host = MockFetchHost::new("https://app.example/index.html");

    // Classic worker using importScripts, WebAssembly.validate, fetch, caches, and ArrayBuffer transfer
    host.add_text(
        "https://app.example/helper.js",
        "globalThis.HELPER_MAGIC = 40;",
    );
    host.add_text("https://app.example/data.txt", "from-network");
    host.add_text(
        "https://app.example/worker.js",
        r#"
        importScripts("/helper.js");
        const hasDom = (typeof window !== "undefined") || (typeof document !== "undefined");
        const wasmValid = WebAssembly.validate(new Uint8Array([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]));
        self.onmessageerror = () => self.postMessage({ err: "WORKER_MSGERR" });
        self.onmessage = async (e) => {
            try {
                if (e.data && e.data.buf) {
                    const view = new Uint8Array(e.data.buf);
                    const sum = view[0] + view[1] + HELPER_MAGIC;
                    const resp = await fetch("https://app.example/data.txt");
                    const txt = await resp.text();
                    const cache = await caches.open("worker-cache");
                    await cache.put("https://app.example/k", new Response("cached-by-worker"));
                    const replyBuf = new Uint8Array([sum, 99]).buffer;
                    self.postMessage({
                        sum,
                        hasDom,
                        wasmValid,
                        txt,
                        href: self.location.href,
                        replyBuf
                    }, [replyBuf]);
                } else {
                    self.postMessage({ err: "NO_BUF:" + typeof e.data });
                }
            } catch (err) {
                self.postMessage({ err: String(err) });
            }
        };
        "#,
    );

    // Module worker importing an ES module and checking import.meta.url
    host.add_text("https://app.example/mod_dep.js", "export const FACTOR = 7;");
    host.add_text(
        "https://app.example/mod_worker.js",
        r#"
        import { FACTOR } from "./mod_dep.js";
        let importScriptsBlocked = false;
        try { importScripts("/helper.js"); } catch (e) { importScriptsBlocked = true; }
        self.onmessage = (e) => {
            self.postMessage({
                val: e.data * FACTOR,
                metaUrl: import.meta.url,
                importScriptsBlocked
            });
        };
        "#,
    );

    let mut agent = setup_page(
        "https://app.example",
        "https://app.example",
        Rc::clone(&profile),
        Some(Rc::clone(&host)),
    );

    // 1. Classic worker + ArrayBuffer transfer + importScripts + fetch + caches + Wasm
    eval_void(
        &mut agent,
        r#"
        globalThis.classicResult = null;
        globalThis.wlog = [];
        globalThis.senderDetached = false;
        const w = new Worker("/worker.js", { name: "calc" });
        w.onerror = (e) => {
            wlog.push("ONERROR:" + e.message);
        };
        w.onmessageerror = () => {
            wlog.push("PARENT_MSGERR");
        };
        w.onmessage = (e) => {
            if (e.data && e.data.err) {
                wlog.push("CATCH:" + e.data.err);
                return;
            }
            const bytes = new Uint8Array(e.data.replyBuf);
            globalThis.classicResult = e.data.sum + ":" + bytes[1] + ":" + e.data.hasDom + ":" + e.data.wasmValid + ":" + e.data.txt + ":" + e.data.href;
        };
        const ab = new Uint8Array([1, 1]).buffer;
        w.postMessage({ buf: ab }, [ab]);
        globalThis.senderDetached = (ab.byteLength === 0);
        globalThis.w1 = w;
        "#,
    );
    assert!(eval_bool(&mut agent, "globalThis.senderDetached === true"));
    let p1 = page::pump_workers(&mut agent).expect("pump classic worker");
    let p2 = page::pump_workers(&mut agent).expect("pump classic worker reply");
    let wlog = eval_str(&mut agent, "globalThis.wlog.join('|')");
    let res = eval_str(&mut agent, "String(globalThis.classicResult)");
    assert_eq!(
        res, "42:99:false:true:from-network:https://app.example/worker.js",
        "p1={p1} p2={p2} wlog={wlog}"
    );

    // Verify the worker wrote to the shared origin Cache API!
    eval_void(
        &mut agent,
        r#"
        globalThis.fromWorkerCache = "";
        caches.match("https://app.example/k").then(r => r.text()).then(t => { globalThis.fromWorkerCache = t; });
        "#,
    );
    assert_eq!(
        eval_str(&mut agent, "globalThis.fromWorkerCache"),
        "cached-by-worker"
    );

    // 2. Module worker + ES import + import.meta.url + importScripts rejection
    eval_void(
        &mut agent,
        r#"
        globalThis.modResult = null;
        const mw = new Worker("/mod_worker.js", { type: "module" });
        mw.onmessage = (e) => {
            globalThis.modResult = e.data.val + ":" + e.data.metaUrl + ":" + e.data.importScriptsBlocked;
        };
        mw.postMessage(6);
        "#,
    );
    page::pump_workers(&mut agent).expect("pump module worker");
    assert_eq!(
        eval_str(&mut agent, "globalThis.modResult"),
        "42:https://app.example/mod_worker.js:true"
    );

    // 3. Blob URL worker + setTimeout + self.close()
    eval_void(
        &mut agent,
        r#"
        globalThis.blobResult = null;
        const blob = new Blob([
            'setTimeout(() => { self.postMessage("from-blob-timer"); self.close(); }, 50);'
        ], { type: "application/javascript" });
        const burl = URL.createObjectURL(blob);
        const bw = new Worker(burl);
        bw.onmessage = (e) => { globalThis.blobResult = e.data; };
        "#,
    );
    page::pump_workers_with_time(&mut agent, 60).expect("pump blob worker timer");
    assert_eq!(
        eval_str(&mut agent, "globalThis.blobResult"),
        "from-blob-timer"
    );

    // 4. Terminate + worker limits enforcement
    page::set_worker_limits(
        &mut agent,
        WorkerLimits {
            max_workers: 2,
            ..WorkerLimits::default()
        },
    )
    .expect("set_worker_limits");
    let limit_err = eval_str(
        &mut agent,
        r#"
        let errName = "none";
        try {
            new Worker("/worker.js");
        } catch (e) {
            errName = e.name;
        }
        errName;
        "#,
    );
    assert_eq!(limit_err, "QuotaExceededError");

    // Teardown on unload
    page::terminate_all_workers(&mut agent).expect("terminate_all_workers");
    assert_eq!(page::live_worker_count(&mut agent).expect("count"), 0);
}

#[test]
fn shared_worker_multi_client_connect_and_messaging() {
    let profile = Rc::new(RefCell::new(Profile::ephemeral(Quotas::default())));
    let host = MockFetchHost::new("https://app.example/index.html");
    host.add_text(
        "https://app.example/shared.js",
        r#"
        let counter = 0;
        self.onconnect = (e) => {
            const port = e.ports[0];
            port.onmessage = (me) => {
                counter += me.data;
                port.postMessage(counter);
            };
        };
        "#,
    );

    let mut agent = setup_page(
        "https://app.example",
        "https://app.example",
        Rc::clone(&profile),
        Some(Rc::clone(&host)),
    );

    eval_void(
        &mut agent,
        r#"
        globalThis.replies = [];
        const sw1 = new SharedWorker("/shared.js", "acc");
        const sw2 = new SharedWorker("/shared.js", "acc");
        sw1.port.onmessage = (e) => replies.push("c1:" + e.data);
        sw2.port.onmessage = (e) => replies.push("c2:" + e.data);
        sw1.port.postMessage(10);
        sw2.port.postMessage(5);
        "#,
    );

    page::pump_workers(&mut agent).expect("pump shared worker");
    page::pump_workers(&mut agent).expect("pump shared worker replies");
    let replies = eval_str(&mut agent, "globalThis.replies.join(',')");
    assert_eq!(replies, "c1:10,c2:15");
}

// ===========================================================================
// 3. Cache API, Service Workers & StorageManager tests
// ===========================================================================

#[test]
fn cache_api_crud_vary_options_and_validation() {
    let profile = Rc::new(RefCell::new(Profile::ephemeral(Quotas::default())));
    let host = MockFetchHost::new("https://app.example/");
    host.add_text("https://app.example/a.txt", "alpha");
    host.add_text("https://app.example/b.txt", "beta");

    let mut agent = setup_page(
        "https://app.example",
        "https://app.example",
        Rc::clone(&profile),
        Some(Rc::clone(&host)),
    );

    eval_void(
        &mut agent,
        r#"
        globalThis.out = [];
        (async () => {
            const c = await caches.open("v1");
            await c.put(
                new Request("https://app.example/item?v=1", { headers: [["Accept-Language", "en"]] }),
                new Response("en-body", { headers: [["Vary", "Accept-Language"]] })
            );
            await c.put(
                new Request("https://app.example/item?v=1", { headers: [["Accept-Language", "fr"]] }),
                new Response("fr-body", { headers: [["Vary", "Accept-Language"]] })
            );

            const mEn = await c.match(new Request("https://app.example/item?v=1", { headers: [["Accept-Language", "en"]] }));
            out.push("en:" + await mEn.text());

            const mFr = await c.match(new Request("https://app.example/item?v=1", { headers: [["Accept-Language", "fr"]] }));
            out.push("fr:" + await mFr.text());

            const mMiss = await c.match(new Request("https://app.example/item?v=1", { headers: [["Accept-Language", "de"]] }));
            out.push("miss:" + (mMiss === undefined));

            const mIgnoreVary = await c.match(new Request("https://app.example/item?v=2"), { ignoreSearch: true, ignoreVary: true });
            out.push("ignore:" + await mIgnoreVary.text());

            await c.addAll(["https://app.example/a.txt", "https://app.example/b.txt"]);
            const allKeys = await c.keys();
            out.push("keys:" + allKeys.length);

            // Validation: Vary: * must reject
            let varyStarRejected = false;
            try {
                await c.put("https://app.example/bad", new Response("x", { headers: [["Vary", "*"]] }));
            } catch (e) {
                varyStarRejected = true;
            }
            out.push("varyStarRejected:" + varyStarRejected);

            // Validation: status 206 must reject
            let partialRejected = false;
            try {
                await c.put("https://app.example/part", new Response("x", { status: 206 }));
            } catch (e) {
                partialRejected = true;
            }
            out.push("partialRejected:" + partialRejected);

            const cacheNames = await caches.keys();
            out.push("caches:" + cacheNames.join(","));
            const delOk = await caches.delete("v1");
            const hasAfter = await caches.has("v1");
            out.push("del:" + delOk + ":has:" + hasAfter);
        })();
        "#,
    );

    let out = eval_str(&mut agent, "globalThis.out.join('|')");
    assert!(out.contains("en:en-body"), "out: {out}");
    assert!(out.contains("fr:fr-body"), "out: {out}");
    assert!(out.contains("miss:true"), "out: {out}");
    assert!(out.contains("ignore:en-body"), "out: {out}");
    assert!(out.contains("keys:4"), "out: {out}");
    assert!(out.contains("varyStarRejected:true"), "out: {out}");
    assert!(out.contains("partialRejected:true"), "out: {out}");
    assert!(out.contains("caches:v1"), "out: {out}");
    assert!(out.contains("del:true:has:false"), "out: {out}");
}

#[test]
fn service_worker_lifecycle_fetch_interception_and_storage_manager() {
    let profile = Rc::new(RefCell::new(Profile::ephemeral(Quotas::default())));
    let host = MockFetchHost::new("https://app.example/index.html");
    host.add_text(
        "https://app.example/sw.js",
        r#"
        self.oninstall = (e) => {
            e.waitUntil(
                caches.open("sw-v1").then((c) => c.put("https://app.example/cached", new Response("from-sw-cache")))
            );
            self.skipWaiting();
        };
        self.onactivate = (e) => {
            e.waitUntil(self.clients.claim());
        };
        self.onfetch = (e) => {
            if (e.request.url.endsWith("/synthetic")) {
                e.respondWith(new Response("hello-from-sw", { status: 201, headers: [["x-sw", "yes"]] }));
            } else if (e.request.url.endsWith("/cached")) {
                e.respondWith(caches.match(e.request));
            }
            // Any other URL does NOT call respondWith -> falls through to network.
        };
        "#,
    );

    let mut agent = setup_page(
        "https://app.example",
        "https://app.example",
        Rc::clone(&profile),
        Some(Rc::clone(&host)),
    );

    eval_void(
        &mut agent,
        r#"
        globalThis.swOut = [];
        (async () => {
            const reg = await navigator.serviceWorker.register("/sw.js");
            swOut.push("scope:" + reg.scope);
            swOut.push("active:" + (reg.active !== null && reg.active.state === "activated"));
            swOut.push("controller:" + (navigator.serviceWorker.controller !== null));
            const readyReg = await navigator.serviceWorker.ready;
            swOut.push("ready:" + (readyReg.scope === reg.scope));

            // StorageManager: estimate, persist, persisted
            const est = await navigator.storage.estimate();
            swOut.push("est_ok:" + (est.usage > 0 && est.quota > 0 && est.usageDetails.caches > 0));
            const p1 = await navigator.storage.persisted();
            const granted = await navigator.storage.persist();
            const p2 = await navigator.storage.persisted();
            swOut.push("persist:" + p1 + ":" + granted + ":" + p2);
            globalThis.swReg = reg;
        })();
        "#,
    );

    let sw_out = eval_str(&mut agent, "globalThis.swOut.join('|')");
    assert!(
        sw_out.contains("scope:https://app.example/"),
        "sw_out: {sw_out}"
    );
    assert!(sw_out.contains("active:true"), "sw_out: {sw_out}");
    assert!(sw_out.contains("controller:true"), "sw_out: {sw_out}");
    assert!(sw_out.contains("ready:true"), "sw_out: {sw_out}");
    assert!(sw_out.contains("est_ok:true"), "sw_out: {sw_out}");
    assert!(
        sw_out.contains("persist:false:true:true"),
        "sw_out: {sw_out}"
    );

    // Test FetchEvent interception: synthetic response
    let synth_req = ScriptRequest {
        method: "GET".to_owned(),
        url: Url::parse("https://app.example/synthetic", None).unwrap(),
        headers: Vec::new(),
        body: None,
        mode: "cors".to_owned(),
        credentials: "same-origin".to_owned(),
        redirect: "follow".to_owned(),
        referrer_policy: String::new(),
    };
    let synth_resp = page::intercept_service_worker_fetch(&mut agent, &synth_req)
        .expect("intercept synthetic")
        .expect("SW responded");
    assert_eq!(synth_resp.status, 201);
    assert_eq!(synth_resp.body, b"hello-from-sw");

    // Test FetchEvent interception: cached response from SW Cache API
    let cached_req = ScriptRequest {
        method: "GET".to_owned(),
        url: Url::parse("https://app.example/cached", None).unwrap(),
        headers: Vec::new(),
        body: None,
        mode: "cors".to_owned(),
        credentials: "same-origin".to_owned(),
        redirect: "follow".to_owned(),
        referrer_policy: String::new(),
    };
    let cached_resp = page::intercept_service_worker_fetch(&mut agent, &cached_req)
        .expect("intercept cached")
        .expect("SW responded from cache");
    assert_eq!(cached_resp.status, 200);
    assert_eq!(cached_resp.body, b"from-sw-cache");

    // Test network fallback when SW does not call respondWith
    let passthrough_req = ScriptRequest {
        method: "GET".to_owned(),
        url: Url::parse("https://app.example/passthrough", None).unwrap(),
        headers: Vec::new(),
        body: None,
        mode: "cors".to_owned(),
        credentials: "same-origin".to_owned(),
        redirect: "follow".to_owned(),
        referrer_policy: String::new(),
    };
    assert!(
        page::intercept_service_worker_fetch(&mut agent, &passthrough_req)
            .expect("intercept passthrough")
            .is_none()
    );

    // Unregister clears controller
    eval_void(
        &mut agent,
        r#"
        globalThis.unregOk = false;
        globalThis.swReg.unregister().then(ok => { globalThis.unregOk = ok && navigator.serviceWorker.controller === null; });
        "#,
    );
    assert!(eval_bool(&mut agent, "globalThis.unregOk === true"));
}

#[test]
fn service_workers_need_a_secure_context_and_a_fetchable_script() {
    let profile = Rc::new(RefCell::new(Profile::ephemeral(Quotas::default())));
    let insecure_host = MockFetchHost::new("http://plain.example/index.html");
    insecure_host.add_text("http://plain.example/sw.js", "self.onfetch = () => {};");
    let mut insecure = setup_page(
        "http://plain.example",
        "http://plain.example",
        Rc::clone(&profile),
        Some(Rc::clone(&insecure_host)),
    );
    eval_void(
        &mut insecure,
        r#"
        globalThis.out = "pending";
        navigator.serviceWorker.register("/sw.js").then(
            () => { out = "registered"; },
            (e) => { out = e.name; });
        "#,
    );
    assert_eq!(eval_str(&mut insecure, "globalThis.out"), "SecurityError");

    // A script that cannot be fetched leaves no registration behind.
    let host = MockFetchHost::new("https://app.example/index.html");
    let mut agent = setup_page(
        "https://app.example",
        "https://app.example",
        Rc::clone(&profile),
        Some(Rc::clone(&host)),
    );
    eval_void(
        &mut agent,
        r#"
        globalThis.out = "pending";
        (async () => {
            try {
                await navigator.serviceWorker.register("/missing.js");
                out = "registered";
            } catch (e) {
                const regs = await navigator.serviceWorker.getRegistrations();
                out = e.name + ":" + regs.length;
            }
        })();
        "#,
    );
    assert_eq!(eval_str(&mut agent, "globalThis.out"), "TypeError:0");
}

#[test]
fn storage_cross_origin_and_third_party_partition_isolation() {
    let profile = Rc::new(RefCell::new(Profile::ephemeral(Quotas::default())));

    // First-party origin A under site A
    let mut page_a1 = setup_page(
        "https://a.example",
        "https://a.example",
        Rc::clone(&profile),
        None,
    );
    // Same origin A embedded under third-party top-level site B (different partition!)
    let mut page_a_3p = setup_page(
        "https://a.example",
        "https://b.example",
        Rc::clone(&profile),
        None,
    );
    // Different origin B under site B
    let mut page_b = setup_page(
        "https://b.example",
        "https://b.example",
        Rc::clone(&profile),
        None,
    );

    // Write to Cache API + IndexedDB in page_a1
    eval_void(
        &mut page_a1,
        r#"
        (async () => {
            const c = await caches.open("secret");
            await c.put("https://a.example/token", new Response("A1-SECRET"));
        })();
        const r = indexedDB.open("idb", 1);
        r.onupgradeneeded = (e) => e.target.result.createObjectStore("kv");
        r.onsuccess = (e) => {
            const tx = e.target.result.transaction("kv", "readwrite");
            tx.objectStore("kv").put("A1-IDB", "k");
        };
        "#,
    );

    // page_a_3p (same origin, different top-level site) must NOT see A1's cache or IDB!
    eval_void(
        &mut page_a_3p,
        r#"
        globalThis.isolated = false;
        (async () => {
            const m = await caches.match("https://a.example/token");
            const dbs = await indexedDB.databases();
            globalThis.isolated = (m === undefined && dbs.length === 0);
        })();
        "#,
    );
    assert!(eval_bool(&mut page_a_3p, "globalThis.isolated === true"));

    // page_b (cross-origin) must NOT see A1's cache or IDB, and writes its own data
    eval_void(
        &mut page_b,
        r#"
        globalThis.bIsolated = false;
        (async () => {
            const m = await caches.match("https://a.example/token");
            const c = await caches.open("b-cache");
            await c.put("https://b.example/x", new Response("B-DATA"));
            globalThis.bIsolated = (m === undefined);
        })();
        "#,
    );
    assert!(eval_bool(&mut page_b, "globalThis.bIsolated === true"));

    // Clear-Site-Data for origin A evicts A1's data while preserving B's data
    let _ = profile.borrow_mut().clear_origin("https://a.example");

    eval_void(
        &mut page_a1,
        r#"
        globalThis.aCleared = false;
        caches.match("https://a.example/token").then(m => { globalThis.aCleared = (m === undefined); });
        "#,
    );
    assert!(eval_bool(&mut page_a1, "globalThis.aCleared === true"));

    eval_void(
        &mut page_b,
        r#"
        globalThis.bIntact = "";
        caches.match("https://b.example/x").then(r => r.text()).then(t => { globalThis.bIntact = t; });
        "#,
    );
    assert_eq!(eval_str(&mut page_b, "globalThis.bIntact"), "B-DATA");

    // Private profile refuses navigator.storage.persist()
    let priv_profile = Rc::new(RefCell::new(Profile::private(Quotas::default())));
    let mut priv_page = setup_page("https://a.example", "https://a.example", priv_profile, None);
    eval_void(
        &mut priv_page,
        r#"
        globalThis.privPersist = true;
        navigator.storage.persist().then(v => { globalThis.privPersist = v; });
        "#,
    );
    assert!(eval_bool(
        &mut priv_page,
        "globalThis.privPersist === false"
    ));
}
