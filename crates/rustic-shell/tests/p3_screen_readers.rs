//! Integration tests for `access.screen_readers`: verifies the AccessKit tree
//! emitted for NVDA, Narrator, VoiceOver and Orca across the browser strip,
//! landmarks, headings, interactive controls and ARIA live regions.

#![cfg(not(any(target_os = "android", target_os = "ios")))]

use rustic_a11y::{AxId, AxNode, AxTree, Live, Rect, Role, States};
use rustic_shell::screen_reader::{ScreenReaderTarget, audit_window_tree};
use rustic_shell::{ChromeNode, ChromeRole};

fn node(id: u64, role: Role, name: &str, bounds: Rect, children: Vec<AxId>) -> AxNode {
    AxNode {
        id: AxId(id),
        role,
        name: name.to_owned(),
        description: String::new(),
        value: None,
        placeholder: None,
        url: None,
        states: States::default(),
        level: None,
        range: None,
        live: None,
        bounds: Some(bounds),
        selection: None,
        children,
    }
}

#[test]
fn screen_reader_audit_passes_for_nvda_narrator_voiceover_and_orca() {
    let mut heading = node(
        4,
        Role::Heading,
        "Rustic Browser",
        Rect {
            x: 24.0,
            y: 80.0,
            width: 400.0,
            height: 36.0,
        },
        vec![],
    );
    heading.level = Some(1);

    let mut button = node(
        5,
        Role::Button,
        "Subscribe",
        Rect {
            x: 24.0,
            y: 140.0,
            width: 120.0,
            height: 36.0,
        },
        vec![],
    );
    button.states.focusable = true;

    let mut status = node(
        6,
        Role::Status,
        "Page loaded",
        Rect {
            x: 24.0,
            y: 190.0,
            width: 240.0,
            height: 24.0,
        },
        vec![],
    );
    status.live = Some(Live::Polite);

    let nav = node(
        2,
        Role::Navigation,
        "Primary",
        Rect {
            x: 0.0,
            y: 0.0,
            width: 1280.0,
            height: 48.0,
        },
        vec![],
    );
    let main = node(
        3,
        Role::Main,
        "Article",
        Rect {
            x: 0.0,
            y: 48.0,
            width: 1280.0,
            height: 600.0,
        },
        vec![AxId(4), AxId(5), AxId(6)],
    );
    let doc = node(
        1,
        Role::Document,
        "Accessible Article",
        Rect {
            x: 0.0,
            y: 0.0,
            width: 1280.0,
            height: 648.0,
        },
        vec![AxId(2), AxId(3)],
    );

    let ax = AxTree {
        nodes: vec![doc, nav, main, heading, button, status],
        focus: AxId(5),
        truncated: false,
    };

    let chrome = vec![
        ChromeNode {
            role: ChromeRole::Tab(true),
            label: "Accessible Article".into(),
            bounds: (0.0, 0.0, 180.0, 36.0),
            focused: false,
        },
        ChromeNode {
            role: ChromeRole::Button,
            label: "Back".into(),
            bounds: (8.0, 40.0, 32.0, 32.0),
            focused: false,
        },
        ChromeNode {
            role: ChromeRole::TextField("https://example.org/article".into()),
            label: "Address and search bar".into(),
            bounds: (48.0, 40.0, 640.0, 32.0),
            focused: true,
        },
        ChromeNode {
            role: ChromeRole::Switch(true),
            label: "Shields".into(),
            bounds: (700.0, 40.0, 32.0, 32.0),
            focused: false,
        },
    ];

    for target in ScreenReaderTarget::ALL {
        let report = audit_window_tree(
            target,
            Some(&ax),
            &chrome,
            "Accessible Article - Rustic",
            (1280, 720),
            2.0,
            76.0,
        );
        assert!(
            report.passed(),
            "{target:?} ({}) failed screen-reader audit: {:?}",
            target.platform_api(),
            report.violations
        );
        assert!(report.strip_precedes_page);
        assert!(report.focus_valid);
        assert_eq!(report.strip_controls, 4);
        assert!(report.landmark_count >= 2);
        assert!(report.heading_count >= 1);
        assert!(report.live_region_count >= 1);
    }
}
