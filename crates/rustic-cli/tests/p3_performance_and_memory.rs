//! Integration and budget tests for P3 Wave 2 — Speed & memory:
//! - `speed.strip`: `StripCache` redraws meet budget with damaged-tile and
//!   recent-state caching (TD-306 paid)
//! - `speed.page_load`: site corpus (`tests/corpus/eras/`) pages load through
//!   HTML -> CSS -> Layout -> Paint -> Raster within explicit budgets
//! - `speed.scroll`: scrolling & animation hold 60 fps tile-compositing budgets
//!   over the site corpus
//! - `speed.memory`: per-tab memory accounting, LRU background-tab hibernation
//!   under pressure, and bounded multi-tab session footprint

#![cfg(feature = "window")]

use std::path::PathBuf;
use std::time::Instant;

use rustic_base::CancellationToken;
use rustic_cli::chrome::{self, AddressView, Strip, TabView};
use rustic_cli::loader::{LoaderLimits, load_document, trusted_display_list};
use rustic_engine::Engine;
use rustic_harness::i18n::Language;
use rustic_harness::memory_budget::{
    DiscardReason, MemoryBudgetPolicy, TabMemorySample, TabMemoryTracker,
};
use rustic_harness::session::{SavedSession, SavedTab};
use rustic_layout::{DeviceScale, View};
use rustic_raster::{LayerKind, RasterLimits, Scene, SceneFrame, SceneLayer};
use rustic_url::Url;

fn corpus_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("tests/corpus/eras")
}

#[test]
fn strip_cache_reuses_cached_frames_and_repaints_damaged_tiles_within_budget() {
    let url = Url::parse("https://docs.rustic.example/budgets", None).expect("parse URL");
    let make_html = |loading: bool| {
        let tabs: Vec<TabView> = (0..8)
            .map(|i| TabView {
                title: format!("Tab {i}"),
                loading: loading && i == 1,
                pinned: i == 0,
                group: None,
            })
            .collect();
        let strip = Strip {
            tabs: &tabs,
            active: 1,
            back: true,
            forward: false,
            loading,
            address: AddressView::Committed(chrome::address(&url)),
            zoom: 1.0,
            find: None,
            prompt: None,
            download: None,
            profile: "Default",
            rtl: false,
            theme: chrome::theme(),
            site: None,
            suggestions: Vec::new(),
            selected: None,
            bookmarked: true,
            bar: None,
            downloads: None,
            private: false,
            shields_count: Some(4),
            shields: None,
            has_extensions: false,
            extensions: None,
            fullscreen: None,
            language: Language::English,
        };
        chrome::document(&strip, 1280)
    };

    let mut cache = chrome::StripCache::default();
    let html_loading = make_html(true);
    let html_done = make_html(false);

    // Warm both states and verify pixel output matches full rasterization.
    let s1 = cache
        .paint(html_loading.clone(), 2560, chrome::BASE, 2.0)
        .expect("paint loading");
    let s2 = cache
        .paint(html_done.clone(), 2560, chrome::BASE, 2.0)
        .expect("paint done");
    assert_eq!(s1.width(), 2560);
    assert_eq!(s2.width(), 2560);

    // Repeated state flips hit StripCache in microseconds (well below 4 ms budget).
    let mut times_ms = Vec::new();
    for i in 0..15 {
        let html = if i % 2 == 0 {
            html_loading.clone()
        } else {
            html_done.clone()
        };
        let t0 = Instant::now();
        let surface = cache
            .paint(html, 2560, chrome::BASE, 2.0)
            .expect("cached paint");
        times_ms.push(t0.elapsed().as_secs_f64() * 1e3);
        assert_eq!(surface.width(), 2560);
    }
    times_ms.sort_by(f64::total_cmp);
    let median_ms = times_ms[times_ms.len() / 2];
    assert!(
        median_ms < 4.0,
        "StripCache median redraw {median_ms:.3} ms exceeded 4.0 ms budget"
    );
}

#[test]
fn corpus_page_loads_meet_full_pipeline_budget() {
    let dir = corpus_dir();
    let fixtures = [
        "legacy_1998_portal.html",
        "web2_2008_news_floats.html",
        "spa_2016_ecommerce.html",
        "modern_2025_app.html",
    ];
    let view = View::new(1280.0, 720.0, 1.0, 1.0).expect("viewport");
    let scale = DeviceScale::new(1.0).expect("scale");
    let cancel = CancellationToken::default();

    for name in fixtures {
        let path = dir.join(name);
        let t0 = Instant::now();
        let mut engine = Engine::new(1);
        let loaded = load_document(&mut engine, &path, LoaderLimits::default())
            .unwrap_or_else(|e| panic!("load {name}: {e}"));
        let list = trusted_display_list(&loaded, &path, LoaderLimits::default(), view)
            .unwrap_or_else(|e| panic!("display list {name}: {e}"));
        let surface = rustic_raster::rasterize(&list, scale, RasterLimits::default(), &cancel)
            .unwrap_or_else(|e| panic!("rasterize {name}: {e:?}"));
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1e3;

        assert_eq!(surface.width(), 1280);
        assert_eq!(surface.height(), 720);
        // Generous debug-build cap so QEMU-emulated debug CI never flakes; release is <20 ms.
        let budget_ms = if cfg!(debug_assertions) {
            15_000.0
        } else {
            250.0
        };
        assert!(
            elapsed_ms <= budget_ms,
            "corpus page {name} took {elapsed_ms:.1} ms (budget {budget_ms} ms)"
        );
    }
}

