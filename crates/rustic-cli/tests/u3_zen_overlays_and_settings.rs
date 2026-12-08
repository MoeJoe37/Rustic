//! U3 renderer tests verifying Split View, Unified Context Menus, Tab Preview,
//! and Two-Column Settings HTML render cleanly in OLED Black and Light modes
//! with strict visual restraint (`ui-v1` U3).

use rustic_cli::zen_shell::{
    render_context_menu_html, render_settings_page_html, render_split_view_html,
    render_tab_preview_html,
};
use rustic_harness::ui_shell::LayoutRect;
use rustic_harness::ui_theme::ThemeController;
use rustic_harness::ui_workspace_views::{
    AppearanceSettingsState, SettingsViewState, SplitPane, SplitViewState, TabPreviewPanel,
    UiMenuContext, UiMenuKind, build_zen_context_menu,
};

fn assert_restrained_css(html: &str) {
    assert!(!html.contains("linear-gradient"));
    assert!(!html.contains("radial-gradient"));
    assert!(!html.contains("backdrop-filter"));
    assert!(!html.contains("box-shadow:0 0 20px"));
}

#[test]
fn u3_split_view_menus_tab_preview_and_settings_render_with_oled_and_restraint() {
    let oled = ThemeController::new(true, false, None, false);
    let light = ThemeController::new(false, false, None, false);

    // 1. Split view in OLED Black.
    let split = SplitViewState::side_by_side(
        SplitPane {
            id: 1,
            tab_id: 101,
            title: "Rustic Docs".to_string(),
            url: "https://docs.rs".to_string(),
        },
        SplitPane {
            id: 2,
            tab_id: 102,
            title: "GitHub".to_string(),
            url: "https://github.com".to_string(),
        },
    );
    let split_html = render_split_view_html(
        oled.theme(),
        &split,
        LayoutRect {
            x: 250,
            y: 48,
            width: 1670,
            height: 1032,
        },
    );
    assert!(split_html.contains("--bg-primary:#000000"));
    assert!(split_html.contains("aria-label=\"Split view\""));
    assert!(split_html.contains("data-active=\"true\""));
    assert!(split_html.contains("Swap panes"));
    assert_restrained_css(&split_html);

    // 2. Unified context menu (Tab menu) in OLED Black.
    let menu = build_zen_context_menu(UiMenuKind::Tab, &UiMenuContext::default());
    let menu_html = render_context_menu_html(oled.theme(), &menu);
    assert!(menu_html.contains("role=\"menu\""));
    assert!(menu_html.contains("role=\"separator\""));
    assert!(menu_html.contains("Ctrl+T"));
    assert!(menu_html.contains("Ctrl+W"));
    assert!(menu_html.contains("Move to Workspace"));
    assert!(menu_html.contains("Split View"));
    assert_restrained_css(&menu_html);

    // 3. Lightweight floating tab preview.
    let preview = TabPreviewPanel::anchored(
        101,
        "R",
        "Rustic Browser",
        "rustic.local",
        "Viewport snapshot",
        (256, 120),
        (1920, 1080),
    );
    let preview_html = render_tab_preview_html(oled.theme(), &preview);
    assert!(preview_html.contains("aria-label=\"Tab preview\""));
    assert!(preview_html.contains("aria-label=\"Page thumbnail\""));
    assert!(preview_html.contains("Open tab"));
    assert!(preview_html.contains("Close tab"));
    assert_restrained_css(&preview_html);

    // 4. Two-column Settings page in OLED Black and Light.
    let view = SettingsViewState::default();
    let appearance = AppearanceSettingsState::default();
    let settings_oled = render_settings_page_html(oled.theme(), &view, &appearance, true);
    assert!(settings_oled.contains("--bg-primary:#000000"));
    assert!(settings_oled.contains("aria-label=\"Settings categories\""));
    assert!(settings_oled.contains("Keyboard Shortcuts"));
    assert!(settings_oled.contains("Appearance live preview"));
    assert!(settings_oled.contains("role=\"switch\""));
    assert!(settings_oled.contains("type=\"range\""));
    assert!(settings_oled.contains("<select"));
    assert!(settings_oled.contains("role=\"radiogroup\""));
    assert_restrained_css(&settings_oled);

    let settings_light = render_settings_page_html(light.theme(), &view, &appearance, false);
    assert!(settings_light.contains("--bg-primary:#FAFAFA"));
    assert_restrained_css(&settings_light);
}
