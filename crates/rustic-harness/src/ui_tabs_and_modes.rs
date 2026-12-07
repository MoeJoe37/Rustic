//! Vertical tabs, essential tabs, compact sidebar bottom navigation, grouped
//! address bar suggestions, Compact Mode edge overlays, and minimalist New Tab
//! state (`ui-v1` U2: `sidebar.essential_tabs`, `sidebar.open_tabs`,
//! `sidebar.bottom_controls`, `toolbar.suggestions`, `modes.compact_mode`,
//! `newtab.composition`, `newtab.shortcuts_and_widgets`).

use crate::ui_shell::LayoutRect;

/// Recommended vertical tab row height in CSS px (`docs/UI_UX_SPEC.md` §5C: 38–42 px).
pub const VERTICAL_TAB_HEIGHT_PX: u32 = 40;
/// Default centered new-tab search field width in CSS px (`docs/UI_UX_SPEC.md` §9: 500–600 px).
pub const NEW_TAB_SEARCH_WIDTH_PX: u32 = 560;
/// Minimum new-tab search field width in CSS px.
pub const NEW_TAB_SEARCH_MIN_PX: u32 = 500;
/// Maximum new-tab search field width in CSS px.
pub const NEW_TAB_SEARCH_MAX_PX: u32 = 600;

/// One pinned/frequently accessed site in the sidebar's Essential Tabs section
/// (`sidebar.essential_tabs`, `docs/UI_UX_SPEC.md` §5B).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EssentialTab {
    /// Stable entry id.
    pub id: u64,
    /// Website URL.
    pub url: String,
    /// Favicon symbol or icon key.
    pub favicon: String,
    /// Optional short display title.
    pub title: Option<String>,
    /// Whether an unread/notification dot is displayed.
    pub has_notification: bool,
}

/// Dedicated Essential Tabs section displayed above regular vertical tabs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EssentialTabsBar {
    items: Vec<EssentialTab>,
    next_id: u64,
}

impl Default for EssentialTabsBar {
    fn default() -> Self {
        let examples = [
            ("https://www.youtube.com/", "play-square", "YouTube"),
            ("https://github.com/", "git-branch", "GitHub"),
            ("https://mail.google.com/", "mail", "Gmail"),
            ("https://drive.google.com/", "hard-drive", "Google Drive"),
            ("https://chatgpt.com/", "message-square", "ChatGPT"),
        ];
        let mut items = Vec::new();
        for (idx, (url, icon, title)) in examples.into_iter().enumerate() {
            items.push(EssentialTab {
                id: (idx + 1) as u64,
                url: url.to_owned(),
                favicon: icon.to_owned(),
                title: Some(title.to_owned()),
                has_notification: false,
            });
        }
        Self { items, next_id: 6 }
    }
}

impl EssentialTabsBar {
    /// Maximum essential tabs allowed before refusing additions.
    pub const MAX_ITEMS: usize = 12;

    /// All essential tabs in display order.
    #[must_use]
    pub fn items(&self) -> &[EssentialTab] {
        &self.items
    }

    /// Pin a new essential tab.
    pub fn pin(&mut self, url: &str, favicon: &str, title: Option<&str>) -> Option<u64> {
        if self.items.len() >= Self::MAX_ITEMS || url.trim().is_empty() {
            return None;
        }
        let id = self.next_id;
        self.next_id += 1;
        self.items.push(EssentialTab {
            id,
            url: url.trim().to_owned(),
            favicon: favicon.to_owned(),
            title: title.map(|t| t.trim().to_owned()),
            has_notification: false,
        });
        Some(id)
    }

    /// Unpin an essential tab by id.
    pub fn unpin(&mut self, id: u64) -> bool {
        let before = self.items.len();
        self.items.retain(|t| t.id != id);
        self.items.len() < before
    }

    /// Update the subtle notification indicator for `id`.
    pub fn set_notification(&mut self, id: u64, active: bool) -> bool {
        if let Some(item) = self.items.iter_mut().find(|t| t.id == id) {
            item.has_notification = active;
            return true;
        }
        false
    }
}

/// Visual state of a vertical open tab (`docs/UI_UX_SPEC.md` §5C).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VerticalTabVisualState {
    /// Transparent background, secondary text.
    Normal,
    /// Subtle charcoal hover background.
    Hovered,
    /// Distinguishable active tab background and brighter primary text.
    Active,
    /// Small audio-muted indicator.
    Muted,
    /// Subtle loading indicator.
    Loading,
    /// Small unresponsive warning indicator.
    Unresponsive,
}

