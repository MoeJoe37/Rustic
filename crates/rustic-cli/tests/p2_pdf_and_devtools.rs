//! Integration tests for P2 Wave 4:
//! - `features.pdf`: built-in safe-Rust PDF viewer (parsing, controls, search,
//!   outlines, accessible HTML/CSS rendering).
//! - `features.devtools`: in-window Developer Tools (Inspect Element on live
//!   DOM, live JS Console REPL, redacted Network capture, Sources + breakpoints,
//!   accessible multi-tab rendering).

use std::fmt::Write as _;

use rustic_a11y::{LiveState, Role, TreeLimits};
use rustic_base::{CancellationToken, ManualClock};
use rustic_cli::{devtools_panel, pdf_viewer};
use rustic_codecs::pdf::{PdfDocument, PdfLimits};
use rustic_devtools::panel::{
    ConsoleFilter, ConsoleLevel, DevToolsPanelState, DevToolsTab, DockSide, NetworkEntry,
    NetworkResourceKind, PauseLocation, SourceKind,
};
use rustic_devtools::redact::REDACTED;
use rustic_engine::{Engine, TaskLimits};
use rustic_harness::tokens::{Theme, ThemeName};
use rustic_html::{HtmlDocumentParser, ParserLimits};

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

fn assemble_test_pdf() -> Vec<u8> {
    let page1 = b"0.1 0.3 0.7 rg 40 700 180 30 re f \
        BT /F1 18 Tf 50 720 Td (Rustic Built-in PDF Viewer) Tj \
        0 -24 Td /F1 12 Tf (Zero external crates, safe Rust.) Tj ET";
    let page2 = b"BT /F1 14 Tf 50 700 Td (Page Two: Searchable Content) Tj ET";

    let objects: Vec<(u32, Vec<u8>)> = vec![
        (
            1,
            b"<< /Type /Catalog /Pages 2 0 R /Outlines 7 0 R >>".to_vec(),
        ),
        (
            2,
            b"<< /Type /Pages /Kids [3 0 R 5 0 R] /Count 2 /MediaBox [0 0 612 792] >>".to_vec(),
        ),
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R >>".to_vec(),
        ),
        (
            4,
            format!(
                "<< /Length {} >>\nstream\n{}\nendstream",
                page1.len(),
                std::str::from_utf8(page1).unwrap()
            )
            .into_bytes(),
        ),
        (
            5,
            b"<< /Type /Page /Parent 2 0 R /Contents 6 0 R >>".to_vec(),
        ),
        (
            6,
            format!(
                "<< /Length {} >>\nstream\n{}\nendstream",
                page2.len(),
                std::str::from_utf8(page2).unwrap()
            )
            .into_bytes(),
        ),
        (
            7,
            b"<< /Type /Outlines /First 8 0 R /Last 9 0 R >>".to_vec(),
        ),
        (
            8,
            b"<< /Title (Introduction) /Parent 7 0 R /Next 9 0 R /Dest [3 0 R /Fit] >>".to_vec(),
        ),
        (
            9,
            b"<< /Title (Searchable Content) /Parent 7 0 R /Prev 8 0 R /Dest [5 0 R /Fit] >>"
                .to_vec(),
        ),
        (10, b"<< /Title (Rustic PDF Guide) >>".to_vec()),
    ];

    let mut pdf = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.4\n");
    let mut offsets = [0usize; 11];
    for (id, body) in &objects {
        offsets[*id as usize] = pdf.len();
        pdf.extend_from_slice(format!("{id} 0 obj\n").as_bytes());
        pdf.extend_from_slice(body);
        pdf.extend_from_slice(b"\nendobj\n");
    }
    let xref_offset = pdf.len();
    let mut xref = String::from("xref\n0 11\n0000000000 65535 f \n");
    for off in &offsets[1..] {
        let _ = writeln!(xref, "{off:010} 00000 n ");
    }
    pdf.extend_from_slice(xref.as_bytes());
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size 11 /Root 1 0 R /Info 10 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n"
        )
        .as_bytes(),
    );
    pdf
}

