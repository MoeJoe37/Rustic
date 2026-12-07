//! In-window Developer Tools panel state model: Elements (Inspect Element),
//! Console, Network and Sources.
//!
//! Pure `std` state machine decoupled from rendering and engine internals so
//! both the browser shell and headless tests can drive docking, tab switching,
//! DOM inspection, console history/filtering, redacted network capture and
//! source breakpoints deterministically.

use crate::redact;

/// Maximum console entries retained before oldest entries are dropped.
pub const MAX_CONSOLE_ENTRIES: usize = 4_096;
/// Maximum console REPL command history entries retained.
pub const MAX_CONSOLE_HISTORY: usize = 256;
/// Maximum network request entries retained before oldest entries are dropped.
pub const MAX_NETWORK_ENTRIES: usize = 1_024;
/// Maximum source files retained in the Sources tab.
pub const MAX_SOURCE_FILES: usize = 512;
/// Maximum active breakpoints retained across sources.
pub const MAX_BREAKPOINTS: usize = 1_024;

/// Where the DevTools drawer is docked relative to the page viewport.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DockSide {
    /// Docked below the page viewport.
    #[default]
    Bottom,
    /// Docked to the right of the page viewport.
    Right,
    /// Shown in a detached window.
    Detached,
}

impl DockSide {
    /// Cycle through `Bottom` -> `Right` -> `Detached` -> `Bottom`.
    #[must_use]
    pub const fn cycle(self) -> Self {
        match self {
            Self::Bottom => Self::Right,
            Self::Right => Self::Detached,
            Self::Detached => Self::Bottom,
        }
    }

    /// Human-readable dock position label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Bottom => "Bottom",
            Self::Right => "Right",
            Self::Detached => "Detached",
        }
    }
}

/// Top-level panels available in the Developer Tools drawer.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DevToolsTab {
    /// DOM tree inspector, computed styles and box model.
    #[default]
    Elements,
    /// JavaScript console log viewer and interactive REPL.
    Console,
    /// HTTP(S) network waterfall and header inspector.
    Network,
    /// Page sources, line viewer and debugger breakpoints.
    Sources,
}

impl DevToolsTab {
    /// All tabs in toolbar display order.
    pub const ALL: [Self; 4] = [Self::Elements, Self::Console, Self::Network, Self::Sources];

    /// Display label for the tab strip.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Elements => "Elements",
            Self::Console => "Console",
            Self::Network => "Network",
            Self::Sources => "Sources",
        }
    }
}

/// A DOM element node snapshot displayed in the Elements inspector.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DomInspectorNode {
    /// Stable node identifier within the current snapshot.
    pub node_id: u64,
    /// Lowercase element tag name (for example, `"div"`, `"a"`, `"body"`).
    pub tag: String,
    /// Optional `id` attribute value.
    pub id_attr: Option<String>,
    /// Space-separated CSS classes on the element.
    pub classes: Vec<String>,
    /// Element attributes `(name, value)` in declaration order.
    pub attributes: Vec<(String, String)>,
    /// Truncated inline text preview, when the element has direct text.
    pub text_preview: String,
    /// Tree nesting depth (0 for the document element).
    pub depth: usize,
    /// Whether child nodes are expanded in the tree view.
    pub expanded: bool,
    /// Number of child elements under this node.
    pub child_count: usize,
}

/// One computed CSS property for the selected element.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ComputedStyleEntry {
    /// CSS property name (longhand or custom property).
    pub property: String,
    /// Resolved computed value text.
    pub value: String,
}

/// A matched CSS rule displayed in the Styles pane.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MatchedStyleRule {
    /// CSS selector text.
    pub selector: String,
    /// Origin label (for example, `"author"`, `"inline"`, `"user-agent"`).
    pub origin: String,
    /// Declared `(property, value)` pairs.
    pub declarations: Vec<(String, String)>,
}

/// Box-model geometry for the selected element in CSS pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BoxMetrics {
    /// Left coordinate in CSS pixels.
    pub x: f64,
    /// Top coordinate in CSS pixels.
    pub y: f64,
    /// Border-box width in CSS pixels.
    pub width: f64,
    /// Border-box height in CSS pixels.
    pub height: f64,
}

