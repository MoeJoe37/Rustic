//! Contract and negative tests for Rustic's versioned embedding contract
//! (`release.embedding`) and `rustic-base` HTML/URL diagnostic routing (`TD-15`).

use std::thread;
use std::time::Duration;

use rustic_base::{CancellationToken, ManualClock, RedactionPolicy, Severity};
use rustic_engine::{
    DocumentTurn, EMBEDDING_API_VERSION, EVENT_LOOP_ORDER, EmbeddedDocument, Embedder,
    EmbedderConfig, EmbedderError, EmbeddingCapabilities, EmbeddingContractVersion, EventPhase,
    TaskLimits,
};

/// Compile-time assertion that `CancellationToken` is `Send + Sync` so hosts
/// can cancel engine work from watchdog/UI threads.
#[test]
fn cancellation_token_is_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<CancellationToken>();
}

#[test]
fn version_negotiation_accepts_compatible_and_rejects_mismatch() {
    let current = EmbeddingContractVersion::CURRENT;
    assert_eq!(current.major, EMBEDDING_API_VERSION);
    assert_eq!(EmbedderConfig::negotiate_version(current), Ok(current));

    // Higher major version is rejected.
    let future_major = EmbeddingContractVersion::new(EMBEDDING_API_VERSION + 1, 0);
    assert_eq!(
        EmbedderConfig::negotiate_version(future_major),
        Err(EmbedderError::UnsupportedVersion {
            requested: future_major,
            supported: current,
        })
    );

    // Higher minor version within same major is rejected.
    let future_minor = EmbeddingContractVersion::new(EMBEDDING_API_VERSION, current.minor + 1);
    assert_eq!(
        EmbedderConfig::negotiate_version(future_minor),
        Err(EmbedderError::UnsupportedVersion {
            requested: future_minor,
            supported: current,
        })
    );

    // Zero major version is rejected.
    let zero_major = EmbeddingContractVersion::new(0, 0);
    assert!(matches!(
        Embedder::new(EmbedderConfig {
            contract_version: zero_major,
            ..EmbedderConfig::default()
        }),
        Err(EmbedderError::UnsupportedVersion { .. })
    ));
}

#[test]
fn capability_query_reports_engine_support_and_validates_config() {
    let supported = EmbeddingCapabilities::engine_supported();
    assert!(supported.scripting);
    assert!(supported.isolated_workers);
    assert!(supported.canvas_2d);
    assert!(supported.indexed_db);
    assert!(supported.service_workers);
    assert!(supported.wasm);
    assert!(supported.cooperative_cancellation);
    assert!(supported.structured_diagnostics);

    let embedder = Embedder::new(EmbedderConfig {
        required_capabilities: supported,
        ..EmbedderConfig::default()
    })
    .expect("engine supports all declared capabilities");
    assert_eq!(embedder.capabilities(), supported);

    // Negative: requesting a capability not enabled in a restricted set fails.
    let minimal = EmbeddingCapabilities::minimal();
    assert_eq!(minimal.first_unsupported(&supported), Some("scripting"));
    assert!(!minimal.supports(&supported));

    // Negative: zero max_documents is rejected.
    assert_eq!(
        Embedder::new(EmbedderConfig {
            max_documents: 0,
            ..EmbedderConfig::default()
        })
        .err(),
        Some(EmbedderError::InvalidState(
            "max_documents must be at least 1"
        ))
    );
}

#[test]
fn cross_thread_cancellation_stops_document_work() {
    let mut embedder = Embedder::new(EmbedderConfig::default()).unwrap();
    let mut doc = embedder
        .load_html(b"<!doctype html><p>cancel me</p>")
        .unwrap();
    let token = doc.cancellation();

    let handle = thread::spawn(move || {
        token.cancel();
    });
    handle.join().unwrap();

    assert_eq!(doc.queue_script("1 + 1"), Err(EmbedderError::Cancelled));
    assert_eq!(doc.run_next_turn(), Err(EmbedderError::Cancelled));
    assert_eq!(
        doc.offer_rendering_opportunity(),
        Err(EmbedderError::Cancelled)
    );
}

#[test]
fn budget_exceeded_for_documents_and_script_steps() {
    // Document slot budget.
    let mut embedder = Embedder::new(EmbedderConfig {
        max_documents: 1,
        ..EmbedderConfig::default()
    })
    .unwrap();
    let _first = embedder.load_html(b"<!doctype html><p>one</p>").unwrap();
    assert!(matches!(
        embedder.load_html(b"<!doctype html><p>two</p>"),
        Err(EmbedderError::BudgetExceeded(_))
    ));

    // Script step budget on an infinite loop.
    let mut tight = Embedder::new(EmbedderConfig {
        task_limits: TaskLimits {
            steps_per_turn: 200,
            ..TaskLimits::default()
        },
        ..EmbedderConfig::default()
    })
    .unwrap();
    let mut doc = tight.load_html(b"<!doctype html><p>loop</p>").unwrap();
    doc.queue_script("while (true) {}").unwrap();
    assert!(matches!(
        doc.run_next_turn(),
        Err(EmbedderError::BudgetExceeded(_))
    ));
}

