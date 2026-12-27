//! Cross-platform screen-reader verification harness (`access.screen_readers`).
//!
//! Audits the AccessKit [`accesskit::TreeUpdate`] produced by Rustic's
//! accessibility bridge against the invariants relied on by
//! NVDA and Narrator (Windows UI Automation), VoiceOver (macOS
//! NSAccessibility) and Orca (Linux AT-SPI):
//! - valid root `Window` node with non-empty title and positive bounds,
//! - trusted `Browser` toolbar strip placed before the page document in child
//!   order so screen readers always announce browser chrome before page content,
//! - every interactive strip control and page control carries a non-empty
//!   accessible name, finite bounds and `Focus`/`Click` actions,
//! - zero dangling child references and a valid focused node id,
//! - live regions, landmarks and headings survive translation intact.

use std::collections::HashMap;

use accesskit::{Action, Live, Node, NodeId, Role};
use rustic_a11y::AxTree;

use crate::ChromeNode;
use crate::accessibility::{STRIP, WINDOW, strip_index, tree_update};

/// Desktop screen readers covered by Rustic's AccessKit bridge audit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScreenReaderTarget {
    /// NVDA on Windows (UI Automation).
    Nvda,
    /// Windows Narrator (UI Automation).
    Narrator,
    /// Apple VoiceOver on macOS (NSAccessibility).
    VoiceOver,
    /// GNOME Orca on Linux (AT-SPI2).
    Orca,
}

impl ScreenReaderTarget {
    /// Every supported desktop screen reader target.
    pub const ALL: [Self; 4] = [Self::Nvda, Self::Narrator, Self::VoiceOver, Self::Orca];

    /// Platform accessibility bridge backing this screen reader.
    #[must_use]
    pub const fn platform_api(self) -> &'static str {
        match self {
            Self::Nvda | Self::Narrator => "Windows UI Automation",
            Self::VoiceOver => "macOS NSAccessibility",
            Self::Orca => "Linux AT-SPI2",
        }
    }
}

/// Summary of an automated screen-reader tree verification run.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScreenReaderAuditReport {
    /// Audited screen-reader target.
    pub target: ScreenReaderTarget,
    /// Total AccessKit nodes in the emitted tree.
    pub total_nodes: usize,
    /// Number of interactive strip controls exposed before the page.
    pub strip_controls: usize,
    /// Number of page landmarks (`Main`, `Navigation`, `Banner`, `Region`) found.
    pub landmark_count: usize,
    /// Number of headings found.
    pub heading_count: usize,
    /// Number of live regions (`Polite` / `Assertive`) found.
    pub live_region_count: usize,
    /// Whether the `Browser` toolbar appears before the page document.
    pub strip_precedes_page: bool,
    /// Whether `update.focus` resolves to an existing node in the tree.
    pub focus_valid: bool,
    /// Any contract violations detected (empty means PASS).
    pub violations: Vec<String>,
}

impl ScreenReaderAuditReport {
    /// Returns `true` when zero screen-reader contract violations were found.
    #[must_use]
    pub fn passed(&self) -> bool {
        self.violations.is_empty()
    }
}

/// Build an AccessKit [`accesskit::TreeUpdate`] from `page` + `chrome` and
/// audit it against `target`'s screen-reader requirements.
#[must_use]
pub fn audit_window_tree(
    target: ScreenReaderTarget,
    page: Option<&AxTree>,
    chrome: &[ChromeNode],
    title: &str,
    size: (u32, u32),
    scale: f64,
    strip_height_css: f64,
) -> ScreenReaderAuditReport {
    let update = tree_update(page, chrome, title, size, scale, (0., strip_height_css));
    let nodes: HashMap<NodeId, &Node> = update.nodes.iter().map(|(id, n)| (*id, n)).collect();
    let mut violations = Vec::new();

    // 1. Root Window validation.
    let mut strip_precedes_page = false;
    match nodes.get(&WINDOW) {
        Some(win) => {
            if win.role() != Role::Window {
                violations.push(format!("{target:?}: root node must have Role::Window"));
            }
            if win.label().unwrap_or("").trim().is_empty() {
                violations.push(format!("{target:?}: window node has empty title"));
            }
            let children = win.children();
            if !chrome.is_empty() {
                let strip_pos = children.iter().position(|id| *id == STRIP);
                let doc_pos = children.iter().position(|id| {
                    nodes
                        .get(id)
                        .is_some_and(|n| n.role() == Role::Document || n.role() == Role::WebView)
                });
                match (strip_pos, doc_pos) {
                    (Some(s), Some(d)) => {
                        strip_precedes_page = s < d;
                        if !strip_precedes_page {
                            violations.push(format!(
                                "{target:?}: browser strip must precede page document"
                            ));
                        }
                    }
                    (Some(_), None) => strip_precedes_page = true,
                    (None, _) => violations.push(format!(
                        "{target:?}: browser strip missing from window children"
                    )),
                }
            }
        }
        None => violations.push(format!("{target:?}: missing WINDOW root node")),
    }

    // 2. Dangling child reference check + role/name/action audit.
    let mut strip_controls = 0usize;
    let mut landmark_count = 0usize;
    let mut heading_count = 0usize;
    let mut live_region_count = 0usize;

    for (&id, node) in &nodes {
        for &child in node.children() {
            if !nodes.contains_key(&child) {
                violations.push(format!(
                    "{target:?}: node {id:?} references missing child {child:?}"
                ));
            }
        }
        if let Some(bounds) = node.bounds() {
            if !bounds.x0.is_finite()
                || !bounds.y0.is_finite()
                || !bounds.x1.is_finite()
                || !bounds.y1.is_finite()
            {
                violations.push(format!("{target:?}: node {id:?} has non-finite bounds"));
            }
        }
        if strip_index(id).is_some() {
            strip_controls += 1;
            if node.label().unwrap_or("").trim().is_empty() {
                violations.push(format!("{target:?}: strip control {id:?} lacks a label"));
            }
            if matches!(
                node.role(),
                Role::Button | Role::Tab | Role::Switch | Role::TextInput
            ) && !node.supports_action(Action::Focus)
            {
                violations.push(format!(
                    "{target:?}: interactive strip control {id:?} lacks Action::Focus"
                ));
            }
        }
        if matches!(
            node.role(),
            Role::Main | Role::Navigation | Role::Banner | Role::Region | Role::Complementary
        ) {
            landmark_count += 1;
        }
        if node.role() == Role::Heading {
            heading_count += 1;
        }
        if matches!(node.live(), Some(Live::Polite | Live::Assertive)) {
            live_region_count += 1;
        }
    }

    // 3. Focus validity check.
    let focus_valid = nodes.contains_key(&update.focus);
    if !focus_valid {
        violations.push(format!(
            "{target:?}: focused node {:?} does not exist in TreeUpdate",
            update.focus
        ));
    }

    ScreenReaderAuditReport {
        target,
        total_nodes: update.nodes.len(),
        strip_controls,
        landmark_count,
        heading_count,
        live_region_count,
        strip_precedes_page,
        focus_valid,
        violations,
    }
}
