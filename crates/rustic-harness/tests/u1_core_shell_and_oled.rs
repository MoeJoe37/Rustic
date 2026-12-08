//! Integration tests for `ui-v1` U1 — Core shell, OLED theme and proportions:
//! - `tokens.system_theme`
//! - `tokens.oled_palette`
//! - `tokens.light_palette`
//! - `tokens.accent_and_consistency`
//! - `tokens.typography_icons_spacing`
//! - `modes.desktop_proportions`
//! - `sidebar.layout_and_collapse`
//! - `sidebar.workspaces`
//! - `toolbar.nav_controls`
//! - `toolbar.address_bar`

use rustic_harness::tokens::Rgb;
use rustic_harness::ui_shell::{
    ADDRESS_BAR_HEIGHT_PX, ADDRESS_BAR_RADIUS_PX, DesktopLayoutMetrics, DesktopShellState,
    RightToolbarControl, SIDEBAR_COLLAPSED_MAX_PX, SIDEBAR_COLLAPSED_MIN_PX,
    SIDEBAR_EXPANDED_MAX_PX, SIDEBAR_EXPANDED_MIN_PX, SecurityIndicator, SidebarState,
    WorkspaceIcon, WorkspaceManager,
};
use rustic_harness::ui_theme::{
    AccentUsage, AppearanceMode, BrowserSurface, LIGHT_PALETTE, OLED_BLACK_PALETTE,
    ResolvedAppearance, ThemeController, UiIconSpec, UiRadii, UiTypography, spacing,
};

#[test]
fn system_theme_defaults_to_follow_system_and_switches_live_without_restart() {
    // Default Follow System + OS dark => OLED Black.
    let mut controller = ThemeController::new(true, false, None, false);
    assert_eq!(controller.theme().mode, AppearanceMode::FollowSystem);
    assert_eq!(controller.theme().resolved, ResolvedAppearance::OledBlack);
    assert_eq!(controller.theme().palette.primary_bg, Rgb::hex(0x000000));

    // Live OS switch to light updates immediately with no layout shift or restart.
    let transition = controller
        .on_os_appearance_change(false, false, None, false)
        .expect("live OS transition");
    assert_eq!(transition.from, ResolvedAppearance::OledBlack);
    assert_eq!(transition.to, ResolvedAppearance::Light);
    assert!(!transition.causes_layout_shift);
    assert!(!transition.requires_restart);
    assert_eq!(transition.duration_ms, 150);

    // Manual override ignores OS changes until FollowSystem is re-selected.
    controller.set_mode(AppearanceMode::Dark);
    assert_eq!(controller.theme().resolved, ResolvedAppearance::Dark);
    assert!(
        controller
            .on_os_appearance_change(false, false, None, false)
            .is_none()
    );
    assert_eq!(controller.theme().resolved, ResolvedAppearance::Dark);

    // Re-selecting FollowSystem resumes tracking OS light mode.
    let back_to_system = controller
        .set_mode(AppearanceMode::FollowSystem)
        .expect("resumed OS light");
    assert_eq!(back_to_system.to, ResolvedAppearance::Light);

    // Reduced motion removes cross-fade duration.
    let reduced = controller
        .on_os_appearance_change(true, false, None, true)
        .expect("reduced motion transition");
    assert_eq!(reduced.duration_ms, 0);
}

#[test]
fn oled_black_and_light_palettes_match_spec_and_maintain_cross_surface_consistency() {
    // Exact OLED Black values from docs/UI_UX_SPEC.md §3.
    assert_eq!(OLED_BLACK_PALETTE.primary_bg, Rgb::hex(0x000000));
    assert_eq!(OLED_BLACK_PALETTE.sidebar_bg, Rgb::hex(0x050505));
    assert_eq!(OLED_BLACK_PALETTE.secondary_surface, Rgb::hex(0x0B0B0B));
    assert_eq!(OLED_BLACK_PALETTE.elevated_surface, Rgb::hex(0x111111));
    assert_eq!(OLED_BLACK_PALETTE.hover_bg, Rgb::hex(0x191919));
    assert_eq!(OLED_BLACK_PALETTE.active_tab_bg, Rgb::hex(0x202020));
    assert_eq!(OLED_BLACK_PALETTE.primary_text, Rgb::hex(0xF2F2F2));
    assert_eq!(OLED_BLACK_PALETTE.secondary_text, Rgb::hex(0xA1A1AA));
    assert_eq!(OLED_BLACK_PALETTE.muted_text, Rgb::hex(0x71717A));
    assert_eq!(OLED_BLACK_PALETTE.subtle_border, Rgb::hex(0x242424));

    // Light palette is purpose-designed off-white (not a naive RGB inversion of dark).
    assert_ne!(LIGHT_PALETTE.primary_bg, Rgb::hex(0xFFFFFF));
    assert!(LIGHT_PALETTE.primary_bg.luminance() > 0.9);
    assert!(LIGHT_PALETTE.primary_text.luminance() < 0.05);

    // All 4 appearance modes pass 11-surface WCAG AA consistency checks.
    for mode in AppearanceMode::ALL {
        let mut ctrl = ThemeController::new(true, false, Some(Rgb::hex(0x3B82F6)), false);
        ctrl.set_mode(mode);
        let theme = ctrl.theme();
        assert_eq!(BrowserSurface::ALL.len(), 11);
        assert!(
            theme.consistency_violations().is_empty(),
            "{mode:?} violations: {:?}",
            theme.consistency_violations()
        );
    }

    // Accent usage policy allows sparse indicators and forbids large background fills.
    assert!(AccentUsage::KeyboardFocus.is_allowed());
    assert!(AccentUsage::SelectedWorkspaceIndicator.is_allowed());
    assert!(AccentUsage::ActiveStateIndicator.is_allowed());
    assert!(!AccentUsage::LargeBackgroundFill.is_allowed());

    // Typography, icon sizing, spacing scale, and selective radii match §14 & §15.
    let typo = UiTypography::default();
    assert!(typo.font_family.contains("Inter"));
    assert!(typo.font_family.contains("Geist"));
    assert!(typo.font_family.contains("SF Pro"));
    assert!(typo.font_family.contains("Segoe UI Variable"));
    let icons = UiIconSpec::default();
    assert!((16..=19).contains(&icons.toolbar_px));
    assert!((17..=20).contains(&icons.sidebar_px));
    assert_eq!(icons.menu_px, 16);
    assert_eq!(spacing::SCALE, [4, 8, 12, 16, 24, 32]);
    let radii = UiRadii::default();
    assert!((10..=14).contains(&radii.address_bar_px));
}