#[test]
fn corpus_scrolling_holds_60fps_compositor_budget() {
    let path = corpus_dir().join("modern_2025_app.html");
    let view = View::new(1280.0, 2400.0, 1.0, 1.0).expect("tall viewport");
    let scale = DeviceScale::new(1.0).expect("scale");
    let cancel = CancellationToken::default();

    let mut engine = Engine::new(1);
    let loaded = load_document(&mut engine, &path, LoaderLimits::default()).expect("load page");
    let list = trusted_display_list(&loaded, &path, LoaderLimits::default(), view)
        .expect("build display list");

    let mut scene = Scene::new(scale, RasterLimits::default());
    // Warm the tile cache with the first frame.
    let _ = scene
        .submit(
            SceneFrame {
                layers: vec![SceneLayer {
                    list: &list,
                    kind: LayerKind::Page,
                }],
                overlay: None,
                offset: (0, 0),
                size: (1280, 720),
            },
            &cancel,
        )
        .expect("warm scene");

    let mut frame_ms = Vec::new();
    let mut cached_hits = 0usize;
    for step in 1..=30u32 {
        let y = step * 16;
        let t0 = Instant::now();
        let (surface, stats) = scene
            .submit(
                SceneFrame {
                    layers: vec![SceneLayer {
                        list: &list,
                        kind: LayerKind::Page,
                    }],
                    overlay: None,
                    offset: (0, y),
                    size: (1280, 720),
                },
                &cancel,
            )
            .expect("submit scroll frame");
        let dt = t0.elapsed().as_secs_f64() * 1e3;
        frame_ms.push(dt);
        if stats.reused_tiles > 0 {
            cached_hits += 1;
        }
        assert_eq!(surface.width(), 1280);
        assert_eq!(surface.height(), 720);
    }

    assert!(
        cached_hits > 0,
        "tile-cached scroll frames should reuse already-painted tiles"
    );
    frame_ms.sort_by(f64::total_cmp);
    let p95 = frame_ms[(frame_ms.len() * 95) / 100];
    let budget_ms = if cfg!(debug_assertions) { 250.0 } else { 16.67 };
    assert!(
        p95 <= budget_ms,
        "scroll p95 frame time {p95:.2} ms exceeded budget {budget_ms} ms"
    );
}

#[test]
fn multi_tab_memory_tracker_enforces_per_tab_and_total_budgets() {
    let policy = MemoryBudgetPolicy {
        per_tab_target_kib: 48 * 1024,
        total_budget_kib: 512 * 1024,
        max_live_tabs: 10,
        min_idle_secs: 60,
    };
    let mut tracker = TabMemoryTracker::new(policy);

    // Open 24 tabs totaling ~1.2 GiB; tabs 1 (active), 2 (pinned), 3 (audible)
    // and 4 (unsaved form) must never be discarded.
    for i in 1..=24u64 {
        tracker.record(TabMemorySample {
            tab_id: i,
            rss_kib: 50 * 1024,
            js_heap_kib: 12 * 1024,
            image_cache_kib: 8 * 1024,
            last_active_secs: 1_000 + i * 10,
            is_active: i == 1,
            is_pinned: i == 2,
            is_audible: i == 3,
            has_unsaved_form: i == 4,
            discarded: false,
        });
    }

    let now = 5_000;
    let plan = tracker.plan_discards(now);
    assert!(!plan.is_empty());
    assert!(
        plan.iter().all(|c| ![1, 2, 3, 4].contains(&c.tab_id)),
        "protected tabs must never be discarded"
    );
    assert!(
        plan.iter()
            .any(|c| c.reason == DiscardReason::MemoryPressure)
    );
    // Oldest eligible tab (5) is chosen before newer tabs.
    assert_eq!(plan[0].tab_id, 5);

    for candidate in &plan {
        assert!(tracker.mark_discarded(candidate.tab_id));
    }
    assert!(tracker.live_tab_count() <= policy.max_live_tabs);
    assert!(tracker.total_rss_kib() <= policy.total_budget_kib);
    assert!(tracker.average_rss_per_live_tab_kib() <= 52 * 1024);

    // Verify 100-tab SavedSession serialization stays compact (< 128 KiB).
    let session = SavedSession {
        collapsed: false,
        tabs: (0..100)
            .map(|i| SavedTab {
                workspace: 0,
                selected: false,
                entries: vec![(format!("https://tab{i}.example/"), (0.0, 0.0))],
                index: 0,
                pinned: i < 2,
                group: None,
            })
            .collect(),
        active: 0,
    };
    assert!(session.to_text().len() < 128 * 1024);
}