/// One open tab in the vertical sidebar (`sidebar.open_tabs`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VerticalTab {
    /// Stable tab id.
    pub id: u64,
    /// Owning workspace id.
    pub workspace_id: u64,
    /// Favicon icon key or URL.
    pub favicon: String,
    /// Full page title.
    pub title: String,
    /// Committed URL.
    pub url: String,
    /// Whether this tab is currently active.
    pub active: bool,
    /// Whether the pointer is hovering over this tab row.
    pub hovered: bool,
    /// Whether the page is loading.
    pub loading: bool,
    /// Whether the page is producing audio.
    pub audible: bool,
    /// Whether audio is muted.
    pub muted: bool,
    /// Whether the renderer is unresponsive.
    pub unresponsive: bool,
}

impl VerticalTab {
    /// Primary visual state in priority order.
    #[must_use]
    pub const fn visual_state(&self) -> VerticalTabVisualState {
        if self.unresponsive {
            VerticalTabVisualState::Unresponsive
        } else if self.loading {
            VerticalTabVisualState::Loading
        } else if self.muted {
            VerticalTabVisualState::Muted
        } else if self.active {
            VerticalTabVisualState::Active
        } else if self.hovered {
            VerticalTabVisualState::Hovered
        } else {
            VerticalTabVisualState::Normal
        }
    }

    /// Close button appears on hover or active tab to avoid visual noise.
    #[must_use]
    pub const fn show_close_button(&self) -> bool {
        self.hovered || self.active
    }

    /// Smartly truncate long titles to at most `max_chars` characters with an
    /// ellipsis (`…`).
    #[must_use]
    pub fn truncated_title(&self, max_chars: usize) -> String {
        let count = self.title.chars().count();
        if max_chars < 2 || count <= max_chars {
            return self.title.clone();
        }
        let mut out: String = self.title.chars().take(max_chars - 1).collect();
        while out.ends_with(' ') {
            out.pop();
        }
        out.push('…');
        out
    }
}

/// Vertical open tab list (`sidebar.open_tabs`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct VerticalTabList {
    tabs: Vec<VerticalTab>,
    next_id: u64,
}

impl VerticalTabList {
    /// Open a new tab in `workspace_id` and return its id.
    pub fn open(&mut self, workspace_id: u64, title: &str, url: &str, favicon: &str) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        for tab in &mut self.tabs {
            if tab.workspace_id == workspace_id {
                tab.active = false;
            }
        }
        self.tabs.push(VerticalTab {
            id,
            workspace_id,
            favicon: favicon.to_owned(),
            title: title.to_owned(),
            url: url.to_owned(),
            active: true,
            hovered: false,
            loading: false,
            audible: false,
            muted: false,
            unresponsive: false,
        });
        id
    }

    /// Select tab `id` as active within its workspace.
    pub fn select(&mut self, id: u64) -> bool {
        let Some(ws) = self
            .tabs
            .iter()
            .find(|t| t.id == id)
            .map(|t| t.workspace_id)
        else {
            return false;
        };
        for tab in &mut self.tabs {
            if tab.workspace_id == ws {
                tab.active = tab.id == id;
            }
        }
        true
    }

    /// Close tab `id`, activating a neighbor if it was active.
    pub fn close(&mut self, id: u64) -> bool {
        let Some(pos) = self.tabs.iter().position(|t| t.id == id) else {
            return false;
        };
        let removed = self.tabs.remove(pos);
        if removed.active {
            if let Some(next) = self
                .tabs
                .iter_mut()
                .find(|t| t.workspace_id == removed.workspace_id)
            {
                next.active = true;
            }
        }
        true
    }

    /// Update hovered tab id (only one row hovered at a time).
    pub fn set_hovered(&mut self, id: Option<u64>) {
        for tab in &mut self.tabs {
            tab.hovered = Some(tab.id) == id;
        }
    }

    /// Look up a mutable tab by id.
    pub fn get_mut(&mut self, id: u64) -> Option<&mut VerticalTab> {
        self.tabs.iter_mut().find(|t| t.id == id)
    }

    /// Tabs belonging to `workspace_id` in vertical order.
    #[must_use]
    pub fn tabs_in_workspace(&self, workspace_id: u64) -> Vec<&VerticalTab> {
        self.tabs
            .iter()
            .filter(|t| t.workspace_id == workspace_id)
            .collect()
    }
}

/// Compact secondary navigation controls pinned to the bottom of the sidebar
/// (`sidebar.bottom_controls`, `docs/UI_UX_SPEC.md` §5D).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum SidebarBottomControl {
    /// Bookmarks manager.
    Bookmarks,
    /// Browsing history.
    History,
    /// Downloads list.
    Downloads,
    /// Extensions manager.
    Extensions,
    /// Browser settings.
    Settings,
}

