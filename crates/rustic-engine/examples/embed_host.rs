//! Second distinct embedder host exercising Rustic's versioned embedding
//! contract (`release.embedding`, in addition to `rustic-cli` as Host #1).
//!
//! Demonstrates:
//! - Contract version negotiation and capability queries
//! - Loading an HTML document with inline scripts and a custom `ManualClock`
//! - Structured `rustic-base` diagnostic capture (HTML + URL) with redaction
//! - Deterministic event ordering (parse -> microtask -> timers -> rAF -> render)
//! - Cross-thread cooperative cancellation via `CancellationToken`
//! - Clean idempotent shutdown draining pending work without leaks

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use rustic_base::{ManualClock, RedactionPolicy};
use rustic_engine::{
    DocumentTurn, EMBEDDING_API_VERSION, Embedder, EmbedderConfig, EmbedderError,
    EmbeddingCapabilities, EmbeddingContractVersion,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // 1. Negotiate contract version and required capabilities.
    let mut config = EmbedderConfig {
        contract_version: EmbeddingContractVersion::new(EMBEDDING_API_VERSION, 0),
        max_documents: 4,
        ..EmbedderConfig::default()
    };
    config.required_capabilities = EmbeddingCapabilities {
        scripting: true,
        cooperative_cancellation: true,
        structured_diagnostics: true,
        ..EmbeddingCapabilities::minimal()
    };

    let mut embedder = Embedder::new(config)?;
    println!(
        "Rustic embed_host negotiated contract v{}",
        embedder.contract_version()
    );

    // 2. Parse a URL with a recoverable validation warning routed to rustic-base.
    let page_url = embedder.parse_url("https://example.test\\app", None)?;
    println!("Resolved document URL: {}", page_url.serialize());

    // 3. Load an HTML document with a recoverable duplicate attribute and scripts
    //    exercising parse -> microtask -> timer -> rAF -> render ordering.
    let html = br#"<!doctype html>
<html>
  <body data-host="a" data-host="b">
    <p id="status">init</p>
    <script>
      console.log("1:parse-inline");
      Promise.resolve().then(() => console.log("2:microtask"));
      setTimeout(() => console.log("3:timer"), 50);
      requestAnimationFrame(() => console.log("4:raf"));
    </script>
  </body>
</html>"#;

    let mut doc = embedder.load_html_with_clock(html, ManualClock::default())?;

    // Advance the custom clock so the 50ms timer becomes due and pump turns.
    doc.clock()?.advance(Duration::from_millis(50))?;
    let turns = doc.pump_until_idle(16)?;
    println!("Pumped {turns} script/timer turns");

    // Offer a rendering opportunity: rAF runs before host render callback.
    doc.offer_rendering_opportunity()?;
    let mut rendered_nodes = 0usize;
    if let Some(DocumentTurn::Rendered { output, .. }) =
        doc.run_next_with_render(|dom| dom.node_count())?
    {
        rendered_nodes = output;
    }
    println!("Rendered DOM snapshot with {rendered_nodes} nodes");

    let console = doc.take_console_messages()?;
    for msg in &console.messages {
        println!("console: {}", msg.text);
    }

    // 4. Inspect structured diagnostics (redacted by default).
    let diag_report = embedder
        .diagnostics()
        .render(RedactionPolicy::Redact, 8192)?;
    println!(
        "Captured {} structured diagnostics:",
        embedder.diagnostics().len()
    );
    print!("{diag_report}");

    // 5. Exercise cross-thread cooperative cancellation on a second document.
    let mut watched_doc = embedder.load_html(b"<!doctype html><p>watched</p>")?;
    let token = watched_doc.cancellation();
    let cancelled_flag = Arc::new(AtomicBool::new(false));
    let flag_clone = Arc::clone(&cancelled_flag);
    let watchdog = thread::spawn(move || {
        token.cancel();
        flag_clone.store(true, Ordering::Release);
    });
    watchdog.join().expect("watchdog thread joined");
    assert!(cancelled_flag.load(Ordering::Acquire));
    assert_eq!(
        watched_doc.queue_script("1 + 1"),
        Err(EmbedderError::Cancelled)
    );
    println!("Cross-thread cooperative cancellation verified.");

    // 6. Clean idempotent shutdown.
    doc.shutdown();
    watched_doc.shutdown();
    embedder.shutdown();
    assert_eq!(
        embedder.load_html(b"<!doctype html>").err(),
        Some(EmbedderError::Shutdown)
    );
    println!("Clean shutdown complete.");
    Ok(())
}
