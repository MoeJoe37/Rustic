//! Integration tests for M11 `web.performance` and `storage.filesystem`
//! bindings in `rustic-bindings`:
//! - `Performance`, `PerformanceEntry`, `PerformanceMark`, `PerformanceMeasure`,
//!   `PerformanceNavigationTiming`, `PerformanceResourceTiming`
//! - `PerformanceObserver` and `ReportingObserver`
//! - OPFS (`navigator.storage.getDirectory()`, directory/file handles,
//!   `FileSystemWritableFileStream`, `FileSystemSyncAccessHandle`)
//! - Storage Buckets (`navigator.storageBuckets`)
//! - Activation-gated file pickers (`showOpenFilePicker`, `showSaveFilePicker`,
//!   `showDirectoryPicker`)
//! - Negative tests: invalid mark/measure names, path traversal, lock conflict,
//!   atomic quota overflow rollback, and missing user activation.

use std::cell::{Ref, RefCell, RefMut};
use std::rc::Rc;

use rustic_bindings::dom_exception;
use rustic_bindings::page::{
    self, InputEvent, Modifiers, PageTree, ResourceTimingInit, deliver_input, queue_report,
    record_resource_timing, set_opfs_limits,
};
use rustic_dom::{Document, DocumentLimits};
use rustic_js::runtime::{Agent, Value};
use rustic_storage::opfs::OpfsLimits;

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

fn new_page() -> (Agent, Rc<TestTree>) {
    let tree = TestTree::new();
    let mut agent = Agent::with_heap_limit(32 * 1024 * 1024).expect("agent");
    dom_exception::install(&mut agent).expect("dom_exception");
    let tree_dyn: Rc<dyn PageTree> = tree.clone();
    page::install(&mut agent, tree_dyn).expect("page::install");
    (agent, tree)
}

fn eval_val(agent: &mut Agent, source: &str) -> Value {
    let val = agent.evaluate(source).expect("script must not throw");
    let _ = agent.run_jobs();
    val
}

fn eval_bool(agent: &mut Agent, source: &str) -> bool {
    let val = eval_val(agent, source);
    assert!(
        val == Value::TRUE || val == Value::FALSE,
        "expected boolean, got {val:?}"
    );
    val == Value::TRUE
}

fn eval_str(agent: &mut Agent, source: &str) -> String {
    let sid = eval_val(agent, source)
        .as_string()
        .expect("expected string");
    agent.heap.string(sid).to_text()
}

#[test]
fn performance_marks_measures_navigation_and_resource_timing() {
    let (mut agent, _) = new_page();

    // Seeded navigation timing & HR-TIME basics.
    assert!(eval_bool(
        &mut agent,
        r#"(() => {
            const t0 = performance.now();
            const t1 = performance.now();
            const navs = performance.getEntriesByType('navigation');
            return performance.timeOrigin > 0 &&
                t0 >= 0 && t1 >= t0 &&
                navs.length === 1 &&
                navs[0].type === 'navigate' &&
                navs[0].redirectCount === 0 &&
                navs[0].domInteractive > 0 &&
                navs[0].domContentLoadedEventEnd >= navs[0].domContentLoadedEventStart &&
                navs[0].loadEventEnd >= navs[0].loadEventStart &&
                navs[0].duration > 0 &&
                typeof performance.toJSON().timeOrigin === 'number';
        })()"#,
    ));

    // User Timing marks, measures, detail, filtering, and clearing.
    assert!(eval_bool(
        &mut agent,
        r#"(() => {
            const m1 = performance.mark('start', { startTime: 10, detail: { phase: 1 } });
            const m2 = performance.mark('end', { startTime: 35 });
            const meas = performance.measure('work', 'start', 'end');
            const meas2 = performance.measure('custom', { start: 5, duration: 20, detail: 'ok' });

            const ok =
                m1 instanceof PerformanceMark &&
                m1 instanceof PerformanceEntry &&
                m1.entryType === 'mark' &&
                m1.startTime === 10 &&
                m1.duration === 0 &&
                m1.detail.phase === 1 &&
                meas instanceof PerformanceMeasure &&
                meas.startTime === 10 &&
                meas.duration === 25 &&
                meas2.startTime === 5 &&
                meas2.duration === 20 &&
                meas2.detail === 'ok' &&
                performance.getEntriesByName('work', 'measure').length === 1 &&
                performance.getEntriesByType('mark').length === 2;

            performance.clearMarks('start');
            const afterClearOne = performance.getEntriesByType('mark').length === 1;
            performance.clearMarks();
            performance.clearMeasures();
            const afterClearAll =
                performance.getEntriesByType('mark').length === 0 &&
                performance.getEntriesByType('measure').length === 0;
            return ok && afterClearOne && afterClearAll;
        })()"#,
    ));

    // Resource timing host helper + buffer size cap + clearResourceTimings.
    eval_val(&mut agent, "performance.setResourceTimingBufferSize(2);");
    for i in 0..3 {
        record_resource_timing(
            &mut agent,
            ResourceTimingInit {
                name: format!("https://cdn.example/asset-{i}.js"),
                initiator_type: "script".into(),
                next_hop_protocol: "h2".into(),
                fetch_start: 1.0 + f64::from(i),
                response_start: 2.0 + f64::from(i),
                response_end: 4.0 + f64::from(i),
                transfer_size: 1200,
                encoded_body_size: 1000,
                decoded_body_size: 2400,
            },
        )
        .expect("record resource timing");
    }

    assert!(eval_bool(
        &mut agent,
        r#"(() => {
            const res = performance.getEntriesByType('resource');
            const ok =
                res.length === 2 &&
                res[0].name === 'https://cdn.example/asset-0.js' &&
                res[0].initiatorType === 'script' &&
                res[0].nextHopProtocol === 'h2' &&
                res[0].transferSize === 1200 &&
                res[0].duration === 3;
            performance.clearResourceTimings();
            return ok && performance.getEntriesByType('resource').length === 0;
        })()"#,
    ));
}