/// State of the Elements / Inspect Element tab.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ElementsState {
    /// Flattened DOM tree snapshot in pre-order.
    pub nodes: Vec<DomInspectorNode>,
    /// Currently selected element node id.
    pub selected_node_id: Option<u64>,
    /// Currently hovered element node id for page overlay highlight.
    pub hovered_node_id: Option<u64>,
    /// Optional DOM search query.
    pub search_query: String,
    /// Computed style entries for [`Self::selected_node_id`].
    pub computed_styles: Vec<ComputedStyleEntry>,
    /// Matched CSS rules for [`Self::selected_node_id`].
    pub matched_rules: Vec<MatchedStyleRule>,
    /// Bounding box for [`Self::selected_node_id`].
    pub selected_box: Option<BoxMetrics>,
}

/// Severity or kind of a console entry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConsoleLevel {
    /// `console.log` output.
    Log,
    /// `console.info` output.
    Info,
    /// `console.warn` output.
    Warn,
    /// `console.error` or uncaught exception.
    Error,
    /// Evaluated REPL expression input (`>`).
    Command,
    /// Evaluated REPL expression result (`<`).
    Result,
}

impl ConsoleLevel {
    /// Short badge label shown in the console stream.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Log => "LOG",
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Error => "ERROR",
            Self::Command => ">",
            Self::Result => "<",
        }
    }
}

/// Filter applied to the Console log list.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ConsoleFilter {
    /// Show every entry.
    #[default]
    All,
    /// Show only errors.
    Errors,
    /// Show warnings and errors.
    Warnings,
    /// Show info, logs, commands and results.
    Info,
}

impl ConsoleFilter {
    /// Whether `level` passes this filter.
    #[must_use]
    pub const fn matches(self, level: ConsoleLevel) -> bool {
        match self {
            Self::All => true,
            Self::Errors => matches!(level, ConsoleLevel::Error),
            Self::Warnings => matches!(level, ConsoleLevel::Warn | ConsoleLevel::Error),
            Self::Info => matches!(
                level,
                ConsoleLevel::Log
                    | ConsoleLevel::Info
                    | ConsoleLevel::Command
                    | ConsoleLevel::Result
            ),
        }
    }
}

/// A single line in the Console panel.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConsoleEntry {
    /// Monotonic entry id.
    pub id: u64,
    /// Entry level or REPL kind.
    pub level: ConsoleLevel,
    /// Rendered message text.
    pub text: String,
    /// Optional source URL or filename.
    pub source: Option<String>,
    /// Optional 1-based line number.
    pub line: Option<u32>,
}

/// State of the Console tab.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ConsoleState {
    /// Retained console entries in chronological order.
    pub entries: Vec<ConsoleEntry>,
    /// Number of oldest entries dropped due to [`MAX_CONSOLE_ENTRIES`].
    pub dropped: u64,
    /// Next entry sequence id.
    next_id: u64,
    /// Level filter.
    pub filter: ConsoleFilter,
    /// Case-insensitive text filter.
    pub search_query: String,
    /// Current REPL prompt draft.
    pub input: String,
    /// Previously submitted REPL expressions.
    pub history: Vec<String>,
    /// Current cursor into [`Self::history`] (`None` = editing fresh input).
    history_index: Option<usize>,
}

/// Resource category shown in the Network tab.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum NetworkResourceKind {
    /// Main or subframe HTML document.
    Document,
    /// CSS stylesheet.
    Stylesheet,
    /// JavaScript module or classic script.
    Script,
    /// Image resource.
    Image,
    /// `fetch()` / `XMLHttpRequest` request.
    Fetch,
    /// Web font.
    Font,
    /// Other or unclassified resource.
    #[default]
    Other,
}

impl NetworkResourceKind {
    /// Short display label for the Network table.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Document => "Doc",
            Self::Stylesheet => "CSS",
            Self::Script => "JS",
            Self::Image => "Img",
            Self::Fetch => "Fetch",
            Self::Font => "Font",
            Self::Other => "Other",
        }
    }
}

/// One captured network request/response in the Network tab.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NetworkEntry {
    /// Monotonic request id.
    pub id: u64,
    /// HTTP method (`GET`, `POST`, ...).
    pub method: String,
    /// Request URL with any embedded userinfo redacted via [`redact::url`].
    pub url: String,
    /// HTTP status code (0 for network failure or blocked request).
    pub status: u16,
    /// MIME media type (for example, `"text/html"`, `"application/json"`).
    pub mime_type: String,
    /// Classified resource kind.
    pub kind: NetworkResourceKind,
    /// Encoded transfer size in bytes.
    pub encoded_bytes: u64,
    /// Elapsed time in milliseconds.
    pub duration_ms: u32,
    /// Request headers with credential values redacted.
    pub request_headers: Vec<(String, String)>,
    /// Response headers with credential values redacted.
    pub response_headers: Vec<(String, String)>,
}

