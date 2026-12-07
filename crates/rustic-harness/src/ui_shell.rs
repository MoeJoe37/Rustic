//! Core desktop browser shell layout, vertical sidebar, workspaces, compact
//! navigation toolbar and centered address bar (`ui-v1` U1:
//! `modes.desktop_proportions`, `sidebar.layout_and_collapse`,
//! `sidebar.workspaces`, `toolbar.nav_controls`, `toolbar.address_bar`).

use crate::tokens::Rgb;

/// Minimum expanded sidebar width in CSS px (`docs/UI_UX_SPEC.md` §5).
pub const SIDEBAR_EXPANDED_MIN_PX: u32 = 240;
/// Default expanded sidebar width in CSS px.
pub const SIDEBAR_EXPANDED_DEFAULT_PX: u32 = 250;
/// Maximum expanded sidebar width in CSS px.
pub const SIDEBAR_EXPANDED_MAX_PX: u32 = 260;

/// Minimum collapsed icon-only sidebar width in CSS px (`docs/UI_UX_SPEC.md` §5).
pub const SIDEBAR_COLLAPSED_MIN_PX: u32 = 58;
/// Default collapsed icon-only sidebar width in CSS px.
pub const SIDEBAR_COLLAPSED_DEFAULT_PX: u32 = 64;
/// Maximum collapsed icon-only sidebar width in CSS px.
pub const SIDEBAR_COLLAPSED_MAX_PX: u32 = 68;

/// Default sidebar collapse/expand animation duration in ms (spec: 180–240 ms).
pub const SIDEBAR_TRANSITION_MS: u32 = 200;

/// Compact top navigation toolbar height in CSS px.
pub const TOOLBAR_HEIGHT_PX: u32 = 48;
/// Centered address bar height in CSS px (spec: 38–42 px).
pub const ADDRESS_BAR_HEIGHT_PX: u32 = 40;
/// Centered address bar border radius in CSS px (spec: 10–14 px).
pub const ADDRESS_BAR_RADIUS_PX: u32 = 12;
/// Compact toolbar icon button size in CSS px.
pub const TOOLBAR_BUTTON_PX: u32 = 32;

/// Axis-aligned rectangle in CSS pixels.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LayoutRect {
    /// Left X coordinate.
    pub x: u32,
    /// Top Y coordinate.
    pub y: u32,
    /// Width in CSS px.
    pub width: u32,
    /// Height in CSS px.
    pub height: u32,
}

impl LayoutRect {
    /// Area in square CSS pixels.
    #[must_use]
    pub const fn area(self) -> u64 {
        self.width as u64 * self.height as u64
    }
}

/// Computed three-area desktop layout: left sidebar, top navigation toolbar,
/// and dominant web viewport (`docs/UI_UX_SPEC.md` §4).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DesktopLayoutMetrics {
    /// Window width in CSS px.
    pub window_width: u32,
    /// Window height in CSS px.
    pub window_height: u32,
    /// Left vertical sidebar rectangle.
    pub sidebar: LayoutRect,
    /// Top compact navigation toolbar rectangle.
    pub toolbar: LayoutRect,
    /// Main web content viewport rectangle.
    pub viewport: LayoutRect,
    /// Centered address bar rectangle inside [`Self::toolbar`].
    pub address_bar: LayoutRect,
}

impl DesktopLayoutMetrics {
    /// Compute balanced desktop shell geometry for `(window_width, window_height)`.
    #[must_use]
    pub fn compute(window_width: u32, window_height: u32, sidebar: &SidebarState) -> Self {
        let w = window_width.max(320);
        let h = window_height.max(240);
        let sb_w = sidebar.current_width().min(w / 2);
        let tb_h = TOOLBAR_HEIGHT_PX.min(h / 4);

        let sidebar_rect = LayoutRect {
            x: 0,
            y: 0,
            width: sb_w,
            height: h,
        };
        let main_w = w.saturating_sub(sb_w);
        let toolbar_rect = LayoutRect {
            x: sb_w,
            y: 0,
            width: main_w,
            height: tb_h,
        };
        let viewport_rect = LayoutRect {
            x: sb_w,
            y: tb_h,
            width: main_w,
            height: h.saturating_sub(tb_h),
        };

        // Reserve compact left nav (3 buttons) and right controls (up to 5 buttons)
        // and center the address bar cleanly between them.
        let side_reserve = 148u32;
        let max_addr_w = main_w.saturating_sub(side_reserve * 2).max(160);
        let addr_w = max_addr_w.min(680);
        let addr_x = sb_w + main_w.saturating_sub(addr_w) / 2;
        let addr_y = tb_h.saturating_sub(ADDRESS_BAR_HEIGHT_PX) / 2;
        let address_bar = LayoutRect {
            x: addr_x,
            y: addr_y,
            width: addr_w,
            height: ADDRESS_BAR_HEIGHT_PX.min(tb_h),
        };

        Self {
            window_width: w,
            window_height: h,
            sidebar: sidebar_rect,
            toolbar: toolbar_rect,
            viewport: viewport_rect,
            address_bar,
        }
    }

