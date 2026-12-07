//! Zen-inspired Split View, Responsive Layout, Unified Context Menus,
//! Lightweight Tab Preview, and Two-Column Settings (`ui-v1` U3:
//! `modes.split_view`, `modes.responsive`, `overlays.context_menus`,
//! `overlays.tab_preview`, `settings.two_column_layout`,
//! `settings.appearance_controls`).
//!
//! Follows `docs/UI_UX_SPEC.md` §10, §11, §12, §13, and §17 with strict
//! visual restraint: subtle 1 px dividers, no decorative webpage frames,
//! no card clutter in Settings, aligned 16 px menu icons with right-aligned
//! shortcuts, and intelligent responsive reorganization rather than scaling.

use crate::tokens::Rgb;
use crate::ui_shell::{
    LayoutRect, RightToolbarControl, SIDEBAR_COLLAPSED_DEFAULT_PX, SIDEBAR_EXPANDED_DEFAULT_PX,
    SIDEBAR_EXPANDED_MAX_PX, SIDEBAR_EXPANDED_MIN_PX, TOOLBAR_HEIGHT_PX,
};
use crate::ui_theme::{AppearanceMode, ThemeController, UiTheme};

// ---------------------------------------------------------------------------
// 1. Split View (`modes.split_view`, docs/UI_UX_SPEC.md §10)
// ---------------------------------------------------------------------------

/// Subtle divider thickness between split panes in CSS px (1 px subtle border).
pub const SPLIT_DIVIDER_PX: u32 = 1;
/// Minimum split ratio in permille (20% = 200 / 1000) so panes stay usable.
pub const SPLIT_RATIO_MIN_PERMILLE: u16 = 200;
/// Maximum split ratio in permille (80% = 800 / 1000) so panes stay usable.
pub const SPLIT_RATIO_MAX_PERMILLE: u16 = 800;
/// Default balanced split ratio in permille (50% = 500 / 1000).
pub const SPLIT_RATIO_DEFAULT_PERMILLE: u16 = 500;
/// Maximum panes supported in a single split-view layout.
pub const SPLIT_MAX_PANES: usize = 4;

/// Supported split-view arrangements (`docs/UI_UX_SPEC.md` §10).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum SplitLayoutKind {
    /// Two pages side by side (left / right).
    SideBySide,
    /// Two pages stacked vertically (top / bottom).
    Stacked,
    /// Multi-panel layout: primary left pane + two stacked right panes (3) or 2x2 grid (4).
    MultiPanel,
}

/// Minimal contextual controls exposed for a split view.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum SplitViewControl {
    /// Swap pane positions.
    SwapPanes,
    /// Switch between side-by-side and stacked orientations.
    ToggleOrientation,
    /// Reset divider ratios back to balanced 50/50.
    ResetSplit,
    /// Close the active split pane and return to single-pane or reduced split.
    ClosePane,
}

impl SplitViewControl {
    /// All minimal contextual controls in toolbar display order.
    pub const ALL: [Self; 4] = [
        Self::SwapPanes,
        Self::ToggleOrientation,
        Self::ResetSplit,
        Self::ClosePane,
    ];

    /// Accessible label for the control.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::SwapPanes => "Swap panes",
            Self::ToggleOrientation => "Toggle orientation",
            Self::ResetSplit => "Reset split",
            Self::ClosePane => "Close pane",
        }
    }

    /// Consistent Lucide-style line icon name.
    #[must_use]
    pub const fn icon_name(self) -> &'static str {
        match self {
            Self::SwapPanes => "arrow-left-right",
            Self::ToggleOrientation => "columns-2",
            Self::ResetSplit => "equal",
            Self::ClosePane => "x",
        }
    }
}

/// A single webpage pane inside a [`SplitViewState`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SplitPane {
    /// Unique pane identifier.
    pub id: u32,
    /// Identifier of the tab displayed in this pane.
    pub tab_id: u64,
    /// Current page title for minimal contextual header / a11y label.
    pub title: String,
    /// Current URL or origin label.
    pub url: String,
}

/// Computed screen rectangle for a split pane (`modes.split_view`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SplitPaneRect {
    /// Pane identifier.
    pub pane_id: u32,
    /// Tab identifier rendered in this pane.
    pub tab_id: u64,
    /// Bounding rectangle inside the browser viewport.
    pub rect: LayoutRect,
    /// Whether this pane is currently focused / active.
    pub active: bool,
}

/// Split-view state supporting side-by-side, stacked, and multi-panel layouts
/// with subtle 1 px dividers, resizable boundaries, active pane highlight, and
/// minimal contextual controls (`modes.split_view`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SplitViewState {
    /// Current layout kind.
    pub layout: SplitLayoutKind,
    /// Ordered panes (2..=4).
    panes: Vec<SplitPane>,
    /// Currently active pane id.
    active_pane_id: u32,
    /// Primary axis split ratio in permille (200..=800).
    primary_ratio_permille: u16,
    /// Secondary axis split ratio in permille (200..=800) for multi-panel layouts.
    secondary_ratio_permille: u16,
    /// Divider thickness in CSS px (always 1 px subtle border).
    pub divider_px: u32,
    /// Decorative outer frames around panes are explicitly prohibited by §10.
    pub decorative_frames: bool,
}

impl SplitViewState {
    /// Create a two-pane side-by-side split view.
    #[must_use]
    pub fn side_by_side(left: SplitPane, right: SplitPane) -> Self {
        let active_pane_id = left.id;
        Self {
            layout: SplitLayoutKind::SideBySide,
            panes: vec![left, right],
            active_pane_id,
            primary_ratio_permille: SPLIT_RATIO_DEFAULT_PERMILLE,
            secondary_ratio_permille: SPLIT_RATIO_DEFAULT_PERMILLE,
            divider_px: SPLIT_DIVIDER_PX,
            decorative_frames: false,
        }
    }

    /// Create a two-pane vertically stacked split view.
    #[must_use]
    pub fn stacked(top: SplitPane, bottom: SplitPane) -> Self {
        let active_pane_id = top.id;
        Self {
            layout: SplitLayoutKind::Stacked,
            panes: vec![top, bottom],
            active_pane_id,
            primary_ratio_permille: SPLIT_RATIO_DEFAULT_PERMILLE,
            secondary_ratio_permille: SPLIT_RATIO_DEFAULT_PERMILLE,
            divider_px: SPLIT_DIVIDER_PX,
            decorative_frames: false,
        }
    }

