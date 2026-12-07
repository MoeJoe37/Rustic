//! Zen-inspired, system-aware OLED Black & Light desktop shell renderer
//! (`ui-v1` U1, `docs/UI_UX_SPEC.md`).
//!
//! Renders the three-area browser layout (left collapsible vertical sidebar
//! with compact workspace selector, top compact navigation toolbar with
//! centered address bar, and dominant web viewport) using [`UiTheme`] tokens
//! exclusively — with zero gradients, zero neon glows, zero backdrop blur,
//! and zero decorative card clutter.

use std::fmt::Write as _;

use rustic_harness::ui_shell::{
    ADDRESS_BAR_HEIGHT_PX, ADDRESS_BAR_RADIUS_PX, DesktopLayoutMetrics, DesktopShellState,
    RightToolbarControl, TOOLBAR_BUTTON_PX, TOOLBAR_HEIGHT_PX,
};
use rustic_harness::ui_theme::{UiTheme, spacing};

/// Render the Zen-inspired desktop shell at `(window_width, window_height)` in
/// `theme` with `viewport_label` representing the active page surface.
#[must_use]
pub fn render_zen_shell_html(
    theme: &UiTheme,
    shell: &DesktopShellState,
    window_width: u32,
    window_height: u32,
    viewport_label: &str,
) -> String {
    let p = &theme.palette;
    let metrics = DesktopLayoutMetrics::compute(window_width, window_height, &shell.sidebar);
    let sb_w = metrics.sidebar.width;
    let tb_h = TOOLBAR_HEIGHT_PX;
    let btn_px = TOOLBAR_BUTTON_PX;
    let addr_h = ADDRESS_BAR_HEIGHT_PX;
    let addr_r = ADDRESS_BAR_RADIUS_PX;
    let sb_ms = shell.sidebar.transition_duration_ms(theme.reduced_motion);
    let hover_ms = if theme.reduced_motion { 0 } else { 120 };

    let mut html = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>Rustic</title><style>\
         :root{{\
         --bg-primary:{primary};\
         --bg-sidebar:{sidebar};\
         --bg-secondary:{secondary};\
         --bg-elevated:{elevated};\
         --bg-hover:{hover};\
         --bg-active-tab:{active_tab};\
         --text-primary:{t_primary};\
         --text-secondary:{t_secondary};\
         --text-muted:{t_muted};\
         --border-subtle:{border};\
         --accent-focus:{focus};\
         }}\
         *{{box-sizing:border-box;}}\
         html,body{{margin:0;height:100%;background:var(--bg-primary);color:var(--text-primary);\
         font:{body_px}px/1.4 {font};}}\
         .shell{{display:flex;width:{w}px;height:{h}px;background:var(--bg-primary);}}\
         .sidebar{{width:{sb_w}px;height:100%;background:var(--bg-sidebar);\
         border-right:1px solid var(--border-subtle);display:flex;flex-direction:column;\
         padding:{pad_sm}px;gap:{pad_md}px;transition:width {sb_ms}ms ease;}}\
         .workspaces{{display:flex;flex-direction:column;gap:{pad_xs}px;}}\
         .ws-item{{display:flex;align-items:center;gap:{pad_sm}px;height:34px;padding:0 {pad_sm}px;\
         border-radius:{tab_r}px;color:var(--text-secondary);transition:background {hover_ms}ms ease;}}\
         .ws-item.active{{background:var(--bg-active-tab);color:var(--text-primary);}}\
         .ws-dot{{width:6px;height:6px;border-radius:3px;flex-shrink:0;}}\
         .tabs-scroll{{flex:1;overflow-y:auto;}}\
         .main-col{{flex:1;display:flex;flex-direction:column;min-width:0;background:var(--bg-primary);}}\
         .toolbar{{height:{tb_h}px;display:flex;align-items:center;justify-content:space-between;\
         padding:0 {pad_md}px;gap:{pad_md}px;background:var(--bg-primary);\
         border-bottom:1px solid var(--border-subtle);}}\
         .nav-group{{display:flex;align-items:center;gap:{pad_xs}px;}}\
         .icon-btn{{width:{btn_px}px;height:{btn_px}px;display:inline-flex;align-items:center;\
         justify-content:center;border-radius:{btn_r}px;color:var(--text-secondary);\
         transition:background {hover_ms}ms ease;}}\
         .address-bar{{flex:1;max-width:680px;height:{addr_h}px;border-radius:{addr_r}px;\
         background:var(--bg-secondary);border:1px solid var(--border-subtle);\
         display:flex;align-items:center;padding:0 {pad_md}px;gap:{pad_sm}px;}}\
         .address-bar.focused{{border-color:var(--accent-focus);}}\
         .address-text{{flex:1;color:var(--text-primary);white-space:nowrap;overflow:hidden;}}\
         .viewport{{flex:1;background:var(--bg-primary);padding:{pad_lg}px;}}\
         </style></head><body><div class=\"shell\">",
        primary = p.primary_bg,
        sidebar = p.sidebar_bg,
        secondary = p.secondary_surface,
        elevated = p.elevated_surface,
        hover = p.hover_bg,
        active_tab = p.active_tab_bg,
        t_primary = p.primary_text,
        t_secondary = p.secondary_text,
        t_muted = p.muted_text,
        border = p.subtle_border,
        focus = p.focus_indicator,
        body_px = theme.typography.body_px,
        font = theme.typography.font_family,
        w = metrics.window_width,
        h = metrics.window_height,
        pad_xs = spacing::XS,
        pad_sm = spacing::SM,
        pad_md = spacing::MD,
        pad_lg = spacing::LG,
        tab_r = theme.radii.tab_px,
        btn_r = theme.radii.button_px,
    );

    // 1. Left vertical sidebar.
    html.push_str("<nav class=\"sidebar\" aria-label=\"Browser sidebar\">");
    html.push_str("<div class=\"workspaces\" role=\"listbox\" aria-label=\"Workspaces\">");
    let active_ws = shell.workspaces.active().id;
    for ws in shell.workspaces.workspaces() {
        let is_active = ws.id == active_ws;
        let cls = if is_active {
            "ws-item active"
        } else {
            "ws-item"
        };
        let dot_color = ws.accent.unwrap_or(p.focus_indicator);
        let label = escape_html(&ws.name);
        if shell.sidebar.expanded {
            let _ = write!(
                html,
                "<div class=\"{cls}\" role=\"option\" aria-selected=\"{is_active}\" tabindex=\"0\">\
                 <span class=\"ws-dot\" style=\"background:{dot_color};\"></span>\
                 <span>{label}</span></div>"
            );
        } else {
            let _ = write!(
                html,
                "<div class=\"{cls}\" role=\"option\" aria-selected=\"{is_active}\" \
                 aria-label=\"{label}\" title=\"{label}\" tabindex=\"0\">\
                 <span class=\"ws-dot\" style=\"background:{dot_color};\"></span></div>"
            );
        }
    }
    html.push_str("</div>");
    html.push_str("<div class=\"tabs-scroll\" aria-label=\"Open tabs\"></div>");
    html.push_str("</nav>");

    // 2. Main column: top compact navigation toolbar + dominant viewport.
    html.push_str("<div class=\"main-col\">");
    html.push_str("<div class=\"toolbar\" role=\"toolbar\" aria-label=\"Navigation toolbar\">");

    // Left controls: Back, Forward, Reload/Stop.
    html.push_str("<div class=\"nav-group\">");
    for label in shell.toolbar.left_controls() {
        let _ = write!(
            html,
            "<span class=\"icon-btn\" role=\"button\" tabindex=\"0\" aria-label=\"{label}\">{label}</span>"
        );
    }
    html.push_str("</div>");

    // Centered address bar.
    let addr = &shell.toolbar.address_bar;
    let addr_cls = if addr.focused {
        "address-bar focused"
    } else {
        "address-bar"
    };
    let _ = write!(
        html,
        "<div class=\"{addr_cls}\">\
         <span class=\"icon-btn\" role=\"button\" tabindex=\"0\" aria-label=\"{}\">Info</span>\
         <span class=\"address-text\" role=\"textbox\" tabindex=\"0\" aria-label=\"Address and search bar\">{}</span>",
        addr.security.label(),
        escape_html(&addr.text)
    );
    if addr.show_clear_button() {
        html.push_str(
            "<span class=\"icon-btn\" role=\"button\" tabindex=\"0\" aria-label=\"Clear address\">Clear</span>",
        );
    }
    let bm_label = if addr.bookmarked {
        "Remove bookmark"
    } else {
        "Bookmark this page"
    };
    let _ = write!(
        html,
        "<span class=\"icon-btn\" role=\"button\" tabindex=\"0\" aria-label=\"{bm_label}\">Star</span></div>"
    );

    // Right restrained controls.
    html.push_str("<div class=\"nav-group\">");
    for ctrl in shell.toolbar.right_controls() {
        let label = match ctrl {
            RightToolbarControl::SplitView => "Split view",
            RightToolbarControl::Extensions => "Extensions",
            RightToolbarControl::Downloads => "Downloads",
            RightToolbarControl::MediaControls => "Media controls",
            RightToolbarControl::BrowserMenu => "Browser menu",
        };
        let _ = write!(
            html,
            "<span class=\"icon-btn\" role=\"button\" tabindex=\"0\" aria-label=\"{label}\">{label}</span>"
        );
    }
    html.push_str("</div></div>");

    // 3. Dominant web viewport.
    let _ = write!(
        html,
        "<main class=\"viewport\" aria-label=\"Web viewport\" tabindex=\"0\">{}</main>",
        escape_html(viewport_label)
    );
    html.push_str("</div></div></body></html>");
    html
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