/// State of the Network tab.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct NetworkState {
    /// Captured requests in start order.
    pub entries: Vec<NetworkEntry>,
    /// Count of entries dropped due to [`MAX_NETWORK_ENTRIES`].
    pub dropped: u64,
    /// Next monotonic request id.
    next_id: u64,
    /// Optional resource-kind filter.
    pub kind_filter: Option<NetworkResourceKind>,
    /// Case-insensitive URL/MIME search filter.
    pub search_query: String,
    /// Keep entries across top-level navigations when true.
    pub preserve_log: bool,
    /// Currently selected request id for the headers inspector.
    pub selected_id: Option<u64>,
}

/// Language / type of a file in the Sources tab.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SourceKind {
    /// HTML document source.
    Html,
    /// CSS stylesheet source.
    Css,
    /// JavaScript source.
    JavaScript,
    /// Other text resource.
    #[default]
    Other,
}

impl SourceKind {
    /// Short badge label for the file list.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Html => "HTML",
            Self::Css => "CSS",
            Self::JavaScript => "JS",
            Self::Other => "TEXT",
        }
    }
}

/// One loaded source resource viewable in the Sources tab.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SourceFile {
    /// Resource URL or label.
    pub url: String,
    /// Resource kind.
    pub kind: SourceKind,
    /// Full source text.
    pub content: String,
}

/// A line breakpoint set in the Sources tab.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Breakpoint {
    /// Unique breakpoint identifier.
    pub id: u64,
    /// Source URL.
    pub url: String,
    /// 1-based line number.
    pub line: u32,
    /// Whether this breakpoint is enabled.
    pub enabled: bool,
}

/// Current debugger pause location displayed in the Sources tab.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PauseLocation {
    /// Source URL.
    pub url: String,
    /// 1-based line number.
    pub line: u32,
    /// 1-based column number.
    pub column: u32,
    /// Enclosing function name (or `"(anonymous)"`).
    pub function_name: String,
}

/// State of the Sources tab.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SourcesState {
    /// Loaded source files.
    pub files: Vec<SourceFile>,
    /// Currently selected source URL.
    pub selected_url: Option<String>,
    /// Registered breakpoints.
    pub breakpoints: Vec<Breakpoint>,
    /// Next breakpoint id.
    next_breakpoint_id: u64,
    /// Current debugger pause state, if paused.
    pub paused_at: Option<PauseLocation>,
    /// In-source search query.
    pub search_query: String,
}

/// Complete state of Rustic's in-window Developer Tools panel.
#[derive(Clone, Debug, PartialEq)]
pub struct DevToolsPanelState {
    /// Whether the DevTools panel is open.
    pub open: bool,
    /// Dock placement (`Bottom`, `Right`, or `Detached`).
    pub dock: DockSide,
    /// Active top-level tab.
    pub active_tab: DevToolsTab,
    /// Drawer height in CSS pixels when bottom-docked.
    pub height_px: u32,
    /// Drawer width in CSS pixels when right-docked.
    pub width_px: u32,
    /// Inspected page URL.
    pub page_url: String,
    /// Elements / Inspect Element tab state.
    pub elements: ElementsState,
    /// Console tab state.
    pub console: ConsoleState,
    /// Network tab state.
    pub network: NetworkState,
    /// Sources tab state.
    pub sources: SourcesState,
}

impl Default for DevToolsPanelState {
    fn default() -> Self {
        Self {
            open: false,
            dock: DockSide::Bottom,
            active_tab: DevToolsTab::Elements,
            height_px: 320,
            width_px: 440,
            page_url: String::new(),
            elements: ElementsState::default(),
            console: ConsoleState::default(),
            network: NetworkState::default(),
            sources: SourcesState::default(),
        }
    }
}

impl DevToolsPanelState {
    /// Create a closed DevTools panel bound to `page_url`.
    #[must_use]
    pub fn new(page_url: impl Into<String>) -> Self {
        Self {
            page_url: redact::url(&page_url.into()),
            ..Self::default()
        }
    }