    /// Fraction of the total window area allocated to the web viewport (`0.0..=1.0`).
    #[must_use]
    pub fn viewport_area_ratio(&self) -> f64 {
        let total = (self.window_width as u64 * self.window_height as u64).max(1);
        self.viewport.area() as f64 / total as f64
    }
}

/// Vertical sidebar state (`sidebar.layout_and_collapse`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SidebarState {
    /// Whether the sidebar is expanded (false = compact icon-only mode).
    pub expanded: bool,
    /// User-configured expanded width clamped to `240..=260 px`.
    pub expanded_width_px: u32,
    /// Collapsed icon-only width clamped to `58..=68 px`.
    pub collapsed_width_px: u32,
    /// Independent vertical scroll offset for the open tabs list in CSS px.
    pub tab_scroll_y: u32,
}

impl Default for SidebarState {
    fn default() -> Self {
        Self {
            expanded: true,
            expanded_width_px: SIDEBAR_EXPANDED_DEFAULT_PX,
            collapsed_width_px: SIDEBAR_COLLAPSED_DEFAULT_PX,
            tab_scroll_y: 0,
        }
    }
}

impl SidebarState {
    /// Current rendered width in CSS px.
    #[must_use]
    pub const fn current_width(&self) -> u32 {
        if self.expanded {
            self.expanded_width_px
        } else {
            self.collapsed_width_px
        }
    }

    /// Toggle between expanded and icon-only collapsed mode.
    pub fn toggle(&mut self) {
        self.expanded = !self.expanded;
    }

    /// Set expanded width clamped to the spec range (`240..=260 px`).
    pub fn set_expanded_width(&mut self, width_px: u32) {
        self.expanded_width_px = width_px.clamp(SIDEBAR_EXPANDED_MIN_PX, SIDEBAR_EXPANDED_MAX_PX);
    }

    /// Set collapsed width clamped to the spec range (`58..=68 px`).
    pub fn set_collapsed_width(&mut self, width_px: u32) {
        self.collapsed_width_px =
            width_px.clamp(SIDEBAR_COLLAPSED_MIN_PX, SIDEBAR_COLLAPSED_MAX_PX);
    }

    /// Transition duration in ms (`0` when `reduced_motion` is true).
    #[must_use]
    pub const fn transition_duration_ms(&self, reduced_motion: bool) -> u32 {
        if reduced_motion {
            0
        } else {
            SIDEBAR_TRANSITION_MS
        }
    }

    /// Whether hover tooltips should be shown on icon-only sidebar entries.
    #[must_use]
    pub const fn show_hover_tooltips(&self) -> bool {
        !self.expanded
    }

    /// Scroll the open-tabs section independently within `[0, max_scroll]`.
    pub fn scroll_tabs(&mut self, delta: i32, max_scroll: u32) {
        let next = (self.tab_scroll_y as i64 + i64::from(delta)).clamp(0, i64::from(max_scroll));
        self.tab_scroll_y = next as u32;
    }
}

/// Consistent line icon identifier for a workspace (`sidebar.workspaces`).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum WorkspaceIcon {
    /// Personal browsing (`user`).
    Home,
    /// Work (`briefcase`).
    Briefcase,
    /// Software development (`code`).
    Code,
    /// Research & reading (`book-open`).
    Book,
    /// Entertainment & media (`play`).
    Play,
    /// General / custom (`layers`).
    Layers,
}

impl WorkspaceIcon {
    /// Canonical Lucide-style icon name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Home => "home",
            Self::Briefcase => "briefcase",
            Self::Code => "code",
            Self::Book => "book-open",
            Self::Play => "play",
            Self::Layers => "layers",
        }
    }
}

/// One workspace organizing a focused set of tabs (`docs/UI_UX_SPEC.md` §5A).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Workspace {
    /// Stable workspace identifier.
    pub id: u64,
    /// Readable short name.
    pub name: String,
    /// Line icon.
    pub icon: WorkspaceIcon,
    /// Optional subtle accent indicator color.
    pub accent: Option<Rgb>,
    /// Open tab ids belonging to this workspace.
    pub tab_ids: Vec<u64>,
}

/// Compact workspace selector and manager (`sidebar.workspaces`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkspaceManager {
    workspaces: Vec<Workspace>,
    active_id: u64,
    next_id: u64,
    /// Whether the compact workspace management popover is open.
    pub management_menu_open: bool,
}