#[test]
fn builtin_pdf_viewer_renders_multipage_pdf_with_controls_search_outlines_and_a11y() {
    let bytes = assemble_test_pdf();
    let doc = PdfDocument::parse(&bytes, PdfLimits::default(), &CancellationToken::default())
        .expect("parse PDF");
    assert_eq!(doc.page_count(), 2);

    let mut state = pdf_viewer::PdfViewerState::default();
    state.apply(pdf_viewer::PdfViewerAction::NextPage, &doc);
    assert_eq!(state.current_page, 1);
    state.apply(pdf_viewer::PdfViewerAction::PrevPage, &doc);
    assert_eq!(state.current_page, 0);
    state.apply(pdf_viewer::PdfViewerAction::ZoomIn, &doc);
    assert_eq!(state.zoom_percent, 125);
    state.apply(pdf_viewer::PdfViewerAction::RotateClockwise, &doc);
    assert_eq!(state.rotation_deg, 90);
    state.set_find_query("searchable");
    state.apply(pdf_viewer::PdfViewerAction::NextMatch, &doc);
    assert_eq!(state.current_page, 1);

    let theme = Theme::get(ThemeName::Light);
    let html = pdf_viewer::render_pdf_viewer_html(&doc, "guide.pdf", &state, &theme);

    assert!(html.contains("Rustic PDF Guide"));
    assert!(html.contains("Page 2 / 2"));
    assert!(html.contains("125%"));
    assert!(html.contains("Rotate (90deg)"));
    assert!(html.contains("1 / 1 matches"));
    assert!(html.contains("pdf-hit"));
    assert!(html.contains("Introduction"));
    assert!(html.contains("Searchable Content"));
    assert!(html.contains("Rustic Built-in PDF Viewer"));

    let ax = build_ax_for_html(&html);
    assert!(
        ax.nodes
            .iter()
            .any(|n| n.role == Role::Main && n.name.eq_ignore_ascii_case("PDF viewer")),
        "PDF viewer must expose named Main landmark"
    );
    assert!(
        ax.nodes.iter().any(|n| n.role == Role::Heading),
        "PDF viewer must expose Heading"
    );
    assert!(
        ax.nodes.iter().filter(|n| n.states.focusable).count() >= 8,
        "PDF viewer toolbar and outlines must expose keyboard-focusable controls"
    );
}