/// Bundled U2 chrome state rendered by [`render_zen_shell_u2_html`].
pub struct ZenShellU2View<'a> {
    /// Core shell (sidebar, workspaces, toolbar, address bar).
    pub shell: &'a DesktopShellState,
    /// Essential pinned tabs above regular tabs.
    pub essentials: &'a rustic_harness::ui_tabs_and_modes::EssentialTabsBar,
    /// Vertical open tabs list.
    pub tabs: &'a rustic_harness::ui_tabs_and_modes::VerticalTabList,
    /// Cohesive grouped address-bar suggestion dropdown.
    pub suggestions: &'a rustic_harness::ui_tabs_and_modes::AddressSuggestionDropdown,
    /// Compact Mode overlay state.
    pub compact: &'a rustic_harness::ui_tabs_and_modes::CompactModeState,
}

/// Render the full U2 Zen-inspired shell (Essential Tabs, vertical open tabs,
/// compact sidebar bottom nav, cohesive grouped suggestions, and Compact Mode
/// edge-reveal overlays) obeying `docs/UI_UX_SPEC.md` restraint rules.
#[must_use]
pub fn render_zen_shell_u2_html(
    theme: &UiTheme,
    view: &ZenShellU2View<'_>,
    window_width: u32,
    window_height: u32,
    viewport_label: &str,
) -> String {
    use rustic_harness::ui_tabs_and_modes::{
        SidebarBottomControl, SuggestionGroup, VERTICAL_TAB_HEIGHT_PX, VerticalTabVisualState,
    };

    let p = &theme.palette;
    let metrics = DesktopLayoutMetrics::compute(window_width, window_height, &view.shell.sidebar);
    let sb_w = metrics.sidebar.width;
    let show_sidebar = !view.compact.enabled || view.compact.sidebar_overlay_visible;
    let show_toolbar = !view.compact.enabled || view.compact.toolbar_overlay_visible;
    let active_ws = view.shell.workspaces.active().id;

    let mut html = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>Rustic</title><style>\
         :root{{\
         --bg-primary:{primary};--bg-sidebar:{sidebar};--bg-secondary:{secondary};\
         --bg-elevated:{elevated};--bg-hover:{hover};--bg-active-tab:{active_tab};\
         --text-primary:{t_primary};--text-secondary:{t_secondary};--text-muted:{t_muted};\
         --border-subtle:{border};--accent-focus:{focus};}}\
         *{{box-sizing:border-box;}}\
         html,body{{margin:0;height:100%;background:var(--bg-primary);color:var(--text-primary);\
         font:{body_px}px/1.4 {font};}}\
         .shell{{position:relative;display:flex;width:{w}px;height:{h}px;background:var(--bg-primary);}}\
         .sidebar{{width:{sb_w}px;height:100%;background:var(--bg-sidebar);\
         border-right:1px solid var(--border-subtle);display:flex;flex-direction:column;\
         padding:{sm}px;gap:{md}px;}}\
         .sidebar.overlay{{position:absolute;left:0;top:0;z-index:20;}}\
         .essentials{{display:flex;flex-wrap:wrap;gap:{xs}px;padding-bottom:{sm}px;\
         border-bottom:1px solid var(--border-subtle);}}\
         .essential{{display:inline-flex;align-items:center;gap:6px;padding:6px {sm}px;\
         border-radius:{tab_r}px;background:var(--bg-secondary);color:var(--text-secondary);}}\
         .notif-dot{{width:6px;height:6px;border-radius:3px;background:var(--accent-focus);}}\
         .tabs-scroll{{flex:1;overflow-y:auto;display:flex;flex-direction:column;gap:2px;}}\
         .vtab{{height:{tab_h}px;display:flex;align-items:center;gap:{sm}px;padding:0 {sm}px;\
         border-radius:{tab_r}px;color:var(--text-secondary);}}\
         .vtab.hovered{{background:var(--bg-hover);}}\
         .vtab.active{{background:var(--bg-active-tab);color:var(--text-primary);}}\
         .vtab-title{{flex:1;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;}}\
         .bottom-nav{{display:flex;align-items:center;justify-content:space-between;\
         padding-top:{sm}px;border-top:1px solid var(--border-subtle);}}\
         .icon-btn{{width:{btn}px;height:{btn}px;display:inline-flex;align-items:center;\
         justify-content:center;border-radius:{btn_r}px;color:var(--text-secondary);}}\
         .main-col{{flex:1;display:flex;flex-direction:column;min-width:0;position:relative;}}\
         .toolbar{{height:{tb_h}px;display:flex;align-items:center;justify-content:space-between;\
         padding:0 {md}px;gap:{md}px;background:var(--bg-primary);\
         border-bottom:1px solid var(--border-subtle);}}\
         .toolbar.overlay{{position:absolute;left:0;right:0;top:0;z-index:20;}}\
         .address-bar{{flex:1;max-width:680px;height:{addr_h}px;border-radius:{addr_r}px;\
         background:var(--bg-secondary);border:1px solid var(--border-subtle);\
         display:flex;align-items:center;padding:0 {md}px;gap:{sm}px;}}\
         .suggestions{{margin:{xs}px auto 0;width:100%;max-width:680px;background:var(--bg-elevated);\
         border:1px solid var(--border-subtle);border-radius:{panel_r}px;padding:{sm}px;}}\
         .sugg-group{{font-size:11px;color:var(--text-muted);padding:{xs}px {sm}px;}}\
         .sugg-row{{display:flex;align-items:center;justify-content:space-between;\
         padding:6px {sm}px;border-radius:{btn_r}px;color:var(--text-primary);}}\
         .sugg-row.selected{{background:var(--bg-hover);}}\
         .sugg-desc{{color:var(--text-secondary);margin-left:{sm}px;}}\
         .sugg-key{{color:var(--text-muted);font-size:12px;}}\
         .viewport{{flex:1;background:var(--bg-primary);padding:{lg}px;}}\
         </style></head><body><div class=\"shell\">",
        primary = p.primary_bg,
        sidebar = p.sidebar_bg,
        secondary = p.secondary_surface,
        elevated = p.elevated_surface,
        hover = p.hover_bg,
        active_tab = p.active_tab_bg,
        t_primary = p.primary_text,
        t_secondary = p.secondary_text,
        t_muted = p.muted_text,
        border = p.subtle_border,
        focus = p.focus_indicator,
        body_px = theme.typography.body_px,
        font = theme.typography.font_family,
        w = metrics.window_width,
        h = metrics.window_height,
        xs = spacing::XS,
        sm = spacing::SM,
        md = spacing::MD,
        lg = spacing::LG,
        tab_r = theme.radii.tab_px,
        btn_r = theme.radii.button_px,
        panel_r = theme.radii.panel_px,
        tab_h = VERTICAL_TAB_HEIGHT_PX,
        btn = TOOLBAR_BUTTON_PX,
        tb_h = TOOLBAR_HEIGHT_PX,
        addr_h = ADDRESS_BAR_HEIGHT_PX,
        addr_r = ADDRESS_BAR_RADIUS_PX,
    );

    if show_sidebar {
        let sb_cls = if view.compact.enabled {
            "sidebar overlay"
        } else {
            "sidebar"
        };
        let _ = write!(
            html,
            "<nav class=\"{sb_cls}\" aria-label=\"Browser sidebar\">"
        );

        // Essential tabs.
        html.push_str("<div class=\"essentials\" aria-label=\"Essential tabs\">");
        for ess in view.essentials.items() {
            let label = ess.title.as_deref().unwrap_or(&ess.url);
            let _ = write!(
                html,
                "<span class=\"essential\" role=\"button\" tabindex=\"0\" aria-label=\"{}\">",
                escape_html(label)
            );
            if view.shell.sidebar.expanded {
                let _ = write!(html, "<span>{}</span>", escape_html(label));
            }
            if ess.has_notification {
                html.push_str(
                    "<span class=\"notif-dot\" aria-label=\"Unread notification\"></span>",
                );
            }
            html.push_str("</span>");
        }
        html.push_str("</div>");

        // Vertical open tabs.
        html.push_str("<div class=\"tabs-scroll\" role=\"tablist\" aria-label=\"Open tabs\">");
        for tab in view.tabs.tabs_in_workspace(active_ws) {
            let cls = match tab.visual_state() {
                VerticalTabVisualState::Active => "vtab active",
                VerticalTabVisualState::Hovered => "vtab hovered",
                _ => "vtab",
            };
            let title = tab.truncated_title(28);
            let _ = write!(
                html,
                "<div class=\"{cls}\" role=\"tab\" aria-selected=\"{}\" tabindex=\"0\">\
                 <span class=\"vtab-title\">{}</span>",
                tab.active,
                escape_html(&title)
            );
            if tab.loading {
                html.push_str("<span aria-label=\"Loading\">...</span>");
            } else if tab.unresponsive {
                html.push_str("<span aria-label=\"Unresponsive\">!</span>");
            } else if tab.muted {
                html.push_str("<span aria-label=\"Muted\">Muted</span>");
            }
            if tab.show_close_button() {
                html.push_str(
                    "<span class=\"icon-btn\" role=\"button\" tabindex=\"0\" aria-label=\"Close tab\">x</span>",
                );
            }
            html.push_str("</div>");
        }
        html.push_str("</div>");

        // Compact bottom sidebar navigation.
        html.push_str("<div class=\"bottom-nav\" aria-label=\"Browser tools\">");
        for ctrl in SidebarBottomControl::ALL {
            let _ = write!(
                html,
                "<span class=\"icon-btn\" role=\"button\" tabindex=\"0\" aria-label=\"{}\">{}</span>",
                ctrl.label(),
                ctrl.label()
            );
        }
        html.push_str("</div></nav>");
    }

    html.push_str("<div class=\"main-col\">");
    if show_toolbar {
        let tb_cls = if view.compact.enabled {
            "toolbar overlay"
        } else {
            "toolbar"
        };
        let _ = write!(
            html,
            "<div class=\"{tb_cls}\" role=\"toolbar\" aria-label=\"Navigation toolbar\">\
             <div class=\"address-bar\"><span role=\"textbox\" tabindex=\"0\" aria-label=\"Address and search bar\">{}</span></div></div>",
            escape_html(&view.shell.toolbar.address_bar.text)
        );
    }

    if view.suggestions.open {
        let selected = view.suggestions.selected();
        html.push_str(
            "<div class=\"suggestions\" role=\"listbox\" aria-label=\"Address suggestions\">",
        );
        for group in SuggestionGroup::ALL {
            let group_items: Vec<_> = view
                .suggestions
                .items()
                .iter()
                .filter(|item| item.group == group)
                .collect();
            if group_items.is_empty() {
                continue;
            }
            let _ = write!(html, "<div class=\"sugg-group\">{}</div>", group.label());
            for item in group_items {
                let is_sel = selected == Some(item);
                let cls = if is_sel {
                    "sugg-row selected"
                } else {
                    "sugg-row"
                };
                let _ = write!(
                    html,
                    "<div class=\"{cls}\" role=\"option\" aria-selected=\"{is_sel}\" tabindex=\"0\">\
                     <span>{}<span class=\"sugg-desc\">{}</span></span>",
                    escape_html(&item.title),
                    escape_html(&item.description)
                );
                if let Some(sc) = &item.shortcut {
                    let _ = write!(html, "<span class=\"sugg-key\">{}</span>", escape_html(sc));
                }
                html.push_str("</div>");
            }
        }
        html.push_str("</div>");
    }

    let _ = write!(
        html,
        "<main class=\"viewport\" aria-label=\"Web viewport\" tabindex=\"0\">{}</main></div></div></body></html>",
        escape_html(viewport_label)
    );
    html
}