impl Default for WorkspaceManager {
    fn default() -> Self {
        let defaults = [
            (1, "Personal", WorkspaceIcon::Home, None),
            (
                2,
                "Work",
                WorkspaceIcon::Briefcase,
                Some(Rgb::hex(0x3B82F6)),
            ),
            (
                3,
                "Development",
                WorkspaceIcon::Code,
                Some(Rgb::hex(0x10B981)),
            ),
            (4, "Research", WorkspaceIcon::Book, Some(Rgb::hex(0x8B5CF6))),
            (
                5,
                "Entertainment",
                WorkspaceIcon::Play,
                Some(Rgb::hex(0xF59E0B)),
            ),
        ];
        let workspaces = defaults
            .into_iter()
            .map(|(id, name, icon, accent)| Workspace {
                id,
                name: name.to_owned(),
                icon,
                accent,
                tab_ids: Vec::new(),
            })
            .collect();
        Self {
            workspaces,
            active_id: 1,
            next_id: 6,
            management_menu_open: false,
        }
    }
}

impl WorkspaceManager {
    /// All configured workspaces in display order.
    #[must_use]
    pub fn workspaces(&self) -> &[Workspace] {
        &self.workspaces
    }

    /// Currently selected workspace.
    #[must_use]
    pub fn active(&self) -> &Workspace {
        self.workspaces
            .iter()
            .find(|w| w.id == self.active_id)
            .unwrap_or(&self.workspaces[0])
    }

    /// Switch to workspace `id`. Returns `true` if it exists.
    pub fn switch_to(&mut self, id: u64) -> bool {
        if self.workspaces.iter().any(|w| w.id == id) {
            self.active_id = id;
            true
        } else {
            false
        }
    }

    /// Cycle to the next workspace.
    pub fn switch_next(&mut self) -> u64 {
        let pos = self
            .workspaces
            .iter()
            .position(|w| w.id == self.active_id)
            .unwrap_or(0);
        let next = (pos + 1) % self.workspaces.len();
        self.active_id = self.workspaces[next].id;
        self.active_id
    }

    /// Cycle to the previous workspace.
    pub fn switch_prev(&mut self) -> u64 {
        let pos = self
            .workspaces
            .iter()
            .position(|w| w.id == self.active_id)
            .unwrap_or(0);
        let prev = if pos == 0 {
            self.workspaces.len() - 1
        } else {
            pos - 1
        };
        self.active_id = self.workspaces[prev].id;
        self.active_id
    }

    /// Create a new workspace (capped at 16 workspaces).
    pub fn create(&mut self, name: &str, icon: WorkspaceIcon, accent: Option<Rgb>) -> Option<u64> {
        let trimmed = name.trim();
        if trimmed.is_empty() || self.workspaces.len() >= 16 {
            return None;
        }
        let id = self.next_id;
        self.next_id += 1;
        self.workspaces.push(Workspace {
            id,
            name: trimmed.chars().take(32).collect(),
            icon,
            accent,
            tab_ids: Vec::new(),
        });
        Some(id)
    }

    /// Rename workspace `id`.
    pub fn rename(&mut self, id: u64, new_name: &str) -> bool {
        let trimmed = new_name.trim();
        if trimmed.is_empty() {
            return false;
        }
        if let Some(ws) = self.workspaces.iter_mut().find(|w| w.id == id) {
            ws.name = trimmed.chars().take(32).collect();
            return true;
        }
        false
    }

    /// Delete workspace `id` (never deletes the last remaining workspace).
    pub fn delete(&mut self, id: u64) -> bool {
        if self.workspaces.len() <= 1 {
            return false;
        }
        let Some(pos) = self.workspaces.iter().position(|w| w.id == id) else {
            return false;
        };
        self.workspaces.remove(pos);
        if self.active_id == id {
            self.active_id = self.workspaces[0].id;
        }
        true
    }

    /// Move `tab_id` into workspace `target_workspace_id`.
    pub fn move_tab(&mut self, tab_id: u64, target_workspace_id: u64) -> bool {
        if !self.workspaces.iter().any(|w| w.id == target_workspace_id) {
            return false;
        }
        for ws in &mut self.workspaces {
            ws.tab_ids.retain(|&t| t != tab_id);
        }
        if let Some(target) = self
            .workspaces
            .iter_mut()
            .find(|w| w.id == target_workspace_id)
        {
            target.tab_ids.push(tab_id);
            return true;
        }
        false
    }
}

