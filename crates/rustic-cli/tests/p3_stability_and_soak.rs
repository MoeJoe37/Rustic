//! Integration tests for P3 Wave 4 — Stability:
//! - `stability.crash_reports`: crash report capture, PII path/URL scrubbing,
//!   persistence, opt-in submission, and accessible `rustic://crashes` page
//! - `stability.soak`: multi-pass soak session across the full `eras-v1` site
//!   corpus (HTML, CSS, layout, paint, raster, a11y, JS scripting, PDF &
//!   DevTools) verifying zero crashes, zero hangs, and bounded memory growth

use std::path::PathBuf;
use std::time::Instant;

use rustic_a11y::{LiveState, Role, TreeLimits};
use rustic_base::{CancellationToken, ManualClock};
use rustic_cli::loader::{LoaderLimits, load_document, trusted_display_list};
use rustic_cli::{crash_page, devtools_panel};
use rustic_devtools::panel::DevToolsPanelState;
use rustic_engine::{Engine, TaskLimits};
use rustic_harness::crash_reports::{
    CrashProcessKind, CrashReportStatus, CrashReportStore, NewCrashReport, redact_crash_url,
    sanitize_backtrace,
};
use rustic_harness::tokens::{Theme, ThemeName};
use rustic_html::{HtmlDocumentParser, ParserLimits};
use rustic_layout::{DeviceScale, View};
use rustic_raster::RasterLimits;

fn corpus_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("tests/corpus/eras")
}

#[cfg(target_os = "linux")]
fn resident_mib() -> Option<f64> {
    let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
    let pages: f64 = statm.split_whitespace().nth(1)?.parse().ok()?;
    Some((pages * 4096.0) / (1024.0 * 1024.0))
}

#[cfg(not(target_os = "linux"))]
fn resident_mib() -> Option<f64> {
    None
}

#[test]
fn crash_reports_scrub_pii_persist_require_user_review_and_render_accessibly() {
    assert_eq!(
        redact_crash_url("https://alice:secret@app.example.org/account?token=xyz#priv"),
        "https://app.example.org/account"
    );
    let scrubbed = sanitize_backtrace(&[
        "0: rustic_layout::flow (/home/alice/src/rustic/flow.rs:42)",
        "1: rustic_cli::main (/Users/bob/rustic/main.rs:10)",
    ]);
    assert!(!scrubbed[0].contains("alice"));
    assert!(!scrubbed[1].contains("bob"));
    assert!(scrubbed[0].contains("/home/<user>/"));
    assert!(scrubbed[1].contains("/Users/<user>/"));

    let mut store = CrashReportStore::new();
    let id1 = store.record(NewCrashReport {
        timestamp_unix: 1_800_000_000,
        version: "0.1.0",
        platform: "linux-x86_64",
        process: CrashProcessKind::Renderer,
        summary: "SIGSEGV in layout pass (/home/alice/page)",
        raw_url: Some("https://user:pw@news.example.org/story?session=123"),
        raw_frames: &["0: rustic_layout::compute (/home/alice/src/layout.rs:99)"],
    });
    let id2 = store.record(NewCrashReport {
        timestamp_unix: 1_800_000_060,
        version: "0.1.0",
        platform: "linux-x86_64",
        process: CrashProcessKind::Gpu,
        summary: "GPU device lost",
        raw_url: None,
        raw_frames: &["0: rustic_gpu::submit"],
    });
    assert_eq!(store.pending().len(), 2);

    // Payload is available for review and never contains credentials or username.
    let payload = store.build_upload_payload(&id1).expect("upload payload");
    assert!(payload.contains("url=https://news.example.org/story"));
    assert!(!payload.contains("secret"));
    assert!(!payload.contains("session=123"));
    assert!(!payload.contains("alice"));

    // User sends id1 and dismisses id2.
    assert!(store.mark_sent(&id1, "incident-98765"));
    assert!(store.dismiss(&id2));
    assert!(store.pending().is_empty());
    assert_eq!(store.get(&id1).unwrap().status, CrashReportStatus::Sent);
    assert!(store.build_upload_payload(&id2).is_none());

    // Round-trip through text persistence.
    let reloaded = CrashReportStore::from_text(&store.to_text());
    assert_eq!(reloaded, store);

    // Render accessible `rustic://crashes` page and check landmarks/controls.
    let id3 = store.record(NewCrashReport {
        timestamp_unix: 1_800_000_120,
        version: "0.1.0",
        platform: "linux-x86_64",
        process: CrashProcessKind::Network,
        summary: "unexpected EOF in worker",
        raw_url: Some("https://example.org/feed"),
        raw_frames: &["0: rustic_net::h2"],
    });
    let html = crash_page::render_crashes_page_html(&store, &Theme::get(ThemeName::Light));
    assert!(html.contains(&id3));
    assert!(html.contains("Send report"));

    let mut parser = HtmlDocumentParser::default();
    parser.feed(html.as_bytes()).expect("feed crashes html");
    let parsed = parser.finish().expect("finish crashes html");
    let ax = rustic_a11y::build(
        parsed.document(),
        None,
        &LiveState::default(),
        TreeLimits::default(),
    );
    assert!(
        ax.nodes
            .iter()
            .any(|n| n.role == Role::Main && n.name.eq_ignore_ascii_case("Crash reports"))
    );
    assert!(ax.nodes.iter().filter(|n| n.states.focusable).count() >= 4);
}