    /// Toggle the DevTools drawer open or closed (F12 / Ctrl+Shift+I).
    pub fn toggle(&mut self) {
        self.open = !self.open;
    }

    /// Open the DevTools drawer and switch directly to `tab`.
    pub fn open_tab(&mut self, tab: DevToolsTab) {
        self.open = true;
        self.active_tab = tab;
    }

    /// Cycle dock side (`Bottom` -> `Right` -> `Detached`).
    pub fn cycle_dock(&mut self) {
        self.dock = self.dock.cycle();
    }

    /// Open DevTools on the Elements tab and select `node_id` (context menu
    /// "Inspect element").
    pub fn inspect_node(&mut self, node_id: u64) {
        self.open = true;
        self.active_tab = DevToolsTab::Elements;
        self.elements.selected_node_id = Some(node_id);
    }

    /// Toggle whether `node_id` is expanded in the Elements tree.
    pub fn toggle_node_expanded(&mut self, node_id: u64) -> bool {
        if let Some(node) = self
            .elements
            .nodes
            .iter_mut()
            .find(|n| n.node_id == node_id)
        {
            node.expanded = !node.expanded;
            return node.expanded;
        }
        false
    }

    /// Update or insert an attribute on a node in the Elements snapshot.
    pub fn set_node_attribute(&mut self, node_id: u64, name: &str, value: &str) -> bool {
        let Some(node) = self
            .elements
            .nodes
            .iter_mut()
            .find(|n| n.node_id == node_id)
        else {
            return false;
        };
        if let Some((_, existing)) = node.attributes.iter_mut().find(|(k, _)| k == name) {
            *existing = value.to_owned();
        } else {
            node.attributes.push((name.to_owned(), value.to_owned()));
        }
        if name.eq_ignore_ascii_case("id") {
            node.id_attr = (!value.is_empty()).then(|| value.to_owned());
        } else if name.eq_ignore_ascii_case("class") {
            node.classes = value.split_whitespace().map(str::to_owned).collect();
        }
        true
    }

    /// Append a console entry, enforcing [`MAX_CONSOLE_ENTRIES`].
    pub fn log_console(
        &mut self,
        level: ConsoleLevel,
        text: impl Into<String>,
        source: Option<String>,
        line: Option<u32>,
    ) -> u64 {
        self.console.next_id += 1;
        let id = self.console.next_id;
        if self.console.entries.len() >= MAX_CONSOLE_ENTRIES {
            self.console.entries.remove(0);
            self.console.dropped += 1;
        }
        self.console.entries.push(ConsoleEntry {
            id,
            level,
            text: text.into(),
            source: source.map(|s| redact::url(&s)),
            line,
        });
        id
    }

    /// Return console entries matching the active [`ConsoleFilter`] and search query.
    #[must_use]
    pub fn filtered_console_entries(&self) -> Vec<&ConsoleEntry> {
        let needle = self.console.search_query.trim().to_ascii_lowercase();
        self.console
            .entries
            .iter()
            .filter(|entry| {
                self.console.filter.matches(entry.level)
                    && (needle.is_empty() || entry.text.to_ascii_lowercase().contains(&needle))
            })
            .collect()
    }

    /// Clear all retained console entries.
    pub fn clear_console(&mut self) {
        self.console.entries.clear();
        self.console.dropped = 0;
    }

    /// Record a submitted REPL command into bounded history.
    pub fn push_console_history(&mut self, expr: &str) {
        let trimmed = expr.trim();
        if trimmed.is_empty() {
            return;
        }
        if self.console.history.last().map(String::as_str) != Some(trimmed) {
            if self.console.history.len() >= MAX_CONSOLE_HISTORY {
                self.console.history.remove(0);
            }
            self.console.history.push(trimmed.to_owned());
        }
        self.console.history_index = None;
    }

    /// Step backward (Up arrow) through REPL command history.
    pub fn recall_prev_history(&mut self) -> Option<&str> {
        if self.console.history.is_empty() {
            return None;
        }
        let next_idx = match self.console.history_index {
            None => self.console.history.len() - 1,
            Some(0) => 0,
            Some(i) => i - 1,
        };
        self.console.history_index = Some(next_idx);
        let entry = self.console.history[next_idx].clone();
        self.console.input = entry;
        Some(self.console.input.as_str())
    }