/// Render the minimalist New Tab page on the primary browser canvas (`#000000`
/// in OLED Black, `#FAFAFA` in Light; `newtab.composition`,
/// `newtab.shortcuts_and_widgets`, `docs/UI_UX_SPEC.md` §9).
#[must_use]
pub fn render_new_tab_html(
    theme: &UiTheme,
    config: &rustic_harness::ui_tabs_and_modes::NewTabConfig,
    clock_text: Option<&str>,
) -> String {
    let p = &theme.palette;
    let search_w = config.search_width_px.clamp(500, 600);
    let mut html = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>New Tab</title><style>\
         :root{{--bg-primary:{primary};--bg-secondary:{secondary};--bg-hover:{hover};\
         --text-primary:{t_primary};--text-secondary:{t_secondary};--text-muted:{t_muted};\
         --border-subtle:{border};--accent-focus:{focus};}}\
         *{{box-sizing:border-box;}}\
         html,body{{margin:0;min-height:100%;background:var(--bg-primary);color:var(--text-primary);\
         font:{body_px}px/1.4 {font};}}\
         main{{min-height:100vh;display:flex;flex-direction:column;align-items:center;\
         justify-content:center;gap:{xl}px;padding:{xxl}px;background:var(--bg-primary);}}\
         .logo{{font-size:15px;font-weight:500;color:var(--text-secondary);letter-spacing:0.02em;}}\
         .clock{{font-size:13px;color:var(--text-muted);}}\
         .search{{width:{search_w}px;max-width:100%;height:{addr_h}px;border-radius:{addr_r}px;\
         background:var(--bg-secondary);border:1px solid var(--border-subtle);\
         display:flex;align-items:center;padding:0 {lg}px;color:var(--text-secondary);}}\
         .shortcuts{{display:flex;flex-wrap:wrap;justify-content:center;gap:{md}px;max-width:{search_w}px;}}\
         .shortcut{{display:inline-flex;align-items:center;gap:{sm}px;padding:{sm}px {md}px;\
         border-radius:{tab_r}px;color:var(--text-secondary);background:transparent;}}\
         .shortcut:hover{{background:var(--bg-hover);color:var(--text-primary);}}\
         </style></head><body><main aria-label=\"New tab\" tabindex=\"0\">",
        primary = p.primary_bg,
        secondary = p.secondary_surface,
        hover = p.hover_bg,
        t_primary = p.primary_text,
        t_secondary = p.secondary_text,
        t_muted = p.muted_text,
        border = p.subtle_border,
        focus = p.focus_indicator,
        body_px = theme.typography.body_px,
        font = theme.typography.font_family,
        sm = spacing::SM,
        md = spacing::MD,
        lg = spacing::LG,
        xl = spacing::XL,
        xxl = spacing::XXL,
        addr_h = ADDRESS_BAR_HEIGHT_PX,
        addr_r = ADDRESS_BAR_RADIUS_PX,
        tab_r = theme.radii.tab_px,
    );

    if config.show_logo {
        html.push_str("<div class=\"logo\" aria-label=\"Rustic\">Rustic</div>");
    }
    if config.show_clock {
        if let Some(clock) = clock_text {
            let _ = write!(html, "<div class=\"clock\">{}</div>", escape_html(clock));
        }
    }
    html.push_str(
        "<div class=\"search\" role=\"searchbox\" tabindex=\"0\" aria-label=\"Search or enter address\">Search or enter address</div>",
    );
    html.push_str("<nav class=\"shortcuts\" aria-label=\"Shortcuts\">");
    for sc in &config.shortcuts {
        let _ = write!(
            html,
            "<a class=\"shortcut\" href=\"{}\" tabindex=\"0\">{}</a>",
            escape_html(&sc.url),
            escape_html(&sc.title)
        );
    }
    html.push_str("</nav></main></body></html>");
    html
}