impl SidebarBottomControl {
    /// All 5 bottom controls in spec order.
    pub const ALL: [Self; 5] = [
        Self::Bookmarks,
        Self::History,
        Self::Downloads,
        Self::Extensions,
        Self::Settings,
    ];

    /// Accessible label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Bookmarks => "Bookmarks",
            Self::History => "History",
            Self::Downloads => "Downloads",
            Self::Extensions => "Extensions",
            Self::Settings => "Settings",
        }
    }

    /// Consistent Lucide-style line icon name.
    #[must_use]
    pub const fn icon_name(self) -> &'static str {
        match self {
            Self::Bookmarks => "bookmark",
            Self::History => "clock",
            Self::Downloads => "download",
            Self::Extensions => "puzzle",
            Self::Settings => "settings",
        }
    }
}

/// Logical grouping inside the cohesive address-bar suggestion dropdown
/// (`toolbar.suggestions`, `docs/UI_UX_SPEC.md` §7).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum SuggestionGroup {
    /// Search engine queries.
    Search,
    /// Recent browsing history.
    History,
    /// Saved bookmarks.
    Bookmarks,
    /// Already open tabs (switch-to-tab).
    OpenTabs,
    /// Browser commands / quick actions.
    Actions,
}

impl SuggestionGroup {
    /// All 5 groups in display order.
    pub const ALL: [Self; 5] = [
        Self::Search,
        Self::History,
        Self::Bookmarks,
        Self::OpenTabs,
        Self::Actions,
    ];

    /// Group section heading.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Search => "Search suggestions",
            Self::History => "Browsing history",
            Self::Bookmarks => "Bookmarks",
            Self::OpenTabs => "Open tabs",
            Self::Actions => "Browser actions",
        }
    }
}

/// Single entry inside the cohesive suggestion dropdown.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AddressSuggestion {
    /// Logical group.
    pub group: SuggestionGroup,
    /// Consistent line icon name.
    pub icon: String,
    /// Primary label.
    pub title: String,
    /// Secondary URL or description.
    pub description: String,
    /// Optional right-aligned keyboard shortcut hint.
    pub shortcut: Option<String>,
}

/// Single cohesive suggestion dropdown panel with keyboard navigation.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AddressSuggestionDropdown {
    /// Whether the dropdown is visible.
    pub open: bool,
    items: Vec<AddressSuggestion>,
    selected_index: Option<usize>,
}

impl AddressSuggestionDropdown {
    /// Populate the dropdown with grouped items sorted cleanly in
    /// [`SuggestionGroup::ALL`] order.
    pub fn set_items(&mut self, mut items: Vec<AddressSuggestion>) {
        items.sort_by_key(|item| item.group);
        self.items = items;
        self.open = !self.items.is_empty();
        self.selected_index = (!self.items.is_empty()).then_some(0);
    }

    /// Close and clear suggestions.
    pub fn close(&mut self) {
        self.open = false;
        self.items.clear();
        self.selected_index = None;
    }

    /// All suggestions in grouped order.
    #[must_use]
    pub fn items(&self) -> &[AddressSuggestion] {
        &self.items
    }

    /// Currently highlighted suggestion.
    #[must_use]
    pub fn selected(&self) -> Option<&AddressSuggestion> {
        self.selected_index.and_then(|i| self.items.get(i))
    }

    /// Move selection down, wrapping around.
    pub fn select_next(&mut self) {
        if self.items.is_empty() {
            return;
        }
        self.selected_index = Some(match self.selected_index {
            None => 0,
            Some(i) => (i + 1) % self.items.len(),
        });
    }

    /// Move selection up, wrapping around.
    pub fn select_prev(&mut self) {
        if self.items.is_empty() {
            return;
        }
        self.selected_index = Some(match self.selected_index {
            None | Some(0) => self.items.len() - 1,
            Some(i) => i - 1,
        });
    }
}

/// Zen-inspired Compact Mode state (`modes.compact_mode`, `docs/UI_UX_SPEC.md` §8).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CompactModeState {
    /// Whether Compact Mode is enabled (hides sidebar & minimizes toolbar).
    pub enabled: bool,
    /// Screen-edge trigger band in CSS px for revealing floating overlays.
    pub edge_trigger_px: u32,
    /// Whether the floating sidebar overlay is currently revealed.
    pub sidebar_overlay_visible: bool,
    /// Whether the floating toolbar overlay is currently revealed.
    pub toolbar_overlay_visible: bool,
}

impl Default for CompactModeState {
    fn default() -> Self {
        Self {
            enabled: false,
            edge_trigger_px: 12,
            sidebar_overlay_visible: false,
            toolbar_overlay_visible: false,
        }
    }
}

