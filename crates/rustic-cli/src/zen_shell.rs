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