#[test]
fn performance_negative_mark_and_measure_errors() {
    let (mut agent, _) = new_page();

    let result = eval_str(
        &mut agent,
        r#"
        const errors = [];
        try { performance.mark(''); } catch (e) { errors.push(e.name); }
        try { performance.mark('neg', { startTime: -5 }); } catch (e) { errors.push(e.name); }
        try { performance.measure('m', 'nonexistent-mark'); } catch (e) { errors.push(e.name); }
        try { performance.measure('m', { start: 1, duration: 2, end: 3 }); } catch (e) { errors.push(e.name); }
        try { performance.measure('m', { duration: 10 }); } catch (e) { errors.push(e.name); }
        errors.join(',')
        "#,
    );
    assert_eq!(
        result,
        "SyntaxError,TypeError,SyntaxError,TypeError,TypeError"
    );
}

#[test]
fn performance_observer_and_reporting_observer() {
    let (mut agent, _) = new_page();

    // PerformanceObserver: supportedEntryTypes, live observation, buffered, takeRecords, disconnect.
    eval_val(
        &mut agent,
        r#"
        globalThis.observed = [];
        globalThis.bufferedNav = [];

        const live = new PerformanceObserver((list) => {
            for (const e of list.getEntries()) {
                globalThis.observed.push(e.entryType + ':' + e.name);
            }
        });
        live.observe({ entryTypes: ['mark', 'measure'] });
        performance.mark('a', { startTime: 1 });
        performance.measure('b', 'a');

        const bufObs = new PerformanceObserver((list) => {
            for (const e of list.getEntriesByType('navigation')) {
                globalThis.bufferedNav.push(e.type);
            }
        });
        bufObs.observe({ type: 'navigation', buffered: true });

        // Invalid observe options throw TypeError.
        globalThis.invalidObserve = false;
        try {
            live.observe({ type: 'mark', entryTypes: ['mark'] });
        } catch (e) {
            globalThis.invalidObserve = e.name === 'TypeError';
        }
        "#,
    );

    assert!(eval_bool(
        &mut agent,
        r#"
        Object.isFrozen(PerformanceObserver.supportedEntryTypes) &&
        PerformanceObserver.supportedEntryTypes.includes('mark') &&
        globalThis.observed.join(',') === 'mark:a,measure:b' &&
        globalThis.bufferedNav.join(',') === 'navigate' &&
        globalThis.invalidObserve
        "#,
    ));

    // ReportingObserver: live delivery, type filter, and buffered delivery.
    eval_val(
        &mut agent,
        r#"
        globalThis.reports = [];
        globalThis.ro = new ReportingObserver((list) => {
            for (const r of list) {
                globalThis.reports.push(r.type + ':' + r.url + ':' + r.body.message);
            }
        }, { types: ['deprecation', 'csp-violation'] });
        globalThis.ro.observe();
        "#,
    );

    queue_report(
        &mut agent,
        "deprecation",
        "https://app.example/main.js",
        "old API deprecated",
    )
    .expect("queue deprecation report");
    queue_report(
        &mut agent,
        "intervention",
        "https://app.example/main.js",
        "filtered out",
    )
    .expect("queue intervention report");
    queue_report(
        &mut agent,
        "csp-violation",
        "https://app.example/",
        "blocked inline script",
    )
    .expect("queue csp report");
    let _ = agent.run_jobs();

    assert_eq!(
        eval_str(&mut agent, "globalThis.reports.join('|')"),
        "deprecation:https://app.example/main.js:old API deprecated|csp-violation:https://app.example/:blocked inline script"
    );

    // Buffered ReportingObserver receives previously queued reports on observe().
    eval_val(
        &mut agent,
        r#"
        globalThis.bufferedReports = [];
        const bro = new ReportingObserver((list) => {
            for (const r of list) globalThis.bufferedReports.push(r.type);
        }, { types: ['intervention'], buffered: true });
        bro.observe();
        "#,
    );
    assert_eq!(
        eval_str(&mut agent, "globalThis.bufferedReports.join(',')"),
        "intervention"
    );
}