    /// Step forward (Down arrow) through REPL command history.
    pub fn recall_next_history(&mut self) -> Option<&str> {
        let idx = self.console.history_index?;
        if idx + 1 >= self.console.history.len() {
            self.console.history_index = None;
            self.console.input.clear();
            return Some("");
        }
        let next_idx = idx + 1;
        self.console.history_index = Some(next_idx);
        self.console.input = self.console.history[next_idx].clone();
        Some(self.console.input.as_str())
    }

    /// Record a network request/response with URL userinfo and sensitive
    /// headers automatically redacted via [`redact`].
    pub fn record_network(&mut self, mut entry: NetworkEntry) -> u64 {
        self.network.next_id += 1;
        entry.id = self.network.next_id;
        entry.url = redact::url(&entry.url);
        entry.request_headers = entry
            .request_headers
            .into_iter()
            .map(|(k, v)| {
                let redacted = redact::header_value(&k, &v).to_owned();
                (k, redacted)
            })
            .collect();
        entry.response_headers = entry
            .response_headers
            .into_iter()
            .map(|(k, v)| {
                let redacted = redact::header_value(&k, &v).to_owned();
                (k, redacted)
            })
            .collect();

        if self.network.entries.len() >= MAX_NETWORK_ENTRIES {
            self.network.entries.remove(0);
            self.network.dropped += 1;
        }
        let id = entry.id;
        self.network.entries.push(entry);
        if self.network.selected_id.is_none() {
            self.network.selected_id = Some(id);
        }
        id
    }

    /// Return network entries matching the active resource-kind and text filters.
    #[must_use]
    pub fn filtered_network_entries(&self) -> Vec<&NetworkEntry> {
        let needle = self.network.search_query.trim().to_ascii_lowercase();
        self.network
            .entries
            .iter()
            .filter(|entry| {
                self.network
                    .kind_filter
                    .is_none_or(|kind| entry.kind == kind)
                    && (needle.is_empty()
                        || entry.url.to_ascii_lowercase().contains(&needle)
                        || entry.mime_type.to_ascii_lowercase().contains(&needle)
                        || entry.method.to_ascii_lowercase().contains(&needle))
            })
            .collect()
    }

    /// Return `(matching_request_count, total_encoded_bytes)` for filtered requests.
    #[must_use]
    pub fn network_summary(&self) -> (usize, u64) {
        let filtered = self.filtered_network_entries();
        let bytes = filtered.iter().map(|e| e.encoded_bytes).sum();
        (filtered.len(), bytes)
    }

    /// Clear captured network requests.
    pub fn clear_network(&mut self) {
        self.network.entries.clear();
        self.network.dropped = 0;
        self.network.selected_id = None;
    }

    /// Update state for a top-level navigation to `new_url`. Clears network
    /// logs unless `preserve_log` is enabled.
    pub fn on_navigation(&mut self, new_url: &str) {
        self.page_url = redact::url(new_url);
        if !self.network.preserve_log {
            self.clear_network();
        }
        self.sources.paused_at = None;
    }

    /// Add or replace a loaded resource in the Sources tab (URL redacted).
    pub fn add_source(
        &mut self,
        url: impl Into<String>,
        kind: SourceKind,
        content: impl Into<String>,
    ) {
        let url = redact::url(&url.into());
        let content = content.into();
        if let Some(existing) = self.sources.files.iter_mut().find(|f| f.url == url) {
            existing.kind = kind;
            existing.content = content;
        } else {
            if self.sources.files.len() >= MAX_SOURCE_FILES {
                self.sources.files.remove(0);
            }
            self.sources.files.push(SourceFile {
                url: url.clone(),
                kind,
                content,
            });
        }
        if self.sources.selected_url.is_none() {
            self.sources.selected_url = Some(url);
        }
    }

    /// Select a loaded source file by URL.
    pub fn select_source(&mut self, url: &str) -> bool {
        let clean = redact::url(url);
        if self.sources.files.iter().any(|f| f.url == clean) {
            self.sources.selected_url = Some(clean);
            true
        } else {
            false
        }
    }