#[test]
fn desktop_proportions_sidebar_collapse_workspaces_toolbar_and_address_bar_meet_spec() {
    let mut shell = DesktopShellState::default();

    // Proportions at 1920x1080 and 1366x768: viewport dominates the window.
    for (w, h) in [(1920, 1080), (1366, 768)] {
        let m = DesktopLayoutMetrics::compute(w, h, &shell.sidebar);
        assert!((SIDEBAR_EXPANDED_MIN_PX..=SIDEBAR_EXPANDED_MAX_PX).contains(&m.sidebar.width));
        assert!(
            m.viewport_area_ratio() >= 0.75,
            "{w}x{h} viewport share {:.2} too small",
            m.viewport_area_ratio()
        );
        assert_eq!(m.address_bar.height, ADDRESS_BAR_HEIGHT_PX);
        assert!((38..=42).contains(&m.address_bar.height));
        assert!((10..=14).contains(&ADDRESS_BAR_RADIUS_PX));
    }

    // Sidebar collapse/expand, clamping, hover tooltips, and independent scroll.
    let mut sb = SidebarState::default();
    sb.set_expanded_width(999);
    assert_eq!(sb.expanded_width_px, SIDEBAR_EXPANDED_MAX_PX);
    sb.set_collapsed_width(10);
    assert_eq!(sb.collapsed_width_px, SIDEBAR_COLLAPSED_MIN_PX);
    assert!(!sb.show_hover_tooltips());
    sb.toggle();
    assert!(sb.show_hover_tooltips());
    assert!((SIDEBAR_COLLAPSED_MIN_PX..=SIDEBAR_COLLAPSED_MAX_PX).contains(&sb.current_width()));
    assert!((180..=240).contains(&sb.transition_duration_ms(false)));
    assert_eq!(sb.transition_duration_ms(true), 0);
    sb.scroll_tabs(120, 500);
    assert_eq!(sb.tab_scroll_y, 120);

    // Workspaces: 5 defaults, switch, create, rename, move tab, safe delete.
    let mut ws = WorkspaceManager::default();
    let names: Vec<&str> = ws.workspaces().iter().map(|w| w.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "Personal",
            "Work",
            "Development",
            "Research",
            "Entertainment"
        ]
    );
    let custom_id = ws
        .create("Design", WorkspaceIcon::Layers, Some(Rgb::hex(0x0EA5E9)))
        .expect("create workspace");
    assert!(ws.switch_to(custom_id));
    assert_eq!(ws.active().name, "Design");
    assert!(ws.rename(custom_id, "Product"));
    assert_eq!(ws.active().name, "Product");
    assert!(ws.move_tab(42, custom_id));
    assert_eq!(ws.active().tab_ids, vec![42]);
    assert!(ws.delete(custom_id));
    assert_eq!(ws.active().name, "Personal");

    // Toolbar left/right restrained controls + contextual Media button.
    assert_eq!(shell.toolbar.left_controls(), ["Back", "Forward", "Reload"]);
    shell.toolbar.loading = true;
    assert_eq!(shell.toolbar.left_controls(), ["Back", "Forward", "Stop"]);
    assert!(
        !shell
            .toolbar
            .right_controls()
            .contains(&RightToolbarControl::MediaControls)
    );
    shell.toolbar.media_active = true;
    assert!(
        shell
            .toolbar
            .right_controls()
            .contains(&RightToolbarControl::MediaControls)
    );

    // Centered address bar editing, clear button, security indicator, bookmark toggle.
    let addr = &mut shell.toolbar.address_bar;
    addr.security = SecurityIndicator::Secure;
    addr.text = "https://rusticbrowser.org".into();
    assert!(!addr.show_clear_button());
    addr.focus();
    assert!(addr.focused);
    assert!(addr.show_clear_button());
    addr.clear();
    assert!(addr.text.is_empty());
    assert!(!addr.show_clear_button());
    assert!(addr.toggle_bookmark());
    assert!(addr.bookmarked);
}
