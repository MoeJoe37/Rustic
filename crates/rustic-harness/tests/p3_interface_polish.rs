//! Integration tests for P3 Wave 1 — Interface polish:
//! - `ui.os_theme`: OS light/dark/high-contrast + WCAG-checked accent colour
//! - `ui.translations`: complete translation coverage for every page, tooltip,
//!   and setting label across all shipped languages (TD-305 paid)
//! - `ui.scrolling`: smooth scroll, kinetic deceleration, touchpad gestures & overscroll
//! - `ui.tabs`: drag reordering with pinned boundaries, overflow scroll, hover cards
//! - `ui.first_run`: Chromium/Firefox bookmark + CSV password import & search engine choice

use rustic_harness::bookmarks::Bookmarks;
use rustic_harness::first_run::{
    ExternalBrowser, FirstRunStep, FirstRunWizard, import_from_browser,
    parse_chromium_bookmarks_json,
};
use rustic_harness::i18n::{Language, PageId, Tooltip, page_label, setting_label, tooltip};
use rustic_harness::os_theme::{
    OsThemeAppearance, parse_freedesktop_portal, parse_macos_defaults, parse_windows_registry,
    resolve_theme,
};
use rustic_harness::passwords::PasswordVault;
use rustic_harness::scrolling::{
    KineticScroller, OverscrollBehavior, OverscrollSpring, SmoothScrollAnimator, TouchpadAction,
    TouchpadGestureRecognizer,
};
use rustic_harness::settings::{SCHEMA, Settings};
use rustic_harness::tab_strip::{TabDragState, TabHoverCard, TabOverflowController, TabSlot};
use rustic_harness::tokens::{Rgb, ThemeName};

#[test]
fn os_theme_follows_linux_macos_windows_and_preserves_wcag_contrast() {
    // Linux XDG portal dark + bright accent.
    let linux_pref = parse_freedesktop_portal(1, Some((0.95, 0.85, 0.2)), false, true);
    assert_eq!(linux_pref.appearance, OsThemeAppearance::Dark);
    assert!(linux_pref.prefers_reduced_motion);
    let linux_theme = resolve_theme(&linux_pref);
    assert_eq!(linux_theme.name(), ThemeName::Dark);
    assert!(
        linux_theme.violations().is_empty(),
        "OS accent theme must satisfy WCAG contrast"
    );

    // macOS light + blue accent.
    let mac_pref = parse_macos_defaults(None, Some(4), false, false);
    assert_eq!(mac_pref.appearance, OsThemeAppearance::Light);
    let mac_theme = resolve_theme(&mac_pref);
    assert_eq!(mac_theme.name(), ThemeName::Light);
    assert!(mac_theme.violations().is_empty());

    // Windows dark + DWM ABGR accent + High Contrast override.
    let win_dark = parse_windows_registry(0, Some(0xFF_CC_66_00), false, false);
    assert_eq!(win_dark.appearance, OsThemeAppearance::Dark);
    assert_eq!(
        win_dark.accent,
        Some(Rgb {
            r: 0x00,
            g: 0x66,
            b: 0xCC
        })
    );
    assert!(resolve_theme(&win_dark).violations().is_empty());

    let win_hc = parse_windows_registry(1, Some(0xFF_AA_AA_AA), true, false);
    assert_eq!(win_hc.appearance, OsThemeAppearance::HighContrast);
    assert!(resolve_theme(&win_hc).violations().is_empty());
}

#[test]
fn translations_cover_every_page_tooltip_and_settings_schema_key() {
    for lang in Language::ALL {
        for page in PageId::ALL {
            let label = page_label(lang, page);
            assert!(!label.is_empty(), "{lang:?} missing page {page:?}");
        }
        for tip in Tooltip::ALL {
            let text = tooltip(lang, tip);
            assert!(!text.is_empty(), "{lang:?} missing tooltip {tip:?}");
        }
        for def in SCHEMA {
            let translated = setting_label(lang, def.key);
            assert!(
                translated.is_some_and(|s| !s.is_empty()),
                "{lang:?} missing translation for setting `{}`",
                def.key
            );
        }
    }
    // Non-English languages genuinely translate core labels.
    assert_ne!(
        setting_label(Language::German, "appearance.theme"),
        setting_label(Language::English, "appearance.theme")
    );
    assert_ne!(
        page_label(Language::Arabic, PageId::DevTools),
        page_label(Language::English, PageId::DevTools)
    );
    assert_ne!(
        tooltip(Language::Hebrew, Tooltip::Back),
        tooltip(Language::English, Tooltip::Back)
    );
}