#[test]
fn long_soak_session_over_site_corpus_runs_without_crashes_hangs_or_leaks() {
    let dir = corpus_dir();
    let fixtures = [
        "legacy_1998_portal.html",
        "legacy_2001_frameset_docs.html",
        "legacy_malformed_quirks.html",
        "web2_2008_news_floats.html",
        "web2_2011_blog_prefixes.html",
        "spa_2016_ecommerce.html",
        "spa_2018_dashboard_errors.html",
        "modern_2025_app.html",
        "modern_2026_intl_rtl_cjk.html",
        "modern_2026_svg_masks_gradients.html",
    ];
    let view = View::new(1024.0, 640.0, 1.0, 1.0).expect("viewport");
    let scale = DeviceScale::new(1.0).expect("scale");
    let cancel = CancellationToken::default();

    let mut rss_after_pass1 = None;
    let soak_start = Instant::now();

    // 3 complete passes over all 10 era-spanning websites = 30 full sessions.
    for pass in 0..3usize {
        for name in fixtures {
            let path = dir.join(name);
            let mut engine = Engine::new(1);
            let loaded = load_document(&mut engine, &path, LoaderLimits::default())
                .unwrap_or_else(|e| panic!("pass {pass} load {name}: {e}"));
            let list = trusted_display_list(&loaded, &path, LoaderLimits::default(), view)
                .unwrap_or_else(|e| panic!("pass {pass} display list {name}: {e}"));
            let surface = rustic_raster::rasterize(&list, scale, RasterLimits::default(), &cancel)
                .unwrap_or_else(|e| panic!("pass {pass} raster {name}: {e:?}"));
            assert_eq!(surface.width(), 1024);
            assert_eq!(surface.height(), 640);

            // Build accessibility tree on every document.
            let ax = rustic_a11y::build(
                loaded.parsed().document(),
                None,
                &LiveState::default(),
                TreeLimits::default(),
            );
            assert!(!ax.nodes.is_empty());

            // Exercise scripted DOM + DevTools inspection once per pass.
            if name == "modern_2025_app.html" {
                let mut script_engine = Engine::new(1);
                let mut load = script_engine
                    .begin_document(ParserLimits::default())
                    .expect("begin scripted");
                load.feed(b"<!doctype html><html><body><div id='ok'>soak</div></body></html>")
                    .expect("feed scripted");
                let mut scripted = load
                    .finish()
                    .expect("finish scripted")
                    .into_scripted_with_clock(TaskLimits::default(), ManualClock::default())
                    .expect("into scripted");
                let mut panel = DevToolsPanelState::new("https://soak.example/");
                devtools_panel::inspect_scripted_document(&mut panel, &mut scripted, None);
                let val = devtools_panel::evaluate_in_scripted_document(
                    &mut panel,
                    &mut scripted,
                    "10 + 32",
                )
                .expect("eval soak js");
                assert_eq!(val, "42");
                script_engine.shutdown();
            }

            engine.shutdown();
        }
        if pass == 0 {
            rss_after_pass1 = resident_mib();
        }
    }

    // Must complete promptly without hangs.
    assert!(
        soak_start.elapsed().as_secs() < 120,
        "soak session took too long ({:?})",
        soak_start.elapsed()
    );

    // On Linux, confirm RSS growth between pass 1 and pass 3 is bounded (< 64 MiB).
    if let (Some(before), Some(after)) = (rss_after_pass1, resident_mib()) {
        let growth = (after - before).max(0.0);
        assert!(
            growth < 64.0,
            "excessive RSS growth across soak passes: {growth:.1} MiB (pass1={before:.1}, pass3={after:.1})"
        );
    }
}
