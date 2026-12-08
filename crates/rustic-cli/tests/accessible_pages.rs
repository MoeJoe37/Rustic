//! Integration tests for `access.pages`:
//! Every built-in browser page (`rustic://settings`, `rustic://history`,
//! `rustic://bookmarks`, `rustic://downloads`, `rustic://shields`, and Reader
//! mode) appears in the `rustic_a11y::AxTree` with a named `Main` landmark,
//! a `Heading`, and keyboard-focusable controls.

#![cfg(feature = "window")]

use rustic_a11y::{LiveState, Role, TreeLimits};
use rustic_cli::{bookmarks_page, downloads_page, history_page, reader, settings_page, tool_pages};
use rustic_harness::bookmarks::{BAR, Bookmarks};
use rustic_harness::downloads::{Downloads, Outcome};
use rustic_harness::history::History;
use rustic_harness::settings::Settings;
use rustic_harness::tokens::{Theme, ThemeName};
use rustic_html::HtmlDocumentParser;

fn build_ax_for_html(html: &str) -> rustic_a11y::AxTree {
    let mut parser = HtmlDocumentParser::default();
    parser.feed(html.as_bytes()).expect("feed html");
    let parsed = parser.finish().expect("finish html");
    rustic_a11y::build(
        parsed.document(),
        None,
        &LiveState::default(),
        TreeLimits::default(),
    )
}

fn assert_accessible_page(name: &str, html: &str, expected_landmark: &str, min_focusable: usize) {
    let tree = build_ax_for_html(html);
    let has_main = tree
        .nodes
        .iter()
        .any(|n| n.role == Role::Main && n.name.eq_ignore_ascii_case(expected_landmark));
    assert!(
        has_main,
        "{name}: expected named Role::Main landmark `{expected_landmark}` in accessibility tree"
    );
    let has_heading = tree.nodes.iter().any(|n| n.role == Role::Heading);
    assert!(
        has_heading,
        "{name}: expected Role::Heading in accessibility tree"
    );

    let focusable_count = tree.nodes.iter().filter(|n| n.states.focusable).count();
    assert!(
        focusable_count >= min_focusable,
        "{name}: expected at least {min_focusable} keyboard-focusable nodes, found {focusable_count}"
    );
}

#[test]
fn all_builtin_browser_pages_expose_accessibility_landmarks_and_keyboard_controls() {
    let theme = Theme::get(ThemeName::Light);

    // 1. Settings page
    let settings = Settings::new();
    let settings_state = settings_page::PageState::default();
    let settings_html =
        settings_page::document(&settings, &settings_state, 1024.0, 768.0, 0.0, &theme);
    assert_accessible_page("settings", &settings_html, "Settings", 2);

    // 2. History page
    let mut history = History::new();
    history.record(
        "https://rust-lang.org/",
        "Rust Programming Language",
        true,
        1_700_000_000,
    );
    let history_html = history_page::document(&history, 1024.0, 768.0, 0.0, 1_700_000_060, &theme);
    assert_accessible_page("history", &history_html, "History", 3);

    // 3. Bookmarks page
    let mut bookmarks = Bookmarks::new();
    bookmarks.add(BAR, "Rustic", "https://example.org", 1_700_000_000);
    let bm_state = bookmarks_page::PageState::default();
    let bm_html = bookmarks_page::document(&bookmarks, &bm_state, 1024.0, 768.0, 0.0, &theme);
    assert_accessible_page("bookmarks", &bm_html, "Bookmarks", 3);

    // 4. Downloads page
    let mut downloads = Downloads::new();
    downloads.add(
        "manual.pdf",
        "https://docs.example/manual.pdf",
        Outcome::Saved("/tmp/manual.pdf".to_owned()),
        1_700_000_000,
    );
    let dl_html = downloads_page::document(&downloads, 1024.0, 768.0, 0.0, &theme);
    assert_accessible_page("downloads", &dl_html, "Downloads", 2);

    // 5. Shields page
    let shields = tool_pages::ShieldsPage {
        available: true,
        blocked_total: 42,
        trusted: vec!["example.org".to_owned()],
    };
    let shields_html = tool_pages::shields_document(&shields, 1024.0, 768.0, 0.0, &theme);
    assert_accessible_page("shields", &shields_html, "Shields", 1);

    // 6. Reader mode
    let article = reader::extract(
        b"<!doctype html><html><head><title>Accessible Reading</title></head>\
          <body><article><h1>Accessible Reading</h1>\
          <p>Rustic formats long articles cleanly for screen readers and keyboard navigation.\
          This paragraph has enough words for reader extraction to recognize it as an article.</p>\
          <p>A second substantial paragraph ensures the reader extractor produces a full article\
          with headings and body text ready for assistive technology.</p>\
          </article></body></html>",
    )
    .expect("extract article");
    let reader_html = reader::reader_document(&article, 1024.0, 0.0, &theme);
    assert_accessible_page("reader", &reader_html, "Reader view", 1);
}