impl CompactModeState {
    /// Toggle Compact Mode on or off.
    pub fn toggle(&mut self) {
        self.enabled = !self.enabled;
        if !self.enabled {
            self.sidebar_overlay_visible = false;
            self.toolbar_overlay_visible = false;
        }
    }

    /// Update overlay visibility based on pointer position `(x, y)` in CSS px.
    /// Overlays reveal when approaching the left/top edge and stay open while
    /// the pointer remains within the overlay footprint.
    pub fn on_pointer_move(
        &mut self,
        x: u32,
        y: u32,
        sidebar_width_px: u32,
        toolbar_height_px: u32,
    ) {
        if !self.enabled {
            self.sidebar_overlay_visible = false;
            self.toolbar_overlay_visible = false;
            return;
        }
        if x <= self.edge_trigger_px {
            self.sidebar_overlay_visible = true;
        } else if x > sidebar_width_px {
            self.sidebar_overlay_visible = false;
        }

        if y <= self.edge_trigger_px {
            self.toolbar_overlay_visible = true;
        } else if y > toolbar_height_px {
            self.toolbar_overlay_visible = false;
        }
    }

    /// Viewport rectangle when Compact Mode is active (100% of window area).
    #[must_use]
    pub const fn viewport_rect(&self, window_width: u32, window_height: u32) -> LayoutRect {
        LayoutRect {
            x: 0,
            y: 0,
            width: window_width,
            height: window_height,
        }
    }
}

/// Restrained website shortcut on the minimalist New Tab page
/// (`newtab.shortcuts_and_widgets`, `docs/UI_UX_SPEC.md` §9).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NewTabShortcut {
    /// Short readable title.
    pub title: String,
    /// Target URL.
    pub url: String,
    /// Consistent favicon glyph/key.
    pub favicon: String,
}

/// Optional New Tab widgets — disabled by default to prevent dashboard clutter.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum NewTabWidget {
    /// Minimal weather summary.
    Weather,
    /// Recent pages list.
    RecentPages,
    /// Quick bookmarks strip.
    Bookmarks,
}

/// Minimalist New Tab page configuration (`newtab.composition`,
/// `newtab.shortcuts_and_widgets`, `docs/UI_UX_SPEC.md` §9).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NewTabConfig {
    /// Show small browser logo above the centered search field.
    pub show_logo: bool,
    /// Optional subtle date and time display.
    pub show_clock: bool,
    /// Centered search field width clamped to `500..=600 px`.
    pub search_width_px: u32,
    /// Restrained website shortcuts (6–8 recommended, max 8).
    pub shortcuts: Vec<NewTabShortcut>,
    /// Optional widgets (empty/off by default).
    pub enabled_widgets: Vec<NewTabWidget>,
}

impl Default for NewTabConfig {
    fn default() -> Self {
        let defaults = [
            ("GitHub", "https://github.com/", "git-branch"),
            ("Docs", "https://docs.rs/", "book-open"),
            ("Rust", "https://www.rust-lang.org/", "code"),
            ("MDN", "https://developer.mozilla.org/", "globe"),
            ("Wikipedia", "https://www.wikipedia.org/", "book"),
            ("YouTube", "https://www.youtube.com/", "play-square"),
        ];
        Self {
            show_logo: true,
            show_clock: true,
            search_width_px: NEW_TAB_SEARCH_WIDTH_PX,
            shortcuts: defaults
                .into_iter()
                .map(|(title, url, favicon)| NewTabShortcut {
                    title: title.to_owned(),
                    url: url.to_owned(),
                    favicon: favicon.to_owned(),
                })
                .collect(),
            enabled_widgets: Vec::new(),
        }
    }
}

impl NewTabConfig {
    /// Set centered search width clamped to the spec range (`500..=600 px`).
    pub fn set_search_width(&mut self, width_px: u32) {
        self.search_width_px = width_px.clamp(NEW_TAB_SEARCH_MIN_PX, NEW_TAB_SEARCH_MAX_PX);
    }

    /// Add a shortcut (capped at 8 to keep the New Tab page restrained).
    pub fn add_shortcut(&mut self, title: &str, url: &str, favicon: &str) -> bool {
        if self.shortcuts.len() >= 8 || title.trim().is_empty() || url.trim().is_empty() {
            return false;
        }
        self.shortcuts.push(NewTabShortcut {
            title: title.trim().to_owned(),
            url: url.trim().to_owned(),
            favicon: favicon.to_owned(),
        });
        true
    }

    /// Toggle an optional widget on or off.
    pub fn toggle_widget(&mut self, widget: NewTabWidget) -> bool {
        if let Some(pos) = self.enabled_widgets.iter().position(|w| *w == widget) {
            self.enabled_widgets.remove(pos);
            false
        } else {
            self.enabled_widgets.push(widget);
            true
        }
    }
}