#[test]
fn smooth_kinetic_touchpad_and_overscroll_physics_behave_deterministically() {
    // Smooth scrolling eases toward target; reduced motion jumps immediately.
    let mut anim = SmoothScrollAnimator::new(0.0);
    anim.scroll_by(200.0, 1000.0, 200.0, false);
    assert!(anim.is_active());
    let mid = anim.step(100.0);
    assert!(mid > 100.0 && mid < 200.0, "ease-out midpoint was {mid}");
    assert_eq!(anim.step(150.0), 200.0);
    assert!(!anim.is_active());

    anim.scroll_by(300.0, 1000.0, 200.0, true);
    assert!(!anim.is_active());
    assert_eq!(anim.current, 500.0);

    // Kinetic momentum decays smoothly to rest.
    let mut kinetic = KineticScroller::default();
    kinetic.fling(0.0, 1200.0);
    assert!(kinetic.is_moving());
    let mut total_dy = 0.0;
    for _ in 0..200 {
        let (_, dy) = kinetic.step(1.0 / 60.0);
        total_dy += dy;
    }
    assert!(total_dy > 100.0);
    assert!(!kinetic.is_moving());

    // Touchpad pinch-to-zoom + swipe back/forward.
    let mut tp = TouchpadGestureRecognizer::default();
    assert_eq!(tp.on_pinch(1.5), Some(TouchpadAction::PinchZoom(1.5)));
    assert_eq!(tp.on_pinch(10.0), Some(TouchpadAction::PinchZoom(5.0)));
    assert_eq!(
        tp.on_pan(70.0, 2.0, true, OverscrollBehavior::Auto),
        TouchpadAction::Scroll { dx: 70.0, dy: 2.0 }
    );
    assert_eq!(
        tp.on_pan(70.0, 2.0, true, OverscrollBehavior::Auto),
        TouchpadAction::SwipeBack
    );
    // OverscrollBehavior::None blocks rubber-band displacement.
    let mut spring = OverscrollSpring::default();
    assert_eq!(spring.pull(60.0, OverscrollBehavior::None), 0.0);
    let stretched = spring.pull(60.0, OverscrollBehavior::Auto);
    assert!(stretched > 10.0 && stretched <= spring.max_stretch);
    for _ in 0..100 {
        spring.settle(1.0 / 60.0);
    }
    assert_eq!(spring.offset, 0.0);
}

