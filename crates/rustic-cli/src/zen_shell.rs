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