    /// Create a multi-panel split view (3 or 4 panes; clamped to [`SPLIT_MAX_PANES`]).
    #[must_use]
    pub fn multi_panel(mut panes: Vec<SplitPane>) -> Option<Self> {
        if panes.len() < 2 {
            return None;
        }
        panes.truncate(SPLIT_MAX_PANES);
        let active_pane_id = panes[0].id;
        let layout = if panes.len() >= 3 {
            SplitLayoutKind::MultiPanel
        } else {
            SplitLayoutKind::SideBySide
        };
        Some(Self {
            layout,
            panes,
            active_pane_id,
            primary_ratio_permille: SPLIT_RATIO_DEFAULT_PERMILLE,
            secondary_ratio_permille: SPLIT_RATIO_DEFAULT_PERMILLE,
            divider_px: SPLIT_DIVIDER_PX,
            decorative_frames: false,
        })
    }

    /// All panes currently in the split view.
    #[must_use]
    pub fn panes(&self) -> &[SplitPane] {
        &self.panes
    }

    /// Active pane identifier.
    #[must_use]
    pub const fn active_pane_id(&self) -> u32 {
        self.active_pane_id
    }

    /// Current primary split ratio in permille.
    #[must_use]
    pub const fn primary_ratio_permille(&self) -> u16 {
        self.primary_ratio_permille
    }

    /// Current secondary split ratio in permille.
    #[must_use]
    pub const fn secondary_ratio_permille(&self) -> u16 {
        self.secondary_ratio_permille
    }

    /// Focus a pane by id. Returns `true` if found.
    pub fn focus_pane(&mut self, pane_id: u32) -> bool {
        if self.panes.iter().any(|p| p.id == pane_id) {
            self.active_pane_id = pane_id;
            true
        } else {
            false
        }
    }

    /// Resize the primary divider boundary, clamped to `[200, 800]` permille.
    pub fn resize_primary(&mut self, ratio_permille: u16) {
        self.primary_ratio_permille =
            ratio_permille.clamp(SPLIT_RATIO_MIN_PERMILLE, SPLIT_RATIO_MAX_PERMILLE);
    }

    /// Resize the secondary divider boundary (for multi-panel layouts), clamped
    /// to `[200, 800]` permille.
    pub fn resize_secondary(&mut self, ratio_permille: u16) {
        self.secondary_ratio_permille =
            ratio_permille.clamp(SPLIT_RATIO_MIN_PERMILLE, SPLIT_RATIO_MAX_PERMILLE);
    }

    /// Reset dividers to balanced 50/50.
    pub fn reset_ratios(&mut self) {
        self.primary_ratio_permille = SPLIT_RATIO_DEFAULT_PERMILLE;
        self.secondary_ratio_permille = SPLIT_RATIO_DEFAULT_PERMILLE;
    }

    /// Swap the first two panes (or the active pane with the next pane).
    pub fn swap_panes(&mut self) {
        if self.panes.len() >= 2 {
            self.panes.swap(0, 1);
        }
    }

    /// Toggle between [`SplitLayoutKind::SideBySide`] and [`SplitLayoutKind::Stacked`]
    /// for two-pane splits.
    pub fn toggle_orientation(&mut self) {
        self.layout = match self.layout {
            SplitLayoutKind::SideBySide => SplitLayoutKind::Stacked,
            SplitLayoutKind::Stacked => SplitLayoutKind::SideBySide,
            SplitLayoutKind::MultiPanel => SplitLayoutKind::MultiPanel,
        };
    }

    /// Add another pane up to [`SPLIT_MAX_PANES`], upgrading a two-pane split to
    /// [`SplitLayoutKind::MultiPanel`].
    pub fn add_pane(&mut self, pane: SplitPane) -> bool {
        if self.panes.len() >= SPLIT_MAX_PANES {
            return false;
        }
        self.panes.push(pane);
        if self.panes.len() >= 3 {
            self.layout = SplitLayoutKind::MultiPanel;
        }
        true
    }

    /// Remove a pane by id. Returns remaining pane count.
    pub fn close_pane(&mut self, pane_id: u32) -> usize {
        self.panes.retain(|p| p.id != pane_id);
        if !self.panes.iter().any(|p| p.id == self.active_pane_id) {
            if let Some(first) = self.panes.first() {
                self.active_pane_id = first.id;
            }
        }
        if self.panes.len() <= 2 && self.layout == SplitLayoutKind::MultiPanel {
            self.layout = SplitLayoutKind::SideBySide;
        }
        self.panes.len()
    }