#[test]
fn post_shutdown_calls_return_shutdown_error_and_are_idempotent() {
    let mut embedder = Embedder::new(EmbedderConfig::default()).unwrap();
    let mut doc = embedder.load_html(b"<!doctype html><p>live</p>").unwrap();
    let doc_token = doc.cancellation();
    assert!(!doc_token.is_cancelled());

    // Shutting down the document drains state and rejects subsequent calls.
    doc.shutdown();
    doc.shutdown(); // idempotent
    assert!(doc.is_shutdown());
    assert!(doc_token.is_cancelled());
    assert_eq!(doc.queue_script("1"), Err(EmbedderError::Shutdown));
    assert_eq!(doc.run_next_turn(), Err(EmbedderError::Shutdown));
    assert_eq!(doc.document().err(), Some(EmbedderError::Shutdown));

    // Shutting down the embedder cancels remaining live documents and rejects new loads.
    let mut doc2 = embedder.load_html(b"<!doctype html><p>second</p>").unwrap();
    let doc2_token = doc2.cancellation();
    embedder.shutdown();
    embedder.shutdown(); // idempotent
    assert!(embedder.is_shutdown());
    assert!(doc2_token.is_cancelled());
    assert_eq!(
        embedder.load_html(b"<!doctype html>").err(),
        Some(EmbedderError::Shutdown)
    );
    assert_eq!(
        embedder.parse_url("https://example.test/", None).err(),
        Some(EmbedderError::Shutdown)
    );
    assert_eq!(doc2.queue_script("2"), Err(EmbedderError::Cancelled));
    doc2.shutdown();
}

#[test]
fn deterministic_event_ordering_parse_microtask_timer_raf_render() {
    assert_eq!(
        EVENT_LOOP_ORDER,
        [
            EventPhase::Parse,
            EventPhase::MicrotaskCheckpoint,
            EventPhase::Timers,
            EventPhase::AnimationFrame,
            EventPhase::Render,
        ]
    );

    let mut embedder = Embedder::new(EmbedderConfig::default()).unwrap();
    let html = br#"<!doctype html>
<script>
  console.log("parse");
  Promise.resolve().then(() => console.log("microtask"));
  setTimeout(() => console.log("timer"), 10);
  requestAnimationFrame(() => console.log("raf"));
</script>"#;

    let mut doc = embedder
        .load_html_with_clock(html, ManualClock::default())
        .unwrap();

    // Inline script + its microtask checkpoint ran during parse.
    // Timer is not yet due at t=0.
    assert_eq!(doc.run_next_turn().unwrap(), None);

    // Advance clock so timer runs next.
    doc.clock()
        .unwrap()
        .advance(Duration::from_millis(10))
        .unwrap();
    assert!(doc.run_next_turn().unwrap().is_some());

    // Offer rendering opportunity: rAF callback executes before host render.
    doc.offer_rendering_opportunity().unwrap();
    let mut order_seen_at_render = Vec::new();
    let turn = doc
        .run_next_with_render(|dom| {
            order_seen_at_render.push(dom.node_count());
            "frame-ok"
        })
        .unwrap();
    assert!(matches!(
        turn,
        Some(DocumentTurn::Rendered {
            output: "frame-ok",
            ..
        })
    ));

    let console = doc.take_console_messages().unwrap();
    let entries: Vec<&str> = console.messages.iter().map(|m| m.text.as_str()).collect();
    assert_eq!(entries, vec!["parse", "microtask", "timer", "raf"]);
}

#[test]
fn multi_document_isolation_keeps_js_globals_and_dom_separate() {
    let mut embedder = Embedder::new(EmbedderConfig::default()).unwrap();
    let mut doc_a: EmbeddedDocument = embedder
        .load_html(b"<!doctype html><script>globalThis.secret = 'A';</script>")
        .unwrap();
    let mut doc_b: EmbeddedDocument = embedder
        .load_html(b"<!doctype html><script>console.log(typeof globalThis.secret);</script>")
        .unwrap();

    doc_a
        .queue_script("console.log(globalThis.secret);")
        .unwrap();
    doc_a.pump_until_idle(4).unwrap();
    doc_b.pump_until_idle(4).unwrap();

    let log_a: Vec<String> = doc_a
        .take_console_messages()
        .unwrap()
        .messages
        .into_iter()
        .map(|m| m.text)
        .collect();
    let log_b: Vec<String> = doc_b
        .take_console_messages()
        .unwrap()
        .messages
        .into_iter()
        .map(|m| m.text)
        .collect();

    assert_eq!(log_a, vec!["A"]);
    assert_eq!(log_b, vec!["undefined"]);
}

#[test]
fn structured_diagnostics_capture_html_and_url_through_rustic_base() {
    let mut embedder = Embedder::new(EmbedderConfig::default()).unwrap();

    // URL recoverable warning + fatal URL error.
    let parsed_url = embedder
        .parse_url("https://example.test\\warn", None)
        .unwrap();
    assert_eq!(parsed_url.serialize(), "https://example.test/warn");
    assert!(
        embedder
            .parse_url("https://example.test:99999/", None)
            .is_err()
    );

    // HTML recoverable tokenizer + tree warnings.
    let _doc = embedder.load_html(b"<p id='x' id='y'>hello").unwrap();

    let log = embedder.diagnostics();
    assert_eq!(log.max_severity(), Some(Severity::Error));
    assert!(
        log.entries()
            .iter()
            .any(|d| d.code().as_str() == "url.invalid-reverse-solidus")
    );
    assert!(
        log.entries()
            .iter()
            .any(|d| d.code().as_str() == "url.parse.invalid-port")
    );
    assert!(
        log.entries()
            .iter()
            .any(|d| d.code().as_str() == "html.duplicate-attribute")
    );
    assert!(
        log.entries()
            .iter()
            .any(|d| d.code().as_str() == "html.tree.missing-doctype")
    );

    let rendered = log.render(RedactionPolicy::Redact, 8192).unwrap();
    assert!(rendered.contains("warning[url.invalid-reverse-solidus]"));
    assert!(rendered.contains("error[url.parse.invalid-port]"));
    assert!(rendered.contains("warning[html.duplicate-attribute]"));
    assert!(rendered.contains("warning[html.tree.missing-doctype]"));
}