    /// Toggle a 1-based line breakpoint on `url`. Returns `true` if added,
    /// `false` if removed (or if `line == 0` / capacity exceeded).
    pub fn toggle_breakpoint(&mut self, url: &str, line: u32) -> bool {
        if line == 0 {
            return false;
        }
        let clean = redact::url(url);
        if let Some(pos) = self
            .sources
            .breakpoints
            .iter()
            .position(|bp| bp.url == clean && bp.line == line)
        {
            self.sources.breakpoints.remove(pos);
            return false;
        }
        if self.sources.breakpoints.len() >= MAX_BREAKPOINTS {
            return false;
        }
        self.sources.next_breakpoint_id += 1;
        self.sources.breakpoints.push(Breakpoint {
            id: self.sources.next_breakpoint_id,
            url: clean,
            line,
            enabled: true,
        });
        true
    }

    /// Return all breakpoints registered for `url`.
    #[must_use]
    pub fn breakpoints_for(&self, url: &str) -> Vec<&Breakpoint> {
        let clean = redact::url(url);
        self.sources
            .breakpoints
            .iter()
            .filter(|bp| bp.url == clean)
            .collect()
    }

    /// Case-insensitive search across all loaded source files, returning
    /// `(url, 1-based line, trimmed line snippet)`.
    #[must_use]
    pub fn search_sources(&self, query: &str) -> Vec<(String, u32, String)> {
        let needle = query.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return Vec::new();
        }
        let mut hits = Vec::new();
        for file in &self.sources.files {
            for (idx, line) in file.content.lines().enumerate() {
                if line.to_ascii_lowercase().contains(&needle) {
                    hits.push((file.url.clone(), (idx + 1) as u32, line.trim().to_owned()));
                    if hits.len() >= 256 {
                        return hits;
                    }
                }
            }
        }
        hits
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_credentials_and_manages_tabs_history_and_breakpoints() {
        let mut panel = DevToolsPanelState::new("https://alice:secret@example.org/app");
        assert_eq!(panel.page_url, "https://<redacted>@example.org/app");
        assert!(!panel.open);

        panel.inspect_node(42);
        assert!(panel.open);
        assert_eq!(panel.active_tab, DevToolsTab::Elements);
        assert_eq!(panel.elements.selected_node_id, Some(42));

        panel.cycle_dock();
        assert_eq!(panel.dock, DockSide::Right);

        // Console history + filtering.
        panel.log_console(ConsoleLevel::Log, "boot ok", Some("app.js".into()), Some(1));
        panel.log_console(
            ConsoleLevel::Error,
            "TypeError: x is undefined",
            Some("app.js".into()),
            Some(9),
        );
        panel.console.filter = ConsoleFilter::Errors;
        assert_eq!(panel.filtered_console_entries().len(), 1);
        panel.push_console_history("1 + 1");
        panel.push_console_history("document.title");
        assert_eq!(panel.recall_prev_history(), Some("document.title"));
        assert_eq!(panel.recall_prev_history(), Some("1 + 1"));
        assert_eq!(panel.recall_next_history(), Some("document.title"));

        // Network redaction + preserve log.
        panel.record_network(NetworkEntry {
            id: 0,
            method: "GET".into(),
            url: "https://bob:pw@api.example.org/v1".into(),
            status: 200,
            mime_type: "application/json".into(),
            kind: NetworkResourceKind::Fetch,
            encoded_bytes: 512,
            duration_ms: 14,
            request_headers: vec![
                ("Authorization".into(), "Bearer super-secret".into()),
                ("Accept".into(), "application/json".into()),
            ],
            response_headers: vec![("Set-Cookie".into(), "sid=abc".into())],
        });
        let entry = &panel.network.entries[0];
        assert_eq!(entry.url, "https://<redacted>@api.example.org/v1");
        assert_eq!(entry.request_headers[0].1, redact::REDACTED);
        assert_eq!(entry.request_headers[1].1, "application/json");
        assert_eq!(entry.response_headers[0].1, redact::REDACTED);
        assert_eq!(panel.network_summary(), (1, 512));

        // Sources & breakpoints.
        panel.add_source(
            "https://example.org/app.js",
            SourceKind::JavaScript,
            "function main() {\n  return 42;\n}\n",
        );
        assert!(panel.toggle_breakpoint("https://example.org/app.js", 2));
        assert_eq!(panel.breakpoints_for("https://example.org/app.js").len(), 1);
        assert_eq!(panel.search_sources("return 42").len(), 1);
        assert!(!panel.toggle_breakpoint("https://example.org/app.js", 2));
        assert!(
            panel
                .breakpoints_for("https://example.org/app.js")
                .is_empty()
        );
    }
}