    /// Minimal contextual controls exposed for this split view.
    #[must_use]
    pub const fn contextual_controls(&self) -> &'static [SplitViewControl] {
        &SplitViewControl::ALL
    }

    /// Partition `viewport` into non-overlapping pane rectangles separated by
    /// `divider_px` subtle dividers.
    #[must_use]
    pub fn compute_pane_rects(&self, viewport: LayoutRect) -> Vec<SplitPaneRect> {
        let mut out = Vec::with_capacity(self.panes.len());
        if self.panes.is_empty() {
            return out;
        }
        if self.panes.len() == 1 {
            let p = &self.panes[0];
            out.push(SplitPaneRect {
                pane_id: p.id,
                tab_id: p.tab_id,
                rect: viewport,
                active: p.id == self.active_pane_id,
            });
            return out;
        }

        let div = self.divider_px;
        let split_dim = |total: u32, ratio_permille: u16| -> (u32, u32) {
            let usable = total.saturating_sub(div);
            let first = ((usable as u64 * u64::from(ratio_permille)) / 1000) as u32;
            let second = usable.saturating_sub(first);
            (first, second)
        };

        match self.layout {
            SplitLayoutKind::SideBySide => {
                let (w0, w1) = split_dim(viewport.width, self.primary_ratio_permille);
                let r0 = LayoutRect {
                    x: viewport.x,
                    y: viewport.y,
                    width: w0,
                    height: viewport.height,
                };
                let r1 = LayoutRect {
                    x: viewport.x.saturating_add(w0).saturating_add(div),
                    y: viewport.y,
                    width: w1,
                    height: viewport.height,
                };
                for (pane, rect) in self.panes.iter().take(2).zip([r0, r1]) {
                    out.push(SplitPaneRect {
                        pane_id: pane.id,
                        tab_id: pane.tab_id,
                        rect,
                        active: pane.id == self.active_pane_id,
                    });
                }
            }
            SplitLayoutKind::Stacked => {
                let (h0, h1) = split_dim(viewport.height, self.primary_ratio_permille);
                let r0 = LayoutRect {
                    x: viewport.x,
                    y: viewport.y,
                    width: viewport.width,
                    height: h0,
                };
                let r1 = LayoutRect {
                    x: viewport.x,
                    y: viewport.y.saturating_add(h0).saturating_add(div),
                    width: viewport.width,
                    height: h1,
                };
                for (pane, rect) in self.panes.iter().take(2).zip([r0, r1]) {
                    out.push(SplitPaneRect {
                        pane_id: pane.id,
                        tab_id: pane.tab_id,
                        rect,
                        active: pane.id == self.active_pane_id,
                    });
                }
            }
            SplitLayoutKind::MultiPanel => {
                let (w_left, w_right) = split_dim(viewport.width, self.primary_ratio_permille);
                let (h_top, h_bottom) = split_dim(viewport.height, self.secondary_ratio_permille);
                let x_right = viewport.x.saturating_add(w_left).saturating_add(div);
                let y_bottom = viewport.y.saturating_add(h_top).saturating_add(div);

                if self.panes.len() == 3 {
                    // Primary left pane + two stacked right panes.
                    let rects = [
                        LayoutRect {
                            x: viewport.x,
                            y: viewport.y,
                            width: w_left,
                            height: viewport.height,
                        },
                        LayoutRect {
                            x: x_right,
                            y: viewport.y,
                            width: w_right,
                            height: h_top,
                        },
                        LayoutRect {
                            x: x_right,
                            y: y_bottom,
                            width: w_right,
                            height: h_bottom,
                        },
                    ];
                    for (pane, rect) in self.panes.iter().zip(rects) {
                        out.push(SplitPaneRect {
                            pane_id: pane.id,
                            tab_id: pane.tab_id,
                            rect,
                            active: pane.id == self.active_pane_id,
                        });
                    }
                } else {
                    // 2x2 grid for 4 panes (or 2 panes fallback).
                    let rects = [
                        LayoutRect {
                            x: viewport.x,
                            y: viewport.y,
                            width: w_left,
                            height: h_top,
                        },
                        LayoutRect {
                            x: x_right,
                            y: viewport.y,
                            width: w_right,
                            height: h_top,
                        },
                        LayoutRect {
                            x: viewport.x,
                            y: y_bottom,
                            width: w_left,
                            height: h_bottom,
                        },
                        LayoutRect {
                            x: x_right,
                            y: y_bottom,
                            width: w_right,
                            height: h_bottom,
                        },
                    ];
                    for (pane, rect) in self.panes.iter().take(4).zip(rects) {
                        out.push(SplitPaneRect {
                            pane_id: pane.id,
                            tab_id: pane.tab_id,
                            rect,
                            active: pane.id == self.active_pane_id,
                        });
                    }
                }
            }
        }

        out
    }
}

// ---------------------------------------------------------------------------
// 2. Responsive Layout (`modes.responsive`, docs/UI_UX_SPEC.md §17)
// ---------------------------------------------------------------------------

/// Minimum window width for Large Desktop tier in CSS px.
pub const RESPONSIVE_LARGE_DESKTOP_MIN_PX: u32 = 1440;
/// Minimum window width for Laptop tier in CSS px.
pub const RESPONSIVE_LAPTOP_MIN_PX: u32 = 1024;
/// Laptop sidebar width in CSS px (slightly narrower than Large Desktop).
pub const LAPTOP_SIDEBAR_WIDTH_PX: u32 = 224;
/// Compact toolbar height in CSS px for Laptop / Narrow tiers.
pub const COMPACT_TOOLBAR_HEIGHT_PX: u32 = 44;

/// Responsive layout tier (`docs/UI_UX_SPEC.md` §17).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum ResponsiveTier {
    /// Large desktop (`>= 1440 px`): expanded sidebar, full toolbar, spacious viewport.
    LargeDesktop,
    /// Laptop (`1024..1440 px`): slightly narrower sidebar, compact toolbar.
    Laptop,
    /// Narrow window (`< 1024 px`): auto-collapsed sidebar, secondary controls in overflow menu.
    NarrowWindow,
}

impl ResponsiveTier {
    /// Classify a desktop window width into its responsive layout tier.
    #[must_use]
    pub const fn for_width(window_width: u32) -> Self {
        if window_width >= RESPONSIVE_LARGE_DESKTOP_MIN_PX {
            Self::LargeDesktop
        } else if window_width >= RESPONSIVE_LAPTOP_MIN_PX {
            Self::Laptop
        } else {
            Self::NarrowWindow
        }
    }
}

/// Reorganized responsive layout plan (`modes.responsive`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResponsiveLayoutPlan {
    /// Active responsive tier.
    pub tier: ResponsiveTier,
    /// Whether the sidebar is expanded (auto-collapsed in [`ResponsiveTier::NarrowWindow`]).
    pub sidebar_expanded: bool,
    /// Effective sidebar width in CSS px.
    pub sidebar_width_px: u32,
    /// Effective toolbar height in CSS px.
    pub toolbar_height_px: u32,
    /// Whether the toolbar uses compact horizontal padding.
    pub compact_toolbar: bool,
    /// Right-side toolbar controls shown inline.
    pub visible_right_controls: Vec<RightToolbarControl>,
    /// Secondary right-side controls moved into the overflow menu on narrow windows.
    pub overflow_controls: Vec<RightToolbarControl>,
    /// Usable address bar width in CSS px.
    pub address_bar_width_px: u32,
    /// Computed viewport rectangle.
    pub viewport: LayoutRect,
}

