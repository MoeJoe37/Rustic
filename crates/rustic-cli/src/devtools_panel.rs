//! In-window Developer Tools panel integration and accessible renderer
//! (`features.devtools`).
//!
//! Connects [`rustic_devtools::panel::DevToolsPanelState`] to Rustic's live
//! DOM, computed styles, layout boxes and JavaScript runtime (`ScriptedDocument`),
//! and renders the four interactive panels (**Elements**, **Console**,
//! **Network**, **Sources**) as a themed, keyboard-accessible HTML/CSS view.

use std::fmt::Write as _;

use rustic_devtools::panel::{
    BoxMetrics, ComputedStyleEntry, ConsoleLevel, DevToolsPanelState, DevToolsTab,
    DomInspectorNode, NetworkEntry,
};
use rustic_dom::{Document, NodeId, NodeKind};
use rustic_engine::ScriptedDocument;
use rustic_harness::tokens::{Role, Theme};
use rustic_js::Source;

/// Maximum DOM element nodes snapshotted into the Elements tree.
const MAX_INSPECTOR_NODES: usize = 2_048;
/// Maximum expression length evaluated from the Console REPL (UTF-16 units).
const MAX_CONSOLE_EXPRESSION_UNITS: usize = 64 * 1024;

/// Snapshot `document`'s element tree into `panel.elements.nodes` and return
/// the `(panel_node_id, NodeId)` mapping in pre-order.
pub fn populate_elements_from_document(
    panel: &mut DevToolsPanelState,
    document: &Document,
) -> Vec<(u64, NodeId)> {
    let mut nodes = Vec::new();
    let mut mapping = Vec::new();
    let Ok(walk) = document.walk(document.root()) else {
        panel.elements.nodes.clear();
        return mapping;
    };

    for (id, depth) in walk {
        if nodes.len() >= MAX_INSPECTOR_NODES {
            break;
        }
        let Ok(node) = document.node(id) else {
            continue;
        };
        let NodeKind::Element(element) = node.kind() else {
            continue;
        };

        let mut id_attr = None;
        let mut classes = Vec::new();
        let mut attributes = Vec::new();
        for attr in element.attributes() {
            let name = attr.name().local().to_owned();
            let value = String::from_utf16_lossy(attr.value().as_units());
            if name.eq_ignore_ascii_case("id") && !value.is_empty() {
                id_attr = Some(value.clone());
            } else if name.eq_ignore_ascii_case("class") {
                classes = value.split_whitespace().map(str::to_owned).collect();
            }
            attributes.push((name, value));
        }

        let mut child_count = 0usize;
        let mut text_preview = String::new();
        let mut next = node.first_child();
        while let Some(child_id) = next {
            if let Ok(child) = document.node(child_id) {
                match child.kind() {
                    NodeKind::Element(_) => child_count += 1,
                    NodeKind::Text(data) if text_preview.len() < 80 => {
                        let s = String::from_utf16_lossy(data.as_units());
                        let trimmed = s.trim();
                        if !trimmed.is_empty() {
                            if !text_preview.is_empty() {
                                text_preview.push(' ');
                            }
                            text_preview.push_str(trimmed);
                            if text_preview.len() > 80 {
                                text_preview.truncate(80);
                            }
                        }
                    }
                    _ => {}
                }
                next = child.next_sibling();
            } else {
                break;
            }
        }

        let panel_node_id = (nodes.len() + 1) as u64;
        mapping.push((panel_node_id, id));
        nodes.push(DomInspectorNode {
            node_id: panel_node_id,
            tag: element.name().local().to_owned(),
            id_attr,
            classes,
            attributes,
            text_preview,
            depth: depth.saturating_sub(1),
            expanded: depth <= 3,
            child_count,
        });
    }

    panel.elements.nodes = nodes;
    if panel.elements.selected_node_id.is_none() {
        panel.elements.selected_node_id = panel.elements.nodes.first().map(|n| n.node_id);
    }
    mapping
}

