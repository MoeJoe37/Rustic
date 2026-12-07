//! Integration tests for rendered U2 Zen shell (essential tabs, vertical tabs,
//! bottom controls, grouped suggestions, compact mode) and minimalist New Tab
//! page in OLED Black and Light appearances.

use rustic_a11y::{LiveState, Role, TreeLimits};
use rustic_cli::zen_shell::{ZenShellU2View, render_new_tab_html, render_zen_shell_u2_html};
use rustic_harness::ui_shell::DesktopShellState;
use rustic_harness::ui_tabs_and_modes::{
    AddressSuggestion, AddressSuggestionDropdown, CompactModeState, EssentialTabsBar, NewTabConfig,
    SuggestionGroup, VerticalTabList,
};
use rustic_harness::ui_theme::{AppearanceMode, ThemeController};
use rustic_html::HtmlDocumentParser;

fn parse_ax(html: &str) -> rustic_a11y::AxTree {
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

#[test]
fn u2_zen_shell_and_minimalist_new_tab_render_cleanly_in_oled_and_light() {
    let shell = DesktopShellState::default();
    let mut essentials = EssentialTabsBar::default();
    essentials.set_notification(2, true);
    let mut tabs = VerticalTabList::default();
    tabs.open(
        1,
        "Rustic Browser Engine",
        "https://rusticbrowser.org/",
        "globe",
    );
    let mut suggestions = AddressSuggestionDropdown::default();
    suggestions.set_items(vec![
        AddressSuggestion {
            group: SuggestionGroup::Search,
            icon: "search".into(),
            title: "zen browser".into(),
            description: "Search".into(),
            shortcut: None,
        },
        AddressSuggestion {
            group: SuggestionGroup::Actions,
            icon: "settings".into(),
            title: "Toggle Compact Mode".into(),
            description: "Action".into(),
            shortcut: Some("Alt+C".into()),
        },
    ]);
    let compact = CompactModeState::default();

    let mut ctrl = ThemeController::new(true, false, None, false);
    let view = ZenShellU2View {
        shell: &shell,
        essentials: &essentials,
        tabs: &tabs,
        suggestions: &suggestions,
        compact: &compact,
    };
    let shell_html = render_zen_shell_u2_html(ctrl.theme(), &view, 1920, 1080, "Viewport");
    assert!(shell_html.contains("--bg-primary:#000000"));
    assert!(shell_html.contains("GitHub"));
    assert!(shell_html.contains("Rustic Browser Engine"));
    assert!(shell_html.contains("Search suggestions"));
    assert!(shell_html.contains("Browser actions"));
    assert!(shell_html.contains("Bookmarks"));
    assert!(shell_html.contains("Settings"));
    for forbidden in [
        "linear-gradient",
        "radial-gradient",
        "backdrop-filter",
        "box-shadow",
    ] {
        assert!(!shell_html.contains(forbidden));
    }
    let ax_shell = parse_ax(&shell_html);
    assert!(ax_shell.nodes.iter().any(|n| n.role == Role::Navigation));
    assert!(ax_shell.nodes.iter().any(|n| n.role == Role::Main));

    // Minimalist New Tab page in OLED Black and Light.
    let nt_cfg = NewTabConfig::default();
    let oled_nt = render_new_tab_html(ctrl.theme(), &nt_cfg, Some("Monday · 09:41"));
    assert!(oled_nt.contains("--bg-primary:#000000"));
    assert!(oled_nt.contains("width:560px"));
    assert!(oled_nt.contains("Monday · 09:41"));
    assert!(oled_nt.contains("GitHub"));
    for forbidden in [
        "linear-gradient",
        "radial-gradient",
        "backdrop-filter",
        "box-shadow",
    ] {
        assert!(!oled_nt.contains(forbidden));
    }
    let ax_nt = parse_ax(&oled_nt);
    assert!(
        ax_nt
            .nodes
            .iter()
            .any(|n| n.role == Role::Main && n.name.eq_ignore_ascii_case("New tab"))
    );
    assert!(ax_nt.nodes.iter().filter(|n| n.states.focusable).count() >= 7);

    ctrl.set_mode(AppearanceMode::Light);
    let light_nt = render_new_tab_html(ctrl.theme(), &nt_cfg, None);
    assert!(light_nt.contains("--bg-primary:#FAFAFA"));
}