#[test]
fn opfs_directory_writable_sync_handle_and_storage_buckets() {
    let (mut agent, _) = new_page();

    eval_val(
        &mut agent,
        r#"
        globalThis.opfsResult = 'pending';
        (async () => {
            const root = await navigator.storage.getDirectory();
            const sub = await root.getDirectoryHandle('data', { create: true });
            const f = await sub.getFileHandle('hello.txt', { create: true });
            const f2 = await sub.getFileHandle('hello.txt');
            const same = await f.isSameEntry(f2);
            const rel = await root.resolve(f);

            // Writable stream: write, seek, write, close, then read back via getFile().
            const w = await f.createWritable();
            await w.write('hello world');
            await w.seek(6);
            await w.write('rustic');
            await w.close();
            const fileObj = await f.getFile();
            const text1 = await fileObj.text();

            // Abort preserves previous contents.
            const wAbort = await f.createWritable({ keepExistingData: true });
            await wAbort.truncate(2);
            await wAbort.abort();
            const textAfterAbort = await (await f.getFile()).text();

            // Directory keys() async iteration.
            const keys = [];
            for await (const k of sub.keys()) {
                keys.push(k);
            }

            // SyncAccessHandle: read/write/truncate/getSize/flush/close + exclusive lock.
            const sync = await f.createSyncAccessHandle();
            let lockError = '';
            try {
                await f.createSyncAccessHandle();
            } catch (e) {
                lockError = e.name;
            }
            const enc = new TextEncoder().encode('OPFS!');
            sync.truncate(0);
            const written = sync.write(enc, { at: 0 });
            const size = sync.getSize();
            const readBuf = new Uint8Array(5);
            const readN = sync.read(readBuf, { at: 0 });
            const decoded = new TextDecoder().decode(readBuf);
            sync.flush();
            sync.close();

            // Storage Buckets: open, metadata, isolated directory, keys, delete.
            const bucket = await navigator.storageBuckets.open('offline-cache', {
                persisted: true,
                durability: 'strict',
                quota: 1024,
            });
            const bDir = await bucket.getDirectory();
            const bFile = await bDir.getFileHandle('k.txt', { create: true });
            const bw = await bFile.createWritable();
            await bw.write('12345');
            await bw.close();
            const est = await bucket.estimate();
            const persisted = await bucket.persisted();
            const durability = await bucket.durability();
            const bucketKeysBefore = await navigator.storageBuckets.keys();
            await navigator.storageBuckets.delete('offline-cache');
            const bucketKeysAfter = await navigator.storageBuckets.keys();

            globalThis.opfsResult = JSON.stringify({
                kind: root.kind,
                same,
                rel,
                text1,
                textAfterAbort,
                keys,
                lockError,
                written,
                size,
                readN,
                decoded,
                bucketName: bucket.name,
                estUsage: est.usage,
                estQuota: est.quota,
                persisted,
                durability,
                bucketKeysBefore,
                bucketKeysAfter,
            });
        })().catch((e) => {
            globalThis.opfsResult = 'ERROR:' + e.name + ':' + e.message;
        });
        "#,
    );

    let json = eval_str(&mut agent, "globalThis.opfsResult");
    assert_eq!(
        json,
        r#"{"kind":"directory","same":true,"rel":["data","hello.txt"],"text1":"hello rustic","textAfterAbort":"hello rustic","keys":["hello.txt"],"lockError":"NoModificationAllowedError","written":5,"size":5,"readN":5,"decoded":"OPFS!","bucketName":"offline-cache","estUsage":5,"estQuota":1024,"persisted":true,"durability":"strict","bucketKeysBefore":["offline-cache"],"bucketKeysAfter":[]}"#
    );
}

