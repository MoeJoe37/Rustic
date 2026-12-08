//! U4 end-to-end Design Validation Checklist Gate (`ui-v1`:
//! `polish.animations_and_states`, `polish.restraint_audit`).
//!
//! Renders every Zen browser UI surface across OLED Black and Light themes and
//! verifies the entire suite passes `run_design_validation_gate` with zero
//! visual-restraint, OLED-fidelity, contrast, layout, or keyboard-a11y issues.

use rustic_cli::zen_shell::{
    ZenShellU2View, render_context_menu_html, render_new_tab_html, render_settings_page_html,
    render_split_view_html, render_tab_preview_html, render_zen_shell_html,
    render_zen_shell_u2_html,
};
use rustic_harness::ui_quality::{DesignValidationInput, UiMotionSpec, run_design_validation_gate};
use rustic_harness::ui_shell::{DesktopShellState, LayoutRect};
use rustic_harness::ui_tabs_and_modes::{
    AddressSuggestionDropdown, CompactModeState, EssentialTabsBar, NewTabConfig, VerticalTabList,
};
use rustic_harness::ui_theme::ThemeController;
use rustic_harness::ui_workspace_views::{
    AppearanceSettingsState, SettingsViewState, SplitPane, SplitViewState, TabPreviewPanel,
    UiMenuContext, UiMenuKind, build_zen_context_menu,
};

#[test]
fn full_zen_browser_ui_passes_design_validation_checklist_gate() {
    let oled = ThemeController::new(true, false, None, false);
    let light = ThemeController::new(false, false, None, false);

    let shell = DesktopShellState::default();
    let essentials = EssentialTabsBar::default();
    let mut tabs = VerticalTabList::default();
    let active_ws = shell.workspaces.active().id;
    let _ = tabs.open(active_ws, "R", "Rustic Engine", "https://rustic.local");
    let suggestions = AddressSuggestionDropdown::default();
    let compact = CompactModeState::default();
    let u2_view = ZenShellU2View {
        shell: &shell,
        essentials: &essentials,
        tabs: &tabs,
        suggestions: &suggestions,
        compact: &compact,
    };
    let new_tab_cfg = NewTabConfig::default();
    let split = SplitViewState::side_by_side(
        SplitPane {
            id: 1,
            tab_id: 1,
            title: "Docs".to_string(),
            url: "https://docs.rs".to_string(),
        },
        SplitPane {
            id: 2,
            tab_id: 2,
            title: "GitHub".to_string(),
            url: "https://github.com".to_string(),
        },
    );
    let viewport = LayoutRect {
        x: 250,
        y: 48,
        width: 1670,
        height: 1032,
    };
    let preview = TabPreviewPanel::anchored(
        1,
        "R",
        "Rustic Engine",
        "rustic.local",
        "Thumbnail",
        (256, 120),
        (1920, 1080),
    );
    let settings_view = SettingsViewState::default();
    let appearance = AppearanceSettingsState::default();
    let menu_ctx = UiMenuContext::default();

    let mut owned_surfaces: Vec<(String, String)> = Vec::new();
    for (mode_name, theme, os_dark) in [
        ("oled", oled.theme(), true),
        ("light", light.theme(), false),
    ] {
        owned_surfaces.push((
            format!("shell-u1-{mode_name}"),
            render_zen_shell_html(theme, &shell, 1920, 1080, "https://example.org"),
        ));
        owned_surfaces.push((
            format!("shell-u2-{mode_name}"),
            render_zen_shell_u2_html(theme, &u2_view, 1920, 1080, "https://example.org"),
        ));
        owned_surfaces.push((
            format!("new-tab-{mode_name}"),
            render_new_tab_html(theme, &new_tab_cfg, Some("09:41")),
        ));
        owned_surfaces.push((
            format!("split-view-{mode_name}"),
            render_split_view_html(theme, &split, viewport),
        ));
        owned_surfaces.push((
            format!("tab-preview-{mode_name}"),
            render_tab_preview_html(theme, &preview),
        ));
        owned_surfaces.push((
            format!("settings-{mode_name}"),
            render_settings_page_html(theme, &settings_view, &appearance, os_dark),
        ));
        for kind in UiMenuKind::ALL {
            let menu = build_zen_context_menu(kind, &menu_ctx);
            owned_surfaces.push((
                format!("menu-{kind:?}-{mode_name}"),
                render_context_menu_html(theme, &menu),
            ));
        }
    }

    let surface_refs: Vec<(&str, &str)> = owned_surfaces
        .iter()
        .map(|(name, html)| (name.as_str(), html.as_str()))
        .collect();
    let motion = UiMotionSpec::for_reduced_motion(false);
    let reduced = UiMotionSpec::for_reduced_motion(true);
    let window_sizes = [(1920, 1080), (1366, 768), (1440, 900)];

    let report = run_design_validation_gate(&DesignValidationInput {
        motion: &motion,
        reduced_motion: &reduced,
        sidebar: &shell.sidebar,
        window_sizes: &window_sizes,
        rendered_surfaces: &surface_refs,
    });

    assert_eq!(owned_surfaces.len(), 24);
    assert!(
        report.passed(),
        "Design Validation Gate failed with {} issues: {:?}",
        report.issues.len(),
        report.issues
    );
}