impl ResponsiveLayoutPlan {
    /// Compute the responsive layout reorganization for `(window_width, window_height)`.
    ///
    /// Reorganizes sidebar collapse, toolbar density, and overflow controls
    /// instead of scaling UI elements down (`docs/UI_UX_SPEC.md` §17).
    #[must_use]
    pub fn compute(
        window_width: u32,
        window_height: u32,
        user_sidebar_expanded: bool,
        user_sidebar_width_px: u32,
        media_active: bool,
    ) -> Self {
        let tier = ResponsiveTier::for_width(window_width);
        let (sidebar_expanded, sidebar_width_px, toolbar_height_px, compact_toolbar) = match tier {
            ResponsiveTier::LargeDesktop => {
                let w = if user_sidebar_expanded {
                    user_sidebar_width_px.clamp(SIDEBAR_EXPANDED_MIN_PX, SIDEBAR_EXPANDED_MAX_PX)
                } else {
                    SIDEBAR_COLLAPSED_DEFAULT_PX
                };
                (user_sidebar_expanded, w, TOOLBAR_HEIGHT_PX, false)
            }
            ResponsiveTier::Laptop => {
                let w = if user_sidebar_expanded {
                    LAPTOP_SIDEBAR_WIDTH_PX
                } else {
                    SIDEBAR_COLLAPSED_DEFAULT_PX
                };
                (user_sidebar_expanded, w, COMPACT_TOOLBAR_HEIGHT_PX, true)
            }
            ResponsiveTier::NarrowWindow => (
                false,
                SIDEBAR_COLLAPSED_DEFAULT_PX,
                COMPACT_TOOLBAR_HEIGHT_PX,
                true,
            ),
        };

        let mut visible_right_controls = Vec::new();
        let mut overflow_controls = Vec::new();

        match tier {
            ResponsiveTier::LargeDesktop | ResponsiveTier::Laptop => {
                visible_right_controls.push(RightToolbarControl::SplitView);
                visible_right_controls.push(RightToolbarControl::Extensions);
                visible_right_controls.push(RightToolbarControl::Downloads);
                if media_active {
                    visible_right_controls.push(RightToolbarControl::MediaControls);
                }
                visible_right_controls.push(RightToolbarControl::BrowserMenu);
            }
            ResponsiveTier::NarrowWindow => {
                // Move secondary actions into overflow menu; keep browser menu inline.
                overflow_controls.push(RightToolbarControl::SplitView);
                overflow_controls.push(RightToolbarControl::Extensions);
                overflow_controls.push(RightToolbarControl::Downloads);
                if media_active {
                    overflow_controls.push(RightToolbarControl::MediaControls);
                }
                visible_right_controls.push(RightToolbarControl::BrowserMenu);
            }
        }

        let content_width = window_width.saturating_sub(sidebar_width_px);
        let left_nav_px: u32 = if compact_toolbar { 104 } else { 116 };
        let right_px: u32 = (visible_right_controls.len() as u32) * 36 + 16;
        let padding_px: u32 = if compact_toolbar { 24 } else { 48 };
        let available_addr = content_width
            .saturating_sub(left_nav_px)
            .saturating_sub(right_px)
            .saturating_sub(padding_px);
        let address_bar_width_px = available_addr.min(680);

        let viewport = LayoutRect {
            x: sidebar_width_px,
            y: toolbar_height_px,
            width: content_width,
            height: window_height.saturating_sub(toolbar_height_px),
        };

        Self {
            tier,
            sidebar_expanded,
            sidebar_width_px,
            toolbar_height_px,
            compact_toolbar,
            visible_right_controls,
            overflow_controls,
            address_bar_width_px,
            viewport,
        }
    }
}

// ---------------------------------------------------------------------------
// 3. Unified Context Menus (`overlays.context_menus`, docs/UI_UX_SPEC.md §12)
// ---------------------------------------------------------------------------

/// Consistent menu icon size in CSS px (`docs/UI_UX_SPEC.md` §14: 16 px).
pub const MENU_ICON_SIZE_PX: u16 = 16;
/// Compact menu row height in CSS px.
pub const MENU_ITEM_HEIGHT_PX: u16 = 32;

/// Every context menu surface unified under one design system (`docs/UI_UX_SPEC.md` §12).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum UiMenuKind {
    /// Tab context menu.
    Tab,
    /// Workspace context menu.
    Workspace,
    /// Address bar context menu.
    AddressBar,
    /// Webpage context menu.
    Page,
    /// Sidebar context menu.
    Sidebar,
    /// Main browser menu.
    MainBrowser,
}

impl UiMenuKind {
    /// All six menu families required by `docs/UI_UX_SPEC.md` §12.
    pub const ALL: [Self; 6] = [
        Self::Tab,
        Self::Workspace,
        Self::AddressBar,
        Self::Page,
        Self::Sidebar,
        Self::MainBrowser,
    ];

    /// Accessible ARIA label for this menu kind.
    #[must_use]
    pub const fn aria_label(self) -> &'static str {
        match self {
            Self::Tab => "Tab menu",
            Self::Workspace => "Workspace menu",
            Self::AddressBar => "Address bar menu",
            Self::Page => "Page menu",
            Self::Sidebar => "Sidebar menu",
            Self::MainBrowser => "Main browser menu",
        }
    }
}

/// Contextual flags governing enabled/label states in a [`UiContextMenu`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct UiMenuContext {
    /// Whether the target tab is pinned.
    pub tab_pinned: bool,
    /// Whether the target tab is muted.
    pub tab_muted: bool,
    /// Whether the sidebar is currently expanded.
    pub sidebar_expanded: bool,
    /// Whether Compact Mode is currently enabled.
    pub compact_mode: bool,
    /// Whether Back navigation is available.
    pub can_go_back: bool,
    /// Whether Forward navigation is available.
    pub can_go_forward: bool,
    /// Whether the address bar has selected text.
    pub has_selection: bool,
}

/// Single actionable row in a [`UiContextMenu`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UiMenuItem {
    /// Stable command identifier.
    pub id: &'static str,
    /// Human-readable menu label.
    pub label: &'static str,
    /// Consistent 16 px Lucide-style line icon name.
    pub icon: &'static str,
    /// Optional right-aligned keyboard shortcut (e.g. `"Ctrl+T"`).
    pub shortcut: Option<&'static str>,
    /// Whether this item opens a submenu (`›`).
    pub has_submenu: bool,
    /// Whether the item is currently disabled.
    pub disabled: bool,
    /// Whether the action is destructive (close/delete).
    pub destructive: bool,
}

/// An entry in a [`UiContextMenu`]: either an item or a subtle separator.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UiMenuEntry {
    /// Actionable menu row.
    Item(UiMenuItem),
    /// Subtle 1 px horizontal separator.
    Separator,
}