/// Populate `panel.elements` from a live [`ScriptedDocument`], including the
/// selected node's computed CSS styles and layout box geometry.
pub fn inspect_scripted_document(
    panel: &mut DevToolsPanelState,
    document: &mut ScriptedDocument<rustic_base::ManualClock>,
    select_panel_node_id: Option<u64>,
) {
    let mapping = {
        let engine_doc = document.document();
        let dom = engine_doc.parsed().document();
        populate_elements_from_document(panel, dom)
    };

    if let Some(target_id) = select_panel_node_id {
        panel.inspect_node(target_id);
    }

    let selected = panel
        .elements
        .selected_node_id
        .and_then(|pid| mapping.iter().find(|(id, _)| *id == pid).map(|(_, n)| *n));

    panel.elements.computed_styles.clear();
    panel.elements.selected_box = None;

    let Some(dom_id) = selected else {
        return;
    };
    let Ok(layout) = document.node_layout(dom_id) else {
        return;
    };
    if let Some([x, y, width, height]) = layout.client_rect {
        panel.elements.selected_box = Some(BoxMetrics {
            x,
            y,
            width,
            height,
        });
    }
    if let Some(style) = layout.style {
        let record = style.record();
        for (prop, val) in &record.longhands {
            panel.elements.computed_styles.push(ComputedStyleEntry {
                property: (*prop).to_owned(),
                value: val.clone(),
            });
        }
        for (prop, val) in &record.custom_properties {
            panel.elements.computed_styles.push(ComputedStyleEntry {
                property: prop.clone(),
                value: val.clone(),
            });
        }
    }
}

/// Evaluate a JavaScript expression from the Console REPL against a live
/// [`ScriptedDocument`], recording the command, history and formatted result
/// or exception into `panel.console`.
pub fn evaluate_in_scripted_document(
    panel: &mut DevToolsPanelState,
    document: &mut ScriptedDocument<rustic_base::ManualClock>,
    expression: &str,
) -> Result<String, String> {
    panel.push_console_history(expression);
    panel.log_console(ConsoleLevel::Command, expression, None, None);

    let source = Source::from_str_limited(expression, MAX_CONSOLE_EXPRESSION_UNITS)
        .map_err(|e| format!("expression error: {e}"))?;

    match document.evaluate_for_devtools(&source) {
        Ok(Ok(value)) => {
            panel.log_console(ConsoleLevel::Result, value.clone(), None, None);
            Ok(value)
        }
        Ok(Err(thrown)) => {
            panel.log_console(ConsoleLevel::Error, thrown.clone(), None, None);
            Err(thrown)
        }
        Err(stop) => {
            let msg = format!("evaluation stopped: {stop:?}");
            panel.log_console(ConsoleLevel::Error, msg.clone(), None, None);
            Err(msg)
        }
    }
}