#[test]
fn opfs_path_traversal_and_quota_atomicity_negative_tests() {
    let (mut agent, _) = new_page();
    set_opfs_limits(
        &mut agent,
        OpfsLimits {
            max_bytes_per_file: 16,
            max_bytes_per_origin: 16,
            ..OpfsLimits::default()
        },
    )
    .expect("set_opfs_limits");

    eval_val(
        &mut agent,
        r#"
        globalThis.negResult = 'pending';
        (async () => {
            const root = await navigator.storage.getDirectory();
            const badErrors = [];
            for (const bad of ['', '.', '..', '../escape', 'dir/file', 'a\\b']) {
                try {
                    await root.getFileHandle(bad, { create: true });
                } catch (e) {
                    badErrors.push(e.name);
                }
            }

            // Write 8 bytes successfully.
            const f = await root.getFileHandle('safe.bin', { create: true });
            const w1 = await f.createWritable();
            await w1.write('ORIGINAL');
            await w1.close();

            // Attempt to exceed 16-byte quota via writable stream; original must survive.
            let quotaErr = '';
            const w2 = await f.createWritable();
            try {
                await w2.write('0123456789ABCDEF0123');
                await w2.close();
            } catch (e) {
                quotaErr = e.name;
                try { await w2.abort(); } catch (_) {}
            }
            const preserved = await (await f.getFile()).text();

            globalThis.negResult = JSON.stringify({
                badErrors,
                quotaErr,
                preserved,
            });
        })().catch((e) => {
            globalThis.negResult = 'ERROR:' + e.name + ':' + e.message;
        });
        "#,
    );

    let json = eval_str(&mut agent, "globalThis.negResult");
    assert_eq!(
        json,
        r#"{"badErrors":["TypeError","TypeError","TypeError","TypeError","TypeError","TypeError"],"quotaErr":"QuotaExceededError","preserved":"ORIGINAL"}"#
    );
}

#[test]
fn file_pickers_require_transient_user_activation() {
    let (mut agent, tree) = new_page();

    // Without user activation, all three pickers reject with SecurityError.
    eval_val(
        &mut agent,
        r#"
        globalThis.pickerNoAct = [];
        (async () => {
            for (const fn of [showOpenFilePicker, showSaveFilePicker, showDirectoryPicker]) {
                try {
                    await fn();
                } catch (e) {
                    globalThis.pickerNoAct.push(e.name);
                }
            }
        })();
        "#,
    );
    assert_eq!(
        eval_str(&mut agent, "globalThis.pickerNoAct.join(',')"),
        "SecurityError,SecurityError,SecurityError"
    );

    // Deliver a trusted click to grant transient activation; without a host
    // picker callback, showOpenFilePicker consumes activation and rejects with AbortError.
    let target = tree.read().expect("doc").root();
    deliver_input(
        &mut agent,
        target,
        &InputEvent::Click {
            client_x: 10,
            client_y: 10,
            modifiers: Modifiers::default(),
        },
    )
    .expect("deliver click");

    eval_val(
        &mut agent,
        r#"
        globalThis.pickerWithAct = [];
        (async () => {
            try {
                await showOpenFilePicker();
            } catch (e) {
                globalThis.pickerWithAct.push(e.name);
            }
            // Activation was consumed by the first call, so a second call fails with SecurityError.
            try {
                await showSaveFilePicker();
            } catch (e) {
                globalThis.pickerWithAct.push(e.name);
            }
        })();
        "#,
    );
    assert_eq!(
        eval_str(&mut agent, "globalThis.pickerWithAct.join(',')"),
        "AbortError,SecurityError"
    );
}