/// Unified context menu built under one consistent design system
/// (`overlays.context_menus`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UiContextMenu {
    /// Menu family.
    pub kind: UiMenuKind,
    /// Ordered entries (items and subtle separators).
    pub entries: Vec<UiMenuEntry>,
    /// Consistent icon size in CSS px (16 px).
    pub icon_size_px: u16,
    /// Compact row height in CSS px (32 px).
    pub row_height_px: u16,
}

impl UiContextMenu {
    /// Count of actionable items (excluding separators).
    #[must_use]
    pub fn item_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|e| matches!(e, UiMenuEntry::Item(_)))
            .count()
    }

    /// Count of subtle separators.
    #[must_use]
    pub fn separator_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|e| matches!(e, UiMenuEntry::Separator))
            .count()
    }

    /// Look up an item by command id.
    #[must_use]
    pub fn find_item(&self, id: &str) -> Option<&UiMenuItem> {
        self.entries.iter().find_map(|entry| match entry {
            UiMenuEntry::Item(item) if item.id == id => Some(item),
            _ => None,
        })
    }
}

fn menu_item(
    id: &'static str,
    label: &'static str,
    icon: &'static str,
    shortcut: Option<&'static str>,
    has_submenu: bool,
    disabled: bool,
    destructive: bool,
) -> UiMenuEntry {
    UiMenuEntry::Item(UiMenuItem {
        id,
        label,
        icon,
        shortcut,
        has_submenu,
        disabled,
        destructive,
    })
}

/// Build a unified context menu for `kind` using `ctx` (`overlays.context_menus`).
#[must_use]
pub fn build_zen_context_menu(kind: UiMenuKind, ctx: &UiMenuContext) -> UiContextMenu {
    let entries = match kind {
        UiMenuKind::Tab => vec![
            menu_item(
                "new_tab",
                "New Tab",
                "plus",
                Some("Ctrl+T"),
                false,
                false,
                false,
            ),
            menu_item(
                "new_window",
                "New Window",
                "app-window",
                None,
                false,
                false,
                false,
            ),
            UiMenuEntry::Separator,
            menu_item(
                "pin_tab",
                if ctx.tab_pinned {
                    "Unpin Tab"
                } else {
                    "Pin Tab"
                },
                "pin",
                None,
                false,
                false,
                false,
            ),
            menu_item(
                "move_to_workspace",
                "Move to Workspace",
                "layers",
                None,
                true,
                false,
                false,
            ),
            menu_item(
                "duplicate_tab",
                "Duplicate Tab",
                "copy",
                None,
                false,
                false,
                false,
            ),
            menu_item(
                "split_view",
                "Split View",
                "columns-2",
                None,
                true,
                false,
                false,
            ),
            UiMenuEntry::Separator,
            menu_item(
                "mute_tab",
                if ctx.tab_muted {
                    "Unmute Tab"
                } else {
                    "Mute Tab"
                },
                if ctx.tab_muted {
                    "volume-2"
                } else {
                    "volume-x"
                },
                None,
                false,
                false,
                false,
            ),
            menu_item(
                "reload_tab",
                "Reload",
                "rotate-cw",
                Some("Ctrl+R"),
                false,
                false,
                false,
            ),
            menu_item("copy_link", "Copy Link", "link", None, false, false, false),
            UiMenuEntry::Separator,
            menu_item(
                "close_tab",
                "Close Tab",
                "x",
                Some("Ctrl+W"),
                false,
                false,
                true,
            ),
        ],
        UiMenuKind::Workspace => vec![
            menu_item(
                "new_workspace",
                "New Workspace",
                "folder-plus",
                None,
                false,
                false,
                false,
            ),
            menu_item(
                "rename_workspace",
                "Rename Workspace",
                "pencil",
                None,
                false,
                false,
                false,
            ),
            menu_item(
                "workspace_accent",
                "Change Accent",
                "palette",
                None,
                true,
                false,
                false,
            ),
            UiMenuEntry::Separator,
            menu_item(
                "close_workspace_tabs",
                "Close Other Tabs",
                "x-circle",
                None,
                false,
                false,
                false,
            ),
            UiMenuEntry::Separator,
            menu_item(
                "delete_workspace",
                "Delete Workspace",
                "trash-2",
                None,
                false,
                false,
                true,
            ),
        ],
        UiMenuKind::AddressBar => vec![
            menu_item(
                "cut",
                "Cut",
                "scissors",
                Some("Ctrl+X"),
                false,
                !ctx.has_selection,
                false,
            ),
            menu_item(
                "copy",
                "Copy",
                "copy",
                Some("Ctrl+C"),
                false,
                !ctx.has_selection,
                false,
            ),
            menu_item(
                "paste",
                "Paste",
                "clipboard",
                Some("Ctrl+V"),
                false,
                false,
                false,
            ),
            menu_item(
                "paste_and_go",
                "Paste and Go",
                "arrow-right",
                None,
                false,
                false,
                false,
            ),
            UiMenuEntry::Separator,
            menu_item(
                "select_all",
                "Select All",
                "text-select",
                Some("Ctrl+A"),
                false,
                false,
                false,
            ),
        ],
        UiMenuKind::Page => vec![
            menu_item(
                "back",
                "Back",
                "arrow-left",
                Some("Alt+Left"),
                false,
                !ctx.can_go_back,
                false,
            ),
            menu_item(
                "forward",
                "Forward",
                "arrow-right",
                Some("Alt+Right"),
                false,
                !ctx.can_go_forward,
                false,
            ),
            menu_item(
                "reload",
                "Reload",
                "rotate-cw",
                Some("Ctrl+R"),
                false,
                false,
                false,
            ),
            UiMenuEntry::Separator,
            menu_item(
                "save_as",
                "Save Page As...",
                "download",
                Some("Ctrl+S"),
                false,
                false,
                false,
            ),
            menu_item(
                "print",
                "Print...",
                "printer",
                Some("Ctrl+P"),
                false,
                false,
                false,
            ),
            UiMenuEntry::Separator,
            menu_item(
                "inspect",
                "Inspect Element",
                "code-2",
                Some("Ctrl+Shift+I"),
                false,
                false,
                false,
            ),
        ],
        UiMenuKind::Sidebar => vec![
            menu_item(
                "toggle_sidebar",
                if ctx.sidebar_expanded {
                    "Collapse Sidebar"
                } else {
                    "Expand Sidebar"
                },
                "panel-left",
                Some("Ctrl+B"),
                false,
                false,
                false,
            ),
            menu_item(
                "toggle_compact",
                if ctx.compact_mode {
                    "Exit Compact Mode"
                } else {
                    "Enter Compact Mode"
                },
                "maximize-2",
                Some("Ctrl+Alt+C"),
                false,
                false,
                false,
            ),
            UiMenuEntry::Separator,
            menu_item(
                "new_workspace",
                "New Workspace",
                "folder-plus",
                None,
                false,
                false,
                false,
            ),
            menu_item(
                "manage_bookmarks",
                "Bookmarks",
                "bookmark",
                Some("Ctrl+Shift+O"),
                false,
                false,
                false,
            ),
        ],
        UiMenuKind::MainBrowser => vec![
            menu_item(
                "new_tab",
                "New Tab",
                "plus",
                Some("Ctrl+T"),
                false,
                false,
                false,
            ),
            menu_item(
                "new_window",
                "New Window",
                "app-window",
                Some("Ctrl+N"),
                false,
                false,
                false,
            ),
            menu_item(
                "new_private",
                "New Private Window",
                "shield",
                Some("Ctrl+Shift+N"),
                false,
                false,
                false,
            ),
            UiMenuEntry::Separator,
            menu_item(
                "bookmarks",
                "Bookmarks",
                "bookmark",
                Some("Ctrl+Shift+O"),
                false,
                false,
                false,
            ),
            menu_item(
                "history",
                "History",
                "history",
                Some("Ctrl+H"),
                false,
                false,
                false,
            ),
            menu_item(
                "downloads",
                "Downloads",
                "download",
                Some("Ctrl+J"),
                false,
                false,
                false,
            ),
            menu_item(
                "extensions",
                "Extensions",
                "puzzle",
                None,
                false,
                false,
                false,
            ),
            UiMenuEntry::Separator,
            menu_item(
                "split_view",
                "Split View",
                "columns-2",
                None,
                true,
                false,
                false,
            ),
            menu_item(
                "compact_mode",
                "Compact Mode",
                "maximize-2",
                Some("Ctrl+Alt+C"),
                false,
                false,
                false,
            ),
            UiMenuEntry::Separator,
            menu_item(
                "settings",
                "Settings",
                "settings",
                Some("Ctrl+,"),
                false,
                false,
                false,
            ),
        ],
    };

    UiContextMenu {
        kind,
        entries,
        icon_size_px: MENU_ICON_SIZE_PX,
        row_height_px: MENU_ITEM_HEIGHT_PX,
    }
}