/// Render a Split View layout with subtle 1 px dividers, an active pane
/// highlight, and minimal contextual controls (`ui-v1` U3: `modes.split_view`).
#[must_use]
pub fn render_split_view_html(
    theme: &UiTheme,
    split: &rustic_harness::ui_workspace_views::SplitViewState,
    viewport: rustic_harness::ui_shell::LayoutRect,
) -> String {
    let p = &theme.palette;
    let pane_rects = split.compute_pane_rects(viewport);
    let mut html = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>Split View</title><style>\
         :root{{--bg-primary:{primary};--bg-secondary:{secondary};--text-primary:{t_primary};\
         --text-secondary:{t_secondary};--border-subtle:{border};--accent-focus:{focus};}}\
         *{{box-sizing:border-box;}}\
         html,body{{margin:0;background:var(--bg-primary);color:var(--text-primary);\
         font:{body_px}px/1.4 {font};}}\
         .split-stage{{position:relative;width:{w}px;height:{h}px;background:var(--border-subtle);}}\
         .split-pane{{position:absolute;background:var(--bg-primary);display:flex;\
         flex-direction:column;}}\
         .split-pane.active{{outline:1px solid var(--accent-focus);outline-offset:-1px;}}\
         .split-bar{{height:28px;display:flex;align-items:center;justify-content:space-between;\
         padding:0 {sm}px;background:var(--bg-secondary);border-bottom:1px solid var(--border-subtle);\
         font-size:12px;color:var(--text-secondary);}}\
         .split-controls{{display:inline-flex;gap:{xs}px;}}\
         .split-body{{flex:1;padding:{md}px;background:var(--bg-primary);}}\
         </style></head><body><div class=\"split-stage\" role=\"region\" aria-label=\"Split view\">",
        primary = p.primary_bg,
        secondary = p.secondary_surface,
        t_primary = p.primary_text,
        t_secondary = p.secondary_text,
        border = p.subtle_border,
        focus = p.focus_indicator,
        body_px = theme.typography.body_px,
        font = theme.typography.font_family,
        w = viewport.width,
        h = viewport.height,
        xs = spacing::XS,
        sm = spacing::SM,
        md = spacing::MD,
    );

    for pane_rect in &pane_rects {
        let pane = split
            .panes()
            .iter()
            .find(|item| item.id == pane_rect.pane_id);
        let title = pane.map_or("Tab", |item| item.title.as_str());
        let url = pane.map_or("", |item| item.url.as_str());
        let cls = if pane_rect.active {
            "split-pane active"
        } else {
            "split-pane"
        };
        let x = pane_rect.rect.x.saturating_sub(viewport.x);
        let y = pane_rect.rect.y.saturating_sub(viewport.y);
        let _ = write!(
            html,
            "<section class=\"{cls}\" style=\"left:{x}px;top:{y}px;width:{w}px;height:{h}px;\" \
             aria-label=\"{title}\" data-active=\"{active}\">\
             <div class=\"split-bar\"><span>{title}</span><div class=\"split-controls\">",
            w = pane_rect.rect.width,
            h = pane_rect.rect.height,
            title = escape_html(title),
            active = pane_rect.active,
        );
        if pane_rect.active {
            for ctrl in split.contextual_controls() {
                let _ = write!(
                    html,
                    "<button type=\"button\" aria-label=\"{}\">{}</button>",
                    escape_html(ctrl.label()),
                    escape_html(ctrl.icon_name()),
                );
            }
        }
        let _ = write!(
            html,
            "</div></div><div class=\"split-body\">{}</div></section>",
            escape_html(url),
        );
    }

    html.push_str("</div></body></html>");
    html
}