/// Render the in-window Developer Tools panel as an accessible HTML/CSS
/// document styled with `theme`.
#[must_use]
pub fn render_devtools_panel_html(panel: &DevToolsPanelState, theme: &Theme) -> String {
    let surface = theme.color(Role::Raised);
    let sunken = theme.color(Role::Sunken);
    let ink = theme.color(Role::Ink);
    let muted = theme.color(Role::InkMuted);
    let accent = theme.color(Role::Accent);
    let border = theme.color(Role::Boundary);

    let mut html = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>Developer Tools</title><style>\
         html,body{{margin:0;background:{surface};color:{ink};font:13px/1.45 system-ui,sans-serif;}}\
         .header{{display:flex;align-items:center;justify-content:space-between;padding:6px 12px;\
         background:{sunken};border-bottom:1px solid {border};}}\
         .header h1{{font-size:13px;font-weight:600;margin:0 12px 0 0;}}\
         .tabs{{display:flex;gap:4px;}}\
         .tab{{padding:4px 10px;border-radius:4px;border:1px solid transparent;}}\
         .tab.active{{border-color:{accent};font-weight:600;}}\
         .actions{{display:flex;gap:6px;}}\
         .btn{{padding:3px 8px;border:1px solid {border};border-radius:4px;background:{surface};}}\
         .split{{display:flex;gap:12px;padding:12px;}}\
         .pane{{flex:1;background:{sunken};border:1px solid {border};border-radius:6px;padding:10px;\
         font-family:monospace;font-size:12px;}}\
         .pane h2{{font:600 12px system-ui,sans-serif;margin:0 0 8px;color:{muted};}}\
         .node{{padding:2px 4px;border-radius:3px;}}\
         .node.selected{{background:{accent};color:#ffffff;}}\
         .entry{{padding:3px 6px;border-bottom:1px solid {border};}}\
         .badge{{display:inline-block;min-width:44px;font-weight:600;color:{muted};}}\
         .prompt{{margin-top:8px;padding:6px 8px;border:1px solid {border};border-radius:4px;\
         background:{surface};}}\
         table{{width:100%;border-collapse:collapse;font-size:12px;}}\
         th,td{{text-align:left;padding:4px 6px;border-bottom:1px solid {border};}}\
         .src-line{{white-space:pre;}}\
         .bp{{color:{accent};font-weight:700;}}\
         </style></head><body>"
    );

    html.push_str("<main aria-label=\"Developer tools\" tabindex=\"0\">");
    html.push_str("<div class=\"header\">");
    html.push_str("<h1>Developer Tools</h1>");

    // Tab strip.
    html.push_str("<div class=\"tabs\" role=\"tablist\" aria-label=\"Developer tools panels\">");
    for tab in DevToolsTab::ALL {
        let selected = tab == panel.active_tab;
        let cls = if selected { "tab active" } else { "tab" };
        let _ = write!(
            html,
            "<span class=\"{cls}\" role=\"tab\" aria-selected=\"{selected}\" tabindex=\"0\">{}</span>",
            tab.label()
        );
    }
    html.push_str("</div>");

    // Dock & close controls.
    html.push_str("<div class=\"actions\">");
    let _ = write!(
        html,
        "<span class=\"btn\" role=\"button\" tabindex=\"0\" aria-label=\"Dock position\">Dock: {}</span>",
        panel.dock.label()
    );
    html.push_str(
        "<span class=\"btn\" role=\"button\" tabindex=\"0\" aria-label=\"Close developer tools\">Close</span>",
    );
    html.push_str("</div></div>");

    let _ = write!(
        html,
        "<section role=\"tabpanel\" aria-label=\"{}\">",
        panel.active_tab.label()
    );
    match panel.active_tab {
        DevToolsTab::Elements => render_elements_tab(&mut html, panel),
        DevToolsTab::Console => render_console_tab(&mut html, panel),
        DevToolsTab::Network => render_network_tab(&mut html, panel),
        DevToolsTab::Sources => render_sources_tab(&mut html, panel),
    }
    html.push_str("</section></main></body></html>");
    html
}

fn render_elements_tab(html: &mut String, panel: &DevToolsPanelState) {
    html.push_str("<div class=\"split\">");
    html.push_str("<div class=\"pane\" aria-label=\"DOM tree\"><h2>DOM Tree</h2>");
    if panel.elements.nodes.is_empty() {
        html.push_str("<p>No DOM nodes captured.</p>");
    } else {
        for node in &panel.elements.nodes {
            let selected = panel.elements.selected_node_id == Some(node.node_id);
            let cls = if selected { "node selected" } else { "node" };
            let indent = node.depth.min(24) * 14;
            let twisty = if node.child_count == 0 {
                " "
            } else if node.expanded {
                "v"
            } else {
                ">"
            };
            let _ = write!(
                html,
                "<div class=\"{cls}\" style=\"padding-left:{indent}px\" tabindex=\"0\">{twisty} &lt;{}",
                escape_html(&node.tag)
            );
            for (k, v) in &node.attributes {
                let _ = write!(html, " {}=\"{}\"", escape_html(k), escape_html(v));
            }
            html.push_str("&gt;");
            if !node.text_preview.is_empty() {
                let _ = write!(html, " {}", escape_html(&node.text_preview));
            }
            html.push_str("</div>");
        }
    }
    html.push_str("</div>");

    // Styles + box metrics pane.
    html.push_str(
        "<div class=\"pane\" aria-label=\"Computed styles\"><h2>Styles &amp; Box Model</h2>",
    );
    if let Some(b) = panel.elements.selected_box {
        let _ = write!(
            html,
            "<div class=\"entry\">Box: {:.0}x{:.0} at ({:.0}, {:.0})</div>",
            b.width, b.height, b.x, b.y
        );
    }
    for rule in &panel.elements.matched_rules {
        let _ = write!(
            html,
            "<div class=\"entry\"><strong>{}</strong> ({})</div>",
            escape_html(&rule.selector),
            escape_html(&rule.origin)
        );
    }
    if panel.elements.computed_styles.is_empty() {
        html.push_str("<p>Select an element to view computed styles.</p>");
    } else {
        for entry in panel.elements.computed_styles.iter().take(64) {
            let _ = write!(
                html,
                "<div class=\"entry\">{}: {}</div>",
                escape_html(&entry.property),
                escape_html(&entry.value)
            );
        }
    }
    html.push_str("</div></div>");
}

fn render_console_tab(html: &mut String, panel: &DevToolsPanelState) {
    html.push_str("<div class=\"split\"><div class=\"pane\" aria-label=\"Console output\">");
    let _ = write!(
        html,
        "<h2>Console ({} entries)</h2>",
        panel.console.entries.len()
    );
    let entries = panel.filtered_console_entries();
    if entries.is_empty() {
        html.push_str("<p>No console messages.</p>");
    } else {
        for entry in entries {
            let loc = match (&entry.source, entry.line) {
                (Some(src), Some(line)) => format!(" [{}:{}]", escape_html(src), line),
                (Some(src), None) => format!(" [{}]", escape_html(src)),
                _ => String::new(),
            };
            let _ = write!(
                html,
                "<div class=\"entry\"><span class=\"badge\">{}</span> {}{}</div>",
                entry.level.label(),
                escape_html(&entry.text),
                loc
            );
        }
    }
    let _ = write!(
        html,
        "<div class=\"prompt\" role=\"textbox\" tabindex=\"0\" aria-label=\"Console input\">&gt; {}</div>",
        escape_html(&panel.console.input)
    );
    html.push_str("</div></div>");
}

fn render_network_tab(html: &mut String, panel: &DevToolsPanelState) {
    let entries = panel.filtered_network_entries();
    let (count, bytes) = panel.network_summary();
    html.push_str("<div class=\"split\"><div class=\"pane\" aria-label=\"Network requests\">");
    let _ = write!(html, "<h2>Network ({count} requests, {bytes} bytes)</h2>");
    html.push_str(
        "<table><thead><tr><th>Method</th><th>Status</th><th>Type</th><th>URL</th><th>Size</th><th>Time</th></tr></thead><tbody>",
    );
    for entry in &entries {
        let _ = write!(
            html,
            "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{} B</td><td>{} ms</td></tr>",
            escape_html(&entry.method),
            entry.status,
            entry.kind.label(),
            escape_html(&entry.url),
            entry.encoded_bytes,
            entry.duration_ms
        );
    }
    html.push_str("</tbody></table></div>");

    if let Some(selected) = selected_network_entry(panel) {
        html.push_str("<div class=\"pane\" aria-label=\"Request headers\"><h2>Headers</h2>");
        let _ = write!(
            html,
            "<div class=\"entry\">{} {}</div>",
            escape_html(&selected.method),
            escape_html(&selected.url)
        );
        for (k, v) in &selected.request_headers {
            let _ = write!(
                html,
                "<div class=\"entry\">Req {}: {}</div>",
                escape_html(k),
                escape_html(v)
            );
        }
        for (k, v) in &selected.response_headers {
            let _ = write!(
                html,
                "<div class=\"entry\">Res {}: {}</div>",
                escape_html(k),
                escape_html(v)
            );
        }
        html.push_str("</div>");
    }
    html.push_str("</div>");
}

fn selected_network_entry(panel: &DevToolsPanelState) -> Option<&NetworkEntry> {
    let id = panel.network.selected_id?;
    panel.network.entries.iter().find(|e| e.id == id)
}

fn render_sources_tab(html: &mut String, panel: &DevToolsPanelState) {
    html.push_str("<div class=\"split\">");
    html.push_str("<div class=\"pane\" aria-label=\"Source files\"><h2>Sources</h2>");
    if panel.sources.files.is_empty() {
        html.push_str("<p>No source files loaded.</p>");
    } else {
        for file in &panel.sources.files {
            let selected = panel.sources.selected_url.as_deref() == Some(file.url.as_str());
            let cls = if selected { "node selected" } else { "node" };
            let _ = write!(
                html,
                "<div class=\"{cls}\" tabindex=\"0\">[{}] {}</div>",
                file.kind.label(),
                escape_html(&file.url)
            );
        }
    }
    html.push_str("</div>");

    html.push_str(
        "<div class=\"pane\" aria-label=\"Source viewer\"><h2>Editor &amp; Breakpoints</h2>",
    );
    if let Some(pause) = &panel.sources.paused_at {
        let _ = write!(
            html,
            "<div class=\"entry\">Paused in {} at {}:{}:{}</div>",
            escape_html(&pause.function_name),
            escape_html(&pause.url),
            pause.line,
            pause.column
        );
    }
    let active_file = panel
        .sources
        .selected_url
        .as_deref()
        .and_then(|u| panel.sources.files.iter().find(|f| f.url == u))
        .or_else(|| panel.sources.files.first());

    if let Some(file) = active_file {
        let bps = panel.breakpoints_for(&file.url);
        for (idx, line) in file.content.lines().take(500).enumerate() {
            let line_no = (idx + 1) as u32;
            let has_bp = bps.iter().any(|bp| bp.line == line_no && bp.enabled);
            let is_paused = panel
                .sources
                .paused_at
                .as_ref()
                .is_some_and(|p| p.url == file.url && p.line == line_no);
            let marker = if is_paused {
                ">"
            } else if has_bp {
                "*"
            } else {
                " "
            };
            let _ = write!(
                html,
                "<div class=\"src-line\"><span class=\"bp\">{marker}</span> {line_no:>4}  {}</div>",
                escape_html(line)
            );
        }
    } else {
        html.push_str("<p>Select a file to inspect its source.</p>");
    }
    html.push_str("</div></div>");
}

fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
    out
}