// ---------------------------------------------------------------------------
// 4. Lightweight Tab Preview (`overlays.tab_preview`, docs/UI_UX_SPEC.md §11)
// ---------------------------------------------------------------------------

/// Compact floating tab-preview width in CSS px (restrained, not oversized).
pub const TAB_PREVIEW_WIDTH_PX: u32 = 248;
/// Compact floating tab-preview height in CSS px.
pub const TAB_PREVIEW_HEIGHT_PX: u32 = 188;
/// Page thumbnail width in CSS px inside the preview panel.
pub const TAB_PREVIEW_THUMB_WIDTH_PX: u32 = 232;
/// Page thumbnail height in CSS px inside the preview panel (16:10 aspect).
pub const TAB_PREVIEW_THUMB_HEIGHT_PX: u32 = 132;

/// Lightweight floating tab preview panel (`overlays.tab_preview`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TabPreviewPanel {
    /// Tab id being previewed.
    pub tab_id: u64,
    /// Favicon glyph or URL.
    pub favicon: String,
    /// Page title.
    pub title: String,
    /// Subtle secondary origin/host text.
    pub host: String,
    /// Optional thumbnail alt/caption or data URI.
    pub thumbnail_label: String,
    /// Positioned floating bounding rectangle clamped to the window.
    pub rect: LayoutRect,
    /// Thumbnail width in CSS px.
    pub thumbnail_width_px: u32,
    /// Thumbnail height in CSS px.
    pub thumbnail_height_px: u32,
    /// Whether the optional quick-open control is shown.
    pub show_open_control: bool,
    /// Whether the optional quick-close control is shown.
    pub show_close_control: bool,
    /// Heavy drop shadows are prohibited by `docs/UI_UX_SPEC.md` §11.
    pub heavy_shadow: bool,
}

impl TabPreviewPanel {
    /// Construct a lightweight floating tab preview anchored next to a sidebar
    /// tab row and clamped cleanly inside `(window_width, window_height)`.
    #[must_use]
    pub fn anchored(
        tab_id: u64,
        favicon: impl Into<String>,
        title: impl Into<String>,
        host: impl Into<String>,
        thumbnail_label: impl Into<String>,
        anchor: (u32, u32),
        window_size: (u32, u32),
    ) -> Self {
        let (anchor_x, anchor_y) = anchor;
        let (window_width, window_height) = window_size;
        let margin = 8_u32;
        let max_x = window_width
            .saturating_sub(TAB_PREVIEW_WIDTH_PX)
            .saturating_sub(margin);
        let max_y = window_height
            .saturating_sub(TAB_PREVIEW_HEIGHT_PX)
            .saturating_sub(margin);
        let x = anchor_x.min(max_x);
        let y = anchor_y.clamp(margin, max_y.max(margin));

        Self {
            tab_id,
            favicon: favicon.into(),
            title: title.into(),
            host: host.into(),
            thumbnail_label: thumbnail_label.into(),
            rect: LayoutRect {
                x,
                y,
                width: TAB_PREVIEW_WIDTH_PX,
                height: TAB_PREVIEW_HEIGHT_PX,
            },
            thumbnail_width_px: TAB_PREVIEW_THUMB_WIDTH_PX,
            thumbnail_height_px: TAB_PREVIEW_THUMB_HEIGHT_PX,
            show_open_control: true,
            show_close_control: true,
            heavy_shadow: false,
        }
    }
}

// ---------------------------------------------------------------------------
// 5. Two-Column Settings & Appearance Controls (`settings.two_column_layout`,
//    `settings.appearance_controls`, docs/UI_UX_SPEC.md §13)
// ---------------------------------------------------------------------------

/// Left navigation width inside the two-column Settings viewport in CSS px.
pub const SETTINGS_NAV_WIDTH_PX: u32 = 220;