/// Render a unified Zen context menu (`ui-v1` U3: `overlays.context_menus`).
#[must_use]
pub fn render_context_menu_html(
    theme: &UiTheme,
    menu: &rustic_harness::ui_workspace_views::UiContextMenu,
) -> String {
    let p = &theme.palette;
    let mut html = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>Menu</title><style>\
         :root{{--bg-elevated:{elevated};--bg-hover:{hover};--text-primary:{t_primary};\
         --text-secondary:{t_secondary};--text-muted:{t_muted};--border-subtle:{border};}}\
         *{{box-sizing:border-box;}}\
         body{{margin:0;background:transparent;font:{body_px}px/1.4 {font};}}\
         .menu{{width:240px;padding:{xs}px;border-radius:{r}px;background:var(--bg-elevated);\
         border:1px solid var(--border-subtle);color:var(--text-primary);}}\
         .menu-item{{height:{row_h}px;display:flex;align-items:center;gap:{sm}px;\
         padding:0 {sm}px;border-radius:{btn_r}px;color:var(--text-primary);}}\
         .menu-item:hover{{background:var(--bg-hover);}}\
         .menu-item[aria-disabled=\"true\"]{{color:var(--text-muted);}}\
         .menu-icon{{width:{icon_px}px;height:{icon_px}px;display:inline-flex;\
         align-items:center;justify-content:center;color:var(--text-secondary);flex-shrink:0;}}\
         .menu-label{{flex:1;}}\
         .menu-shortcut{{color:var(--text-muted);font-size:12px;margin-left:auto;}}\
         .menu-sep{{height:1px;background:var(--border-subtle);margin:{xs}px 0;}}\
         </style></head><body><div class=\"menu\" role=\"menu\" aria-label=\"{aria}\">",
        elevated = p.elevated_surface,
        hover = p.hover_bg,
        t_primary = p.primary_text,
        t_secondary = p.secondary_text,
        t_muted = p.muted_text,
        border = p.subtle_border,
        body_px = theme.typography.body_px,
        font = theme.typography.font_family,
        xs = spacing::XS,
        sm = spacing::SM,
        r = theme.radii.panel_px,
        btn_r = theme.radii.button_px,
        row_h = menu.row_height_px,
        icon_px = menu.icon_size_px,
        aria = escape_html(menu.kind.aria_label()),
    );

    for entry in &menu.entries {
        match entry {
            rustic_harness::ui_workspace_views::UiMenuEntry::Separator => {
                html.push_str("<div class=\"menu-sep\" role=\"separator\"></div>");
            }
            rustic_harness::ui_workspace_views::UiMenuEntry::Item(item) => {
                let _ = write!(
                    html,
                    "<div class=\"menu-item\" role=\"menuitem\" tabindex=\"0\" aria-disabled=\"{}\" data-cmd=\"{}\">\
                     <span class=\"menu-icon\" data-icon=\"{}\"></span>\
                     <span class=\"menu-label\">{}</span>",
                    item.disabled,
                    escape_html(item.id),
                    escape_html(item.icon),
                    escape_html(item.label),
                );
                if let Some(shortcut) = item.shortcut {
                    let _ = write!(
                        html,
                        "<span class=\"menu-shortcut\">{}</span>",
                        escape_html(shortcut)
                    );
                } else if item.has_submenu {
                    html.push_str(
                        "<span class=\"menu-shortcut\" aria-hidden=\"true\">&#8250;</span>",
                    );
                }
                html.push_str("</div>");
            }
        }
    }

    html.push_str("</div></body></html>");
    html
}

