//! U3 Browser UI/UX verification tests (`ui-v1`):
//! `modes.split_view`, `modes.responsive`, `overlays.context_menus`,
//! `overlays.tab_preview`, `settings.two_column_layout`,
//! `settings.appearance_controls`.

use rustic_harness::tokens::Rgb;
use rustic_harness::ui_shell::{LayoutRect, RightToolbarControl};
use rustic_harness::ui_theme::{AppearanceMode, ResolvedAppearance};
use rustic_harness::ui_workspace_views::{
    AnimationPreference, AppearanceSettingsState, InterfaceDensity, MENU_ICON_SIZE_PX,
    ResponsiveLayoutPlan, ResponsiveTier, SPLIT_DIVIDER_PX, SettingsCategory, SettingsControlKind,
    SettingsViewState, SplitLayoutKind, SplitPane, SplitViewControl, SplitViewState,
    TAB_PREVIEW_WIDTH_PX, TabPreviewPanel, UiMenuContext, UiMenuKind, build_zen_context_menu,
};

fn pane(id: u32, tab_id: u64, title: &str, url: &str) -> SplitPane {
    SplitPane {
        id,
        tab_id,
        title: title.to_string(),
        url: url.to_string(),
    }
}

#[test]
fn split_view_layouts_resizing_active_pane_and_controls_meet_spec() {
    let viewport = LayoutRect {
        x: 250,
        y: 48,
        width: 1670,
        height: 1032,
    };

    // Side-by-side layout with subtle 1 px divider and no decorative frames.
    let mut split = SplitViewState::side_by_side(
        pane(1, 10, "Docs", "https://docs.rs"),
        pane(2, 11, "GitHub", "https://github.com"),
    );
    assert_eq!(split.layout, SplitLayoutKind::SideBySide);
    assert_eq!(split.divider_px, SPLIT_DIVIDER_PX);
    assert!(!split.decorative_frames);
    assert_eq!(split.active_pane_id(), 1);
    assert_eq!(split.contextual_controls(), &SplitViewControl::ALL);

    let rects = split.compute_pane_rects(viewport);
    assert_eq!(rects.len(), 2);
    assert!(rects[0].active);
    assert!(!rects[1].active);
    assert_eq!(
        rects[0].rect.width + SPLIT_DIVIDER_PX + rects[1].rect.width,
        viewport.width
    );
    assert_eq!(
        rects[1].rect.x,
        rects[0].rect.x + rects[0].rect.width + SPLIT_DIVIDER_PX
    );

    // Resizable boundaries clamped safely to [200, 800] permille.
    split.resize_primary(950);
    assert_eq!(split.primary_ratio_permille(), 800);
    split.resize_primary(50);
    assert_eq!(split.primary_ratio_permille(), 200);
    split.resize_primary(600);
    let resized = split.compute_pane_rects(viewport);
    assert!(resized[0].rect.width > resized[1].rect.width);

    // Focus switching, swap, orientation toggle to Stacked, and reset.
    assert!(split.focus_pane(2));
    assert_eq!(split.active_pane_id(), 2);
    split.toggle_orientation();
    assert_eq!(split.layout, SplitLayoutKind::Stacked);
    split.reset_ratios();
    let stacked = split.compute_pane_rects(viewport);
    assert_eq!(
        stacked[0].rect.height + SPLIT_DIVIDER_PX + stacked[1].rect.height,
        viewport.height
    );
    assert_eq!(
        stacked[1].rect.y,
        stacked[0].rect.y + stacked[0].rect.height + SPLIT_DIVIDER_PX
    );
    split.swap_panes();
    assert_eq!(split.panes()[0].id, 2);

    // Multi-panel 3-pane and 4-pane layouts.
    assert!(split.add_pane(pane(3, 12, "Notes", "https://notes.local")));
    assert_eq!(split.layout, SplitLayoutKind::MultiPanel);
    let three = split.compute_pane_rects(viewport);
    assert_eq!(three.len(), 3);
    assert_eq!(three[0].rect.height, viewport.height);
    assert_eq!(
        three[1].rect.height + SPLIT_DIVIDER_PX + three[2].rect.height,
        viewport.height
    );

    assert!(split.add_pane(pane(4, 13, "Spec", "https://spec.local")));
    assert!(!split.add_pane(pane(5, 14, "Extra", "https://extra.local")));
    let four = split.compute_pane_rects(viewport);
    assert_eq!(four.len(), 4);
    assert_eq!(
        four[0].rect.width + SPLIT_DIVIDER_PX + four[1].rect.width,
        viewport.width
    );
    assert_eq!(
        four[0].rect.height + SPLIT_DIVIDER_PX + four[2].rect.height,
        viewport.height
    );

    // Closing panes updates active pane safely.
    assert_eq!(split.close_pane(2), 3);
    assert_ne!(split.active_pane_id(), 2);
}