/// All 11 Settings categories specified in `docs/UI_UX_SPEC.md` §13.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum SettingsCategory {
    /// General browser settings.
    #[default]
    General,
    /// Appearance & theme settings.
    Appearance,
    /// Theme presets and surface accents.
    Themes,
    /// Vertical sidebar behavior and width.
    Sidebar,
    /// Workspace management.
    Workspaces,
    /// Tab behavior and hibernation.
    Tabs,
    /// Address bar and suggestions.
    AddressBar,
    /// Privacy, tracking protection and shields.
    Privacy,
    /// Extensions and permissions.
    Extensions,
    /// Keyboard shortcuts.
    KeyboardShortcuts,
    /// Advanced engine and network controls.
    Advanced,
}

impl SettingsCategory {
    /// All 11 categories in exact specification order.
    pub const ALL: [Self; 11] = [
        Self::General,
        Self::Appearance,
        Self::Themes,
        Self::Sidebar,
        Self::Workspaces,
        Self::Tabs,
        Self::AddressBar,
        Self::Privacy,
        Self::Extensions,
        Self::KeyboardShortcuts,
        Self::Advanced,
    ];

    /// Human-readable category label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Appearance => "Appearance",
            Self::Themes => "Themes",
            Self::Sidebar => "Sidebar",
            Self::Workspaces => "Workspaces",
            Self::Tabs => "Tabs",
            Self::AddressBar => "Address Bar",
            Self::Privacy => "Privacy",
            Self::Extensions => "Extensions",
            Self::KeyboardShortcuts => "Keyboard Shortcuts",
            Self::Advanced => "Advanced",
        }
    }

    /// Consistent 16 px Lucide-style line icon name.
    #[must_use]
    pub const fn icon_name(self) -> &'static str {
        match self {
            Self::General => "sliders-horizontal",
            Self::Appearance => "contrast",
            Self::Themes => "palette",
            Self::Sidebar => "panel-left",
            Self::Workspaces => "layers",
            Self::Tabs => "layout-list",
            Self::AddressBar => "search",
            Self::Privacy => "shield",
            Self::Extensions => "puzzle",
            Self::KeyboardShortcuts => "keyboard",
            Self::Advanced => "wrench",
        }
    }
}

/// In-viewport two-column Settings layout state (`settings.two_column_layout`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SettingsViewState {
    /// Active settings category.
    pub active_category: SettingsCategory,
    /// Left navigation column width in CSS px.
    pub nav_width_px: u32,
    /// Card clutter is explicitly disabled (`docs/UI_UX_SPEC.md` §13).
    pub use_card_dashboard: bool,
}

impl Default for SettingsViewState {
    fn default() -> Self {
        Self {
            active_category: SettingsCategory::Appearance,
            nav_width_px: SETTINGS_NAV_WIDTH_PX,
            use_card_dashboard: false,
        }
    }
}

impl SettingsViewState {
    /// Switch to a settings category.
    pub fn select_category(&mut self, category: SettingsCategory) {
        self.active_category = category;
    }

    /// All 11 categories rendered in the left navigation rail.
    #[must_use]
    pub const fn categories(&self) -> &'static [SettingsCategory] {
        &SettingsCategory::ALL
    }
}

/// Interface spacing density option (`docs/UI_UX_SPEC.md` §13).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum InterfaceDensity {
    /// Tighter vertical padding for maximum content density.
    Compact,
    /// Balanced default spacing on the 4 px grid.
    #[default]
    Comfortable,
    /// Roomier spacing for larger displays.
    Spacious,
}

impl InterfaceDensity {
    /// All density choices in dropdown order.
    pub const ALL: [Self; 3] = [Self::Compact, Self::Comfortable, Self::Spacious];

    /// Display label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Compact => "Compact",
            Self::Comfortable => "Comfortable",
            Self::Spacious => "Spacious",
        }
    }
}

/// Motion / animation preference (`docs/UI_UX_SPEC.md` §13 & §16).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum AnimationPreference {
    /// Follow the operating system's `prefers-reduced-motion` preference.
    #[default]
    FollowSystem,
    /// Restrained transitions (100–240 ms).
    Normal,
    /// Reduced motion (instant 0 ms transitions).
    Reduced,
}

impl AnimationPreference {
    /// All animation preference choices in dropdown order.
    pub const ALL: [Self; 3] = [Self::FollowSystem, Self::Normal, Self::Reduced];

    /// Display label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::FollowSystem => "Follow System",
            Self::Normal => "Subtle",
            Self::Reduced => "Reduced",
        }
    }

    /// Resolve whether animations should be reduced given `os_reduced_motion`.
    #[must_use]
    pub const fn is_reduced(self, os_reduced_motion: bool) -> bool {
        match self {
            Self::FollowSystem => os_reduced_motion,
            Self::Normal => false,
            Self::Reduced => true,
        }
    }
}

/// Consistent control widget kind for Settings rows (`docs/UI_UX_SPEC.md` §13).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SettingsControlKind {
    /// Binary on/off toggle.
    Toggle(bool),
    /// Continuous numeric slider.
    Slider {
        /// Current value.
        value: u32,
        /// Minimum allowed value.
        min: u32,
        /// Maximum allowed value.
        max: u32,
        /// Step increment.
        step: u32,
        /// Display unit (e.g. `"px"`).
        unit: &'static str,
    },
    /// Discrete selection dropdown.
    Dropdown {
        /// Currently selected label.
        selected: &'static str,
        /// All selectable labels.
        options: &'static [&'static str],
    },
    /// Accent color selector with OS default and restrained swatches.
    AccentSelector {
        /// Selected custom accent (`None` = OS accent).
        selected: Option<Rgb>,
        /// Restrained built-in accent presets.
        presets: &'static [(&'static str, Rgb)],
    },
}

/// One structured row inside the Appearance settings panel.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AppearanceSettingRow {
    /// Stable setting identifier.
    pub id: &'static str,
    /// Human-readable label.
    pub label: &'static str,
    /// Concise secondary description.
    pub description: &'static str,
    /// Typed control widget.
    pub control: SettingsControlKind,
}

/// Restrained accent color presets for [`SettingsControlKind::AccentSelector`].
pub const ACCENT_PRESETS: [(&str, Rgb); 5] = [
    ("Blue", Rgb::hex(0x3B82F6)),
    ("Slate", Rgb::hex(0x64748B)),
    ("Emerald", Rgb::hex(0x10B981)),
    ("Amber", Rgb::hex(0xF59E0B)),
    ("Rose", Rgb::hex(0xF43F5E)),
];