/// Render a lightweight floating tab preview panel (`ui-v1` U3: `overlays.tab_preview`).
#[must_use]
pub fn render_tab_preview_html(
    theme: &UiTheme,
    preview: &rustic_harness::ui_workspace_views::TabPreviewPanel,
) -> String {
    let p = &theme.palette;
    let mut html = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>Tab Preview</title><style>\
         :root{{--bg-elevated:{elevated};--bg-secondary:{secondary};--text-primary:{t_primary};\
         --text-muted:{t_muted};--border-subtle:{border};}}\
         *{{box-sizing:border-box;}}\
         body{{margin:0;background:transparent;font:{body_px}px/1.4 {font};}}\
         .preview{{width:{w}px;padding:{sm}px;border-radius:{r}px;background:var(--bg-elevated);\
         border:1px solid var(--border-subtle);color:var(--text-primary);}}\
         .preview-head{{display:flex;align-items:center;gap:{sm}px;margin-bottom:{sm}px;}}\
         .preview-title{{flex:1;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;}}\
         .preview-thumb{{width:{tw}px;height:{th}px;border-radius:{btn_r}px;\
         background:var(--bg-secondary);border:1px solid var(--border-subtle);\
         display:flex;align-items:center;justify-content:center;color:var(--text-muted);font-size:12px;}}\
         </style></head><body><aside class=\"preview\" role=\"dialog\" aria-label=\"Tab preview\">\
         <div class=\"preview-head\"><span class=\"favicon\">{fav}</span>\
         <span class=\"preview-title\">{title}</span>",
        elevated = p.elevated_surface,
        secondary = p.secondary_surface,
        t_primary = p.primary_text,
        t_muted = p.muted_text,
        border = p.subtle_border,
        body_px = theme.typography.body_px,
        font = theme.typography.font_family,
        w = preview.rect.width,
        tw = preview.thumbnail_width_px,
        th = preview.thumbnail_height_px,
        sm = spacing::SM,
        r = theme.radii.panel_px,
        btn_r = theme.radii.button_px,
        fav = escape_html(&preview.favicon),
        title = escape_html(&preview.title),
    );
    if preview.show_open_control {
        html.push_str("<button type=\"button\" aria-label=\"Open tab\">Open</button>");
    }
    if preview.show_close_control {
        html.push_str("<button type=\"button\" aria-label=\"Close tab\">Close</button>");
    }
    let _ = write!(
        html,
        "</div><div class=\"preview-thumb\" aria-label=\"Page thumbnail\">{}</div></aside></body></html>",
        escape_html(&preview.thumbnail_label),
    );
    html
}