/// Site security indicator inside the centered address bar (`toolbar.address_bar`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SecurityIndicator {
    /// Verified HTTPS / post-quantum TLS connection.
    #[default]
    Secure,
    /// Unencrypted HTTP connection.
    NotSecure,
    /// Trusted internal `rustic://` page.
    Internal,
    /// Search query being entered.
    Search,
}

impl SecurityIndicator {
    /// Accessible label for screen readers and tooltips.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Secure => "Connection is secure",
            Self::NotSecure => "Not secure",
            Self::Internal => "Rustic page",
            Self::Search => "Search",
        }
    }
}

/// Centered address bar state (`toolbar.address_bar`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AddressBarState {
    /// Committed URL or active edit query.
    pub text: String,
    /// Site security indicator.
    pub security: SecurityIndicator,
    /// Whether the address bar currently holds keyboard focus.
    pub focused: bool,
    /// Whether the user is actively editing the text.
    pub editing: bool,
    /// Whether the current page is bookmarked.
    pub bookmarked: bool,
    /// Height in CSS px (spec: 38–42 px).
    pub height_px: u32,
    /// Border radius in CSS px (spec: 10–14 px).
    pub radius_px: u32,
}

impl Default for AddressBarState {
    fn default() -> Self {
        Self {
            text: String::new(),
            security: SecurityIndicator::Internal,
            focused: false,
            editing: false,
            bookmarked: false,
            height_px: ADDRESS_BAR_HEIGHT_PX,
            radius_px: ADDRESS_BAR_RADIUS_PX,
        }
    }
}

impl AddressBarState {
    /// Focus the address bar for editing.
    pub fn focus(&mut self) {
        self.focused = true;
        self.editing = true;
    }

    /// Leave the address bar.
    pub fn blur(&mut self) {
        self.focused = false;
        self.editing = false;
    }

    /// Update the editable text while focused.
    pub fn set_input(&mut self, text: impl Into<String>) {
        self.text = text.into();
        self.editing = true;
        if !self.text.contains("://") && !self.text.is_empty() {
            self.security = SecurityIndicator::Search;
        }
    }

    /// Clear text when the clear-text control is activated.
    pub fn clear(&mut self) {
        self.text.clear();
        self.editing = true;
        self.security = SecurityIndicator::Search;
    }

    /// Whether the inline clear-text button should be visible (only while
    /// editing non-empty text).
    #[must_use]
    pub fn show_clear_button(&self) -> bool {
        self.editing && !self.text.is_empty()
    }

    /// Toggle bookmark status for the current URL.
    pub fn toggle_bookmark(&mut self) -> bool {
        self.bookmarked = !self.bookmarked;
        self.bookmarked
    }
}

/// Restrained right-side toolbar actions (`toolbar.nav_controls`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RightToolbarControl {
    /// Split view toggle.
    SplitView,
    /// Extensions menu.
    Extensions,
    /// Downloads popover.
    Downloads,
    /// Media playback controls (shown only when media is active).
    MediaControls,
    /// Main browser menu.
    BrowserMenu,
}

/// Compact navigation toolbar state (`toolbar.nav_controls`, `toolbar.address_bar`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ToolbarState {
    /// Whether Back navigation is enabled.
    pub can_go_back: bool,
    /// Whether Forward navigation is enabled.
    pub can_go_forward: bool,
    /// Whether the active tab is currently loading (swaps Refresh -> Stop).
    pub loading: bool,
    /// Whether any tab has active media (shows contextual Media button).
    pub media_active: bool,
    /// Whether Split View is currently active.
    pub split_view_active: bool,
    /// Centered address bar state.
    pub address_bar: AddressBarState,
}

impl ToolbarState {
    /// Left navigation button labels in order: Back, Forward, Refresh/Stop.
    #[must_use]
    pub const fn left_controls(&self) -> [&'static str; 3] {
        [
            "Back",
            "Forward",
            if self.loading { "Stop" } else { "Reload" },
        ]
    }

    /// Visible right-side toolbar controls in restrained order.
    #[must_use]
    pub fn right_controls(&self) -> Vec<RightToolbarControl> {
        let mut out = vec![
            RightToolbarControl::SplitView,
            RightToolbarControl::Extensions,
            RightToolbarControl::Downloads,
        ];
        if self.media_active {
            out.push(RightToolbarControl::MediaControls);
        }
        out.push(RightToolbarControl::BrowserMenu);
        out
    }
}

/// Top-level U1 desktop browser shell state combining sidebar, workspaces,
/// and navigation toolbar.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DesktopShellState {
    /// Left vertical sidebar state.
    pub sidebar: SidebarState,
    /// Workspace selector and manager.
    pub workspaces: WorkspaceManager,
    /// Compact top navigation toolbar state.
    pub toolbar: ToolbarState,
}