const APPEARANCE_MODE_OPTIONS: [&str; 4] = ["Follow System", "OLED Black", "Dark", "Light"];
const DENSITY_OPTIONS: [&str; 3] = ["Compact", "Comfortable", "Spacious"];
const ANIMATION_OPTIONS: [&str; 3] = ["Follow System", "Subtle", "Reduced"];

/// Live preview snapshot reflecting current [`AppearanceSettingsState`].
#[derive(Clone, Debug, PartialEq)]
pub struct AppearancePreviewSnapshot {
    /// Resolved theme for the preview widget.
    pub theme: UiTheme,
    /// Effective sidebar width in CSS px.
    pub sidebar_width_px: u32,
    /// Effective corner radius in CSS px.
    pub corner_radius_px: u32,
    /// Effective interface density.
    pub density: InterfaceDensity,
    /// Whether Compact Mode is active.
    pub compact_mode: bool,
    /// Whether transitions are reduced.
    pub reduced_motion: bool,
}

/// Complete Appearance settings state and live preview generator
/// (`settings.appearance_controls`, `docs/UI_UX_SPEC.md` §13).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AppearanceSettingsState {
    /// Selected appearance mode (`FollowSystem` default).
    pub appearance_mode: AppearanceMode,
    /// Optional custom accent override (`None` = follow OS accent).
    pub custom_accent: Option<Rgb>,
    /// Expanded sidebar width in CSS px (`240..=260`).
    pub sidebar_width_px: u32,
    /// Interface spacing density.
    pub density: InterfaceDensity,
    /// Address bar / surface corner radius in CSS px (`6..=16`, default `12`).
    pub corner_radius_px: u32,
    /// Motion / animation preference.
    pub animations: AnimationPreference,
    /// Whether Zen Compact Mode is enabled.
    pub compact_mode: bool,
}

impl Default for AppearanceSettingsState {
    fn default() -> Self {
        Self {
            appearance_mode: AppearanceMode::FollowSystem,
            custom_accent: None,
            sidebar_width_px: SIDEBAR_EXPANDED_DEFAULT_PX,
            density: InterfaceDensity::Comfortable,
            corner_radius_px: 12,
            animations: AnimationPreference::FollowSystem,
            compact_mode: false,
        }
    }
}

impl AppearanceSettingsState {
    /// Update expanded sidebar width, clamped to `[240, 260]` px.
    pub fn set_sidebar_width(&mut self, width_px: u32) {
        self.sidebar_width_px = width_px.clamp(SIDEBAR_EXPANDED_MIN_PX, SIDEBAR_EXPANDED_MAX_PX);
    }

    /// Update surface corner radius, clamped to `[6, 16]` px.
    pub fn set_corner_radius(&mut self, radius_px: u32) {
        self.corner_radius_px = radius_px.clamp(6, 16);
    }

    /// Build the ordered list of consistent Appearance controls (dropdowns,
    /// accent selector, sliders, toggles).
    #[must_use]
    pub fn controls(&self) -> Vec<AppearanceSettingRow> {
        vec![
            AppearanceSettingRow {
                id: "appearance.mode",
                label: "Theme",
                description: "Follow operating system appearance or choose OLED Black, Dark, or Light.",
                control: SettingsControlKind::Dropdown {
                    selected: self.appearance_mode.label(),
                    options: &APPEARANCE_MODE_OPTIONS,
                },
            },
            AppearanceSettingRow {
                id: "appearance.accent",
                label: "Accent Color",
                description: "Used sparingly for keyboard focus and active indicators.",
                control: SettingsControlKind::AccentSelector {
                    selected: self.custom_accent,
                    presets: &ACCENT_PRESETS,
                },
            },
            AppearanceSettingRow {
                id: "appearance.sidebar_width",
                label: "Sidebar Width",
                description: "Width of the expanded vertical sidebar.",
                control: SettingsControlKind::Slider {
                    value: self.sidebar_width_px,
                    min: SIDEBAR_EXPANDED_MIN_PX,
                    max: SIDEBAR_EXPANDED_MAX_PX,
                    step: 2,
                    unit: "px",
                },
            },
            AppearanceSettingRow {
                id: "appearance.density",
                label: "Interface Density",
                description: "Adjust component padding on the 4 px spacing grid.",
                control: SettingsControlKind::Dropdown {
                    selected: self.density.label(),
                    options: &DENSITY_OPTIONS,
                },
            },
            AppearanceSettingRow {
                id: "appearance.corner_radius",
                label: "Corner Radius",
                description: "Subtle corner rounding for inputs and floating panels.",
                control: SettingsControlKind::Slider {
                    value: self.corner_radius_px,
                    min: 6,
                    max: 16,
                    step: 2,
                    unit: "px",
                },
            },
            AppearanceSettingRow {
                id: "appearance.animations",
                label: "Animations",
                description: "Control transition motion or follow OS reduced-motion preference.",
                control: SettingsControlKind::Dropdown {
                    selected: self.animations.label(),
                    options: &ANIMATION_OPTIONS,
                },
            },
            AppearanceSettingRow {
                id: "appearance.compact_mode",
                label: "Compact Mode",
                description: "Hide sidebar and minimize toolbar until the pointer approaches the edge.",
                control: SettingsControlKind::Toggle(self.compact_mode),
            },
        ]
    }

    /// Compute a live preview snapshot for the current appearance settings
    /// without restarting the browser.
    #[must_use]
    pub fn live_preview(
        &self,
        os_dark: bool,
        os_high_contrast: bool,
        os_accent: Option<Rgb>,
        os_reduced_motion: bool,
    ) -> AppearancePreviewSnapshot {
        let reduced_motion = self.animations.is_reduced(os_reduced_motion);
        let mut controller =
            ThemeController::new(os_dark, os_high_contrast, os_accent, reduced_motion);
        let _ = controller.set_mode(self.appearance_mode);
        controller.set_custom_accent(self.custom_accent);

        AppearancePreviewSnapshot {
            theme: *controller.theme(),
            sidebar_width_px: self.sidebar_width_px,
            corner_radius_px: self.corner_radius_px,
            density: self.density,
            compact_mode: self.compact_mode,
            reduced_motion,
        }
    }
}