#[test]
fn in_window_devtools_inspects_live_dom_evaluates_console_redacts_network_and_manages_sources() {
    let mut engine = Engine::new(1);
    let mut load = engine
        .begin_document(ParserLimits::default())
        .expect("begin document");
    load.feed(
        b"<!doctype html><html><head><title>Rustic DevTools Target</title>\
          <style>h1 { color: rgb(10, 20, 30); }</style></head>\
          <body><main id=\"app\" class=\"shell\"><h1 class=\"hero\">Hello DevTools</h1>\
          <p>Inspectable paragraph</p></main></body></html>",
    )
    .expect("feed html");
    let doc = load.finish().expect("finish document");
    let mut scripted = doc
        .into_scripted_with_clock(TaskLimits::default(), ManualClock::default())
        .expect("create scripted document");

    let mut panel = DevToolsPanelState::new("https://user:pass@example.org/index.html");
    assert_eq!(panel.page_url, "https://<redacted>@example.org/index.html");

    // 1. Elements / Inspect Element on the live ScriptedDocument.
    devtools_panel::inspect_scripted_document(&mut panel, &mut scripted, None);
    let h1_id = panel
        .elements
        .nodes
        .iter()
        .find(|n| n.tag == "h1")
        .expect("h1 node in DOM snapshot")
        .node_id;
    devtools_panel::inspect_scripted_document(&mut panel, &mut scripted, Some(h1_id));
    assert!(panel.open);
    assert_eq!(panel.active_tab, DevToolsTab::Elements);
    assert_eq!(panel.elements.selected_node_id, Some(h1_id));
    assert!(
        panel
            .elements
            .nodes
            .iter()
            .any(|n| n.id_attr.as_deref() == Some("app") && n.classes.contains(&"shell".to_owned()))
    );

    // 2. Live JS Console REPL evaluation against rustic-js.
    panel.open_tab(DevToolsTab::Console);
    let math_result =
        devtools_panel::evaluate_in_scripted_document(&mut panel, &mut scripted, "6 * 7")
            .expect("evaluate 6 * 7");
    assert_eq!(math_result, "42");

    let dom_result = devtools_panel::evaluate_in_scripted_document(
        &mut panel,
        &mut scripted,
        "document.querySelector('h1').textContent",
    )
    .expect("evaluate querySelector");
    assert_eq!(dom_result, "Hello DevTools");

    let err = devtools_panel::evaluate_in_scripted_document(
        &mut panel,
        &mut scripted,
        "throw new Error('boom')",
    );
    assert!(err.is_err());
    panel.console.filter = ConsoleFilter::Errors;
    assert_eq!(panel.filtered_console_entries().len(), 1);
    assert_eq!(
        panel.filtered_console_entries()[0].level,
        ConsoleLevel::Error
    );
    panel.console.filter = ConsoleFilter::All;

    // 3. Network tab with automatic credential redaction.
    panel.open_tab(DevToolsTab::Network);
    panel.record_network(NetworkEntry {
        id: 0,
        method: "GET".into(),
        url: "https://token:secret@api.example.org/data.json".into(),
        status: 200,
        mime_type: "application/json".into(),
        kind: NetworkResourceKind::Fetch,
        encoded_bytes: 1_024,
        duration_ms: 22,
        request_headers: vec![
            ("Authorization".into(), "Bearer private".into()),
            ("Accept".into(), "application/json".into()),
        ],
        response_headers: vec![("Set-Cookie".into(), "session=xyz".into())],
    });
    assert_eq!(panel.network_summary(), (1, 1_024));
    assert_eq!(
        panel.network.entries[0].url,
        "https://<redacted>@api.example.org/data.json"
    );
    assert_eq!(panel.network.entries[0].request_headers[0].1, REDACTED);
    assert_eq!(panel.network.entries[0].response_headers[0].1, REDACTED);

    // 4. Sources tab with breakpoints and pause location.
    panel.open_tab(DevToolsTab::Sources);
    panel.add_source(
        "https://example.org/app.js",
        SourceKind::JavaScript,
        "function greet(name) {\n  const msg = 'Hello ' + name;\n  return msg;\n}\n",
    );
    assert!(panel.toggle_breakpoint("https://example.org/app.js", 2));
    panel.sources.paused_at = Some(PauseLocation {
        url: "https://example.org/app.js".into(),
        line: 2,
        column: 3,
        function_name: "greet".into(),
    });
    panel.cycle_dock();
    assert_eq!(panel.dock, DockSide::Right);

    // 5. Render every DevTools tab and verify accessibility & content.
    let theme = Theme::get(ThemeName::Dark);
    for tab in DevToolsTab::ALL {
        panel.open_tab(tab);
        let html = devtools_panel::render_devtools_panel_html(&panel, &theme);
        assert!(html.contains("Developer Tools"));
        assert!(html.contains("Dock: Right"));
        match tab {
            DevToolsTab::Elements => assert!(html.contains("Hello DevTools")),
            DevToolsTab::Console => assert!(html.contains("42")),
            DevToolsTab::Network => {
                assert!(html.contains("api.example.org/data.json"));
                assert!(!html.contains("Bearer private"));
                assert!(!html.contains("session=xyz"));
            }
            DevToolsTab::Sources => {
                assert!(html.contains("Paused in greet"));
                assert!(html.contains("function greet(name)"));
            }
        }
        let ax = build_ax_for_html(&html);
        assert!(
            ax.nodes
                .iter()
                .any(|n| n.role == Role::Main && n.name.eq_ignore_ascii_case("Developer tools")),
            "DevTools tab {tab:?} must expose Main landmark"
        );
        assert!(
            ax.nodes.iter().filter(|n| n.states.focusable).count() >= 6,
            "DevTools tab {tab:?} must expose keyboard-focusable tabs and controls"
        );
    }
}