#[test]
fn responsive_layout_reorganizes_across_large_desktop_laptop_and_narrow_window() {
    // Large desktop (1920x1080): expanded sidebar, full toolbar, no overflow.
    let large = ResponsiveLayoutPlan::compute(1920, 1080, true, 250, true);
    assert_eq!(large.tier, ResponsiveTier::LargeDesktop);
    assert!(large.sidebar_expanded);
    assert_eq!(large.sidebar_width_px, 250);
    assert!(!large.compact_toolbar);
    assert!(large.overflow_controls.is_empty());
    assert!(
        large
            .visible_right_controls
            .contains(&RightToolbarControl::SplitView)
    );
    assert!(
        large
            .visible_right_controls
            .contains(&RightToolbarControl::MediaControls)
    );

    // Laptop (1366x768): slightly narrower sidebar, compact toolbar, efficient horizontal space.
    let laptop = ResponsiveLayoutPlan::compute(1366, 768, true, 250, false);
    assert_eq!(laptop.tier, ResponsiveTier::Laptop);
    assert!(laptop.sidebar_expanded);
    assert!(laptop.sidebar_width_px < large.sidebar_width_px);
    assert!(laptop.compact_toolbar);
    assert!(laptop.toolbar_height_px < large.toolbar_height_px);
    assert!(laptop.overflow_controls.is_empty());
    assert!(laptop.address_bar_width_px >= 400);

    // Narrow window (820x720): auto-collapses sidebar, moves secondary controls to overflow menu,
    // keeps address bar usable.
    let narrow = ResponsiveLayoutPlan::compute(820, 720, true, 250, true);
    assert_eq!(narrow.tier, ResponsiveTier::NarrowWindow);
    assert!(!narrow.sidebar_expanded);
    assert_eq!(narrow.sidebar_width_px, 64);
    assert_eq!(
        narrow.visible_right_controls,
        vec![RightToolbarControl::BrowserMenu]
    );
    assert!(
        narrow
            .overflow_controls
            .contains(&RightToolbarControl::SplitView)
    );
    assert!(
        narrow
            .overflow_controls
            .contains(&RightToolbarControl::Extensions)
    );
    assert!(
        narrow
            .overflow_controls
            .contains(&RightToolbarControl::Downloads)
    );
    assert!(narrow.address_bar_width_px >= 400);
}