/// Render the in-viewport two-column Settings page (`ui-v1` U3:
/// `settings.two_column_layout`, `settings.appearance_controls`).
#[must_use]
pub fn render_settings_page_html(
    theme: &UiTheme,
    view: &rustic_harness::ui_workspace_views::SettingsViewState,
    appearance: &rustic_harness::ui_workspace_views::AppearanceSettingsState,
    os_dark: bool,
) -> String {
    let p = &theme.palette;
    let preview = appearance.live_preview(os_dark, false, None, theme.reduced_motion);
    let pp = &preview.theme.palette;

    let mut html = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>Settings</title><style>\
         :root{{--bg-primary:{primary};--bg-sidebar:{sidebar};--bg-secondary:{secondary};\
         --bg-hover:{hover};--bg-active:{active};--text-primary:{t_primary};\
         --text-secondary:{t_secondary};--text-muted:{t_muted};--border-subtle:{border};\
         --accent-focus:{focus};}}\
         *{{box-sizing:border-box;}}\
         html,body{{margin:0;min-height:100%;background:var(--bg-primary);color:var(--text-primary);\
         font:{body_px}px/1.4 {font};}}\
         .settings-shell{{display:flex;min-height:100vh;background:var(--bg-primary);}}\
         .settings-nav{{width:{nav_w}px;padding:{lg}px {sm}px;background:var(--bg-sidebar);\
         border-right:1px solid var(--border-subtle);display:flex;flex-direction:column;gap:{xs}px;}}\
         .settings-cat{{display:flex;align-items:center;gap:{sm}px;height:34px;padding:0 {md}px;\
         border-radius:{tab_r}px;color:var(--text-secondary);}}\
         .settings-cat.active{{background:var(--bg-active);color:var(--text-primary);}}\
         .settings-content{{flex:1;max-width:760px;padding:{xxl}px;}}\
         .settings-row{{display:flex;align-items:center;justify-content:space-between;gap:{lg}px;\
         padding:{md}px 0;border-bottom:1px solid var(--border-subtle);}}\
         .settings-desc{{color:var(--text-muted);font-size:12px;}}\
         .live-preview{{margin-top:{xl}px;padding:{md}px;border-radius:{r}px;\
         background:{prev_bg};border:1px solid {prev_border};color:{prev_text};}}\
         </style></head><body><div class=\"settings-shell\">",
        primary = p.primary_bg,
        sidebar = p.sidebar_bg,
        secondary = p.secondary_surface,
        hover = p.hover_bg,
        active = p.active_tab_bg,
        t_primary = p.primary_text,
        t_secondary = p.secondary_text,
        t_muted = p.muted_text,
        border = p.subtle_border,
        focus = p.focus_indicator,
        body_px = theme.typography.body_px,
        font = theme.typography.font_family,
        nav_w = view.nav_width_px,
        xs = spacing::XS,
        sm = spacing::SM,
        md = spacing::MD,
        lg = spacing::LG,
        xl = spacing::XL,
        xxl = spacing::XXL,
        tab_r = theme.radii.tab_px,
        r = preview.corner_radius_px,
        prev_bg = pp.primary_bg,
        prev_border = pp.subtle_border,
        prev_text = pp.primary_text,
    );

    html.push_str("<nav class=\"settings-nav\" aria-label=\"Settings categories\">");
    for cat in view.categories() {
        let is_active = *cat == view.active_category;
        let cls = if is_active {
            "settings-cat active"
        } else {
            "settings-cat"
        };
        let _ = write!(
            html,
            "<a class=\"{cls}\" tabindex=\"0\" aria-current=\"{current}\" data-icon=\"{icon}\">{label}</a>",
            current = if is_active { "page" } else { "false" },
            icon = escape_html(cat.icon_name()),
            label = escape_html(cat.label()),
        );
    }
    html.push_str("</nav><main class=\"settings-content\" aria-label=\"Settings content\">");
    let _ = write!(
        html,
        "<h1>{}</h1>",
        escape_html(view.active_category.label()),
    );

    for row in appearance.controls() {
        let _ = write!(
            html,
            "<div class=\"settings-row\" data-setting=\"{id}\">\
             <div><div>{label}</div><div class=\"settings-desc\">{desc}</div></div><div>",
            id = escape_html(row.id),
            label = escape_html(row.label),
            desc = escape_html(row.description),
        );
        match row.control {
            rustic_harness::ui_workspace_views::SettingsControlKind::Toggle(checked) => {
                let _ = write!(
                    html,
                    "<button type=\"button\" role=\"switch\" aria-checked=\"{checked}\">{}</button>",
                    if checked { "On" } else { "Off" }
                );
            }
            rustic_harness::ui_workspace_views::SettingsControlKind::Slider {
                value,
                min,
                max,
                unit,
                ..
            } => {
                let _ = write!(
                    html,
                    "<input type=\"range\" min=\"{min}\" max=\"{max}\" value=\"{value}\" aria-label=\"{}\"> {value}{unit}",
                    escape_html(row.label),
                );
            }
            rustic_harness::ui_workspace_views::SettingsControlKind::Dropdown {
                selected,
                options,
            } => {
                let _ = write!(html, "<select aria-label=\"{}\">", escape_html(row.label));
                for opt in options {
                    let sel = if *opt == selected { " selected" } else { "" };
                    let _ = write!(html, "<option{sel}>{}</option>", escape_html(opt));
                }
                html.push_str("</select>");
            }
            rustic_harness::ui_workspace_views::SettingsControlKind::AccentSelector {
                selected,
                presets,
            } => {
                let _ = write!(
                    html,
                    "<div role=\"radiogroup\" aria-label=\"Accent color\" data-selected=\"{}\">",
                    selected.map_or_else(|| "system".to_string(), |c| c.to_string()),
                );
                for (name, color) in presets {
                    let _ = write!(
                        html,
                        "<button type=\"button\" aria-label=\"{}\" style=\"background:{color};\"></button>",
                        escape_html(name),
                    );
                }
                html.push_str("</div>");
            }
        }
        html.push_str("</div></div>");
    }

    let _ = write!(
        html,
        "<section class=\"live-preview\" aria-label=\"Appearance live preview\">\
         Preview: {} · Sidebar {}px · Radius {}px</section></main></div></body></html>",
        escape_html(appearance.appearance_mode.label()),
        preview.sidebar_width_px,
        preview.corner_radius_px,
    );
    html
}