#[test]
fn tab_drag_reorders_respecting_pinned_boundary_overflow_scrolls_and_hover_cards_clamp() {
    let mut tabs = vec![
        TabSlot {
            id: 1,
            title: "Pinned Mail".into(),
            host: "mail.example".into(),
            pinned: true,
            audible: false,
            muted: false,
            group_label: None,
            memory_kib: Some(32_768),
        },
        TabSlot {
            id: 2,
            title: "Rustic Docs".into(),
            host: "rustic.example".into(),
            pinned: false,
            audible: true,
            muted: false,
            group_label: Some("Work".into()),
            memory_kib: Some(65_536),
        },
        TabSlot {
            id: 3,
            title: "News".into(),
            host: "news.example".into(),
            pinned: false,
            audible: false,
            muted: false,
            group_label: None,
            memory_kib: Some(12_000),
        },
        TabSlot {
            id: 4,
            title: "Music".into(),
            host: "music.example".into(),
            pinned: false,
            audible: true,
            muted: true,
            group_label: None,
            memory_kib: None,
        },
    ];

    // Drag unpinned tab 4 far left — cannot cross pinned index 0!
    let mut drag = TabDragState::begin(4, 3, 400.0, 16.0);
    drag.update(50.0, 16.0, &tabs, 120.0);
    assert!(drag.dragging);
    assert!(!drag.detach_requested);
    assert_eq!(drag.target_index, 1);
    assert_eq!(drag.commit(&mut tabs), Some(1));
    assert_eq!(tabs[0].id, 1);
    assert_eq!(tabs[1].id, 4);

    // Dragging vertically past 48px requests window detach.
    let mut detach_drag = TabDragState::begin(2, 2, 200.0, 16.0);
    detach_drag.update(205.0, 80.0, &tabs, 120.0);
    assert!(detach_drag.detach_requested);

    // Overflow scrolling with many tabs.
    let mut many = Vec::new();
    for i in 0..12 {
        many.push(TabSlot {
            id: i + 1,
            title: format!("Tab {i}"),
            host: "example.org".into(),
            pinned: false,
            audible: false,
            muted: false,
            group_label: None,
            memory_kib: None,
        });
    }
    let mut overflow = TabOverflowController {
        viewport_width: 600.0,
        ..TabOverflowController::default()
    };
    assert!(overflow.is_overflowing(&many));
    assert!(!overflow.can_scroll_left());
    assert!(overflow.can_scroll_right(&many));
    overflow.ensure_visible(11, &many);
    assert!(overflow.can_scroll_left());

    // Hover card clamps to window bounds and formats memory & badges.
    let card = TabHoverCard::build(&tabs[2], 780.0, 800.0);
    assert!(card.anchor_x + card.card_width <= 800.0);
    assert_eq!(card.memory_label.as_deref(), Some("64.0 MB"));
    assert!(card.badges.contains(&"Playing audio".to_owned()));
    assert!(card.badges.contains(&"Work".to_owned()));
}

#[test]
fn first_run_imports_chrome_json_firefox_html_passwords_and_configures_search_engine() {
    let chrome_json = r#"{
      "roots": {
        "bookmark_bar": {
          "children": [
            { "name": "Rust Lang", "type": "url", "url": "https://www.rust-lang.org/" },
            { "name": "MDN Docs", "type": "url", "url": "https://developer.mozilla.org/" }
          ],
          "type": "folder"
        }
      }
    }"#;
    let parsed = parse_chromium_bookmarks_json(chrome_json);
    assert_eq!(parsed.len(), 2);

    let mut bookmarks = Bookmarks::new();
    let mut vault = PasswordVault::create("master-pass-123", [0x11; 16]);
    let csv = "url,username,password\nhttps://example.org/login,alice,S3cr3t!\n";
    let chrome_summary = import_from_browser(
        &mut bookmarks,
        Some(&mut vault),
        ExternalBrowser::Chrome,
        Some(chrome_json),
        Some(csv),
        1_700_000_000,
    );
    assert_eq!(chrome_summary.bookmarks_imported, 2);
    assert_eq!(chrome_summary.passwords_imported, 1);

    let firefox_html = "<!DOCTYPE NETSCAPE-Bookmark-file-1><DL><DT><A HREF=\"https://example.com/\">Example</A></DL>";
    let ff_summary = import_from_browser(
        &mut bookmarks,
        None,
        ExternalBrowser::Firefox,
        Some(firefox_html),
        None,
        1_700_000_001,
    );
    assert_eq!(ff_summary.bookmarks_imported, 1);

    let mut wizard = FirstRunWizard::default();
    assert_eq!(wizard.step, FirstRunStep::Welcome);
    wizard.next();
    assert_eq!(wizard.step, FirstRunStep::ImportData);
    wizard.selected_browser = Some(ExternalBrowser::Chrome);
    wizard.import_summary = Some(chrome_summary);
    wizard.next();
    assert_eq!(wizard.step, FirstRunStep::SearchEngine);
    assert!(wizard.choose_search_engine("brave"));
    assert!(!wizard.choose_search_engine("nonexistent"));
    wizard.next();
    wizard.theme = ThemeName::Dark;

    let mut settings = Settings::new();
    wizard.finish(&mut settings);
    assert!(wizard.finished);
    assert_eq!(settings.text("search.engine").as_deref(), Some("brave"));
    assert_eq!(settings.text("appearance.theme").as_deref(), Some("dark"));
}