#[test]
fn unified_context_menus_and_lightweight_tab_preview_meet_spec() {
    let ctx = UiMenuContext {
        tab_pinned: false,
        tab_muted: false,
        sidebar_expanded: true,
        compact_mode: false,
        can_go_back: true,
        can_go_forward: false,
        has_selection: true,
    };

    // All 6 context menu families share one design system (16 px icons, separators, shortcuts).
    for kind in UiMenuKind::ALL {
        let menu = build_zen_context_menu(kind, &ctx);
        assert_eq!(menu.icon_size_px, MENU_ICON_SIZE_PX);
        assert!(menu.item_count() >= 4);
        assert!(menu.separator_count() >= 1);
    }

    // Tab menu matches §12 required actions and right-aligned shortcuts.
    let tab_menu = build_zen_context_menu(UiMenuKind::Tab, &ctx);
    assert_eq!(
        tab_menu.find_item("new_tab").and_then(|i| i.shortcut),
        Some("Ctrl+T")
    );
    assert_eq!(
        tab_menu.find_item("pin_tab").map(|i| i.label),
        Some("Pin Tab")
    );
    assert!(
        tab_menu
            .find_item("move_to_workspace")
            .is_some_and(|i| i.has_submenu)
    );
    assert!(
        tab_menu
            .find_item("split_view")
            .is_some_and(|i| i.has_submenu)
    );
    assert_eq!(
        tab_menu.find_item("mute_tab").map(|i| i.label),
        Some("Mute Tab")
    );
    assert_eq!(
        tab_menu.find_item("close_tab").and_then(|i| i.shortcut),
        Some("Ctrl+W")
    );

    // Lightweight floating tab preview clamped to window bounds, no heavy shadow.
    let preview = TabPreviewPanel::anchored(
        42,
        "G",
        "Rustic Browser Architecture",
        "github.com",
        "Live page thumbnail",
        (256, 980),
        (1366, 768),
    );
    assert_eq!(preview.rect.width, TAB_PREVIEW_WIDTH_PX);
    assert!(preview.rect.x + preview.rect.width <= 1366);
    assert!(preview.rect.y + preview.rect.height <= 768);
    assert!(preview.show_open_control);
    assert!(preview.show_close_control);
    assert!(!preview.heavy_shadow);
}

#[test]
fn two_column_settings_and_live_appearance_controls_meet_spec() {
    let mut view = SettingsViewState::default();
    assert!(!view.use_card_dashboard);
    assert_eq!(view.categories().len(), 11);
    let labels: Vec<&str> = view.categories().iter().map(|c| c.label()).collect();
    assert_eq!(
        labels,
        vec![
            "General",
            "Appearance",
            "Themes",
            "Sidebar",
            "Workspaces",
            "Tabs",
            "Address Bar",
            "Privacy",
            "Extensions",
            "Keyboard Shortcuts",
            "Advanced",
        ]
    );
    view.select_category(SettingsCategory::Privacy);
    assert_eq!(view.active_category, SettingsCategory::Privacy);

    let mut appearance = AppearanceSettingsState::default();
    assert_eq!(appearance.appearance_mode, AppearanceMode::FollowSystem);

    let controls = appearance.controls();
    assert_eq!(controls.len(), 7);
    assert!(matches!(
        controls[0].control,
        SettingsControlKind::Dropdown {
            selected: "Follow System",
            ..
        }
    ));
    assert!(matches!(
        controls[1].control,
        SettingsControlKind::AccentSelector { selected: None, .. }
    ));
    assert!(matches!(
        controls[2].control,
        SettingsControlKind::Slider {
            min: 240,
            max: 260,
            unit: "px",
            ..
        }
    ));
    assert!(matches!(
        controls[6].control,
        SettingsControlKind::Toggle(false)
    ));

    // Live preview tracks OS dark -> OLED Black, and manual overrides cleanly.
    let os_dark_preview = appearance.live_preview(true, false, None, false);
    assert_eq!(
        os_dark_preview.theme.resolved,
        ResolvedAppearance::OledBlack
    );
    assert_eq!(os_dark_preview.theme.palette.primary_bg, Rgb::hex(0x000000));

    appearance.appearance_mode = AppearanceMode::Light;
    appearance.set_sidebar_width(256);
    appearance.set_corner_radius(10);
    appearance.density = InterfaceDensity::Compact;
    appearance.animations = AnimationPreference::Reduced;
    appearance.compact_mode = true;
    appearance.custom_accent = Some(Rgb::hex(0x10B981));

    let light_preview = appearance.live_preview(true, false, None, false);
    assert_eq!(light_preview.theme.resolved, ResolvedAppearance::Light);
    assert_eq!(light_preview.sidebar_width_px, 256);
    assert_eq!(light_preview.corner_radius_px, 10);
    assert!(light_preview.compact_mode);
    assert!(light_preview.reduced_motion);
    assert!(light_preview.theme.consistency_violations().is_empty());
}
