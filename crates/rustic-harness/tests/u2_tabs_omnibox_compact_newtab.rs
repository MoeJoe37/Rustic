//! Integration tests for `ui-v1` U2 — Vertical tabs, omnibox, compact mode
//! and minimalist new tab:
//! - `sidebar.essential_tabs`
//! - `sidebar.open_tabs`
//! - `sidebar.bottom_controls`
//! - `toolbar.suggestions`
//! - `modes.compact_mode`
//! - `newtab.composition`
//! - `newtab.shortcuts_and_widgets`

use rustic_harness::ui_tabs_and_modes::{
    AddressSuggestion, AddressSuggestionDropdown, CompactModeState, EssentialTabsBar,
    NEW_TAB_SEARCH_MAX_PX, NEW_TAB_SEARCH_MIN_PX, NewTabConfig, NewTabWidget, SidebarBottomControl,
    SuggestionGroup, VERTICAL_TAB_HEIGHT_PX, VerticalTabList, VerticalTabVisualState,
};

#[test]
fn essential_tabs_vertical_open_tabs_and_bottom_controls_meet_spec() {
    // Essential tabs pre-seeded with cohesive frequent sites + notification indicator.
    let mut essentials = EssentialTabsBar::default();
    assert_eq!(essentials.items().len(), 5);
    assert!(essentials.set_notification(3, true));
    assert!(essentials.items()[2].has_notification);
    let pinned_id = essentials
        .pin("https://docs.rs/", "book-open", Some("Docs.rs"))
        .expect("pin essential");
    assert_eq!(essentials.items().len(), 6);
    assert!(essentials.unpin(pinned_id));
    assert_eq!(essentials.items().len(), 5);

    // Vertical open tabs: 38-42 px height, all 6 visual states, smart truncation, hover close.
    assert!((38..=42).contains(&VERTICAL_TAB_HEIGHT_PX));
    let mut list = VerticalTabList::default();
    let t1 = list.open(
        1,
        "A Very Long Technical Article About Browser Engine Architecture",
        "https://example.org/arch",
        "globe",
    );
    let t2 = list.open(
        1,
        "Rust Documentation",
        "https://doc.rust-lang.org/",
        "book",
    );
    assert_eq!(list.tabs_in_workspace(1).len(), 2);

    // t2 is active; t1 is normal until hovered.
    assert_eq!(
        list.tabs_in_workspace(1)[0].visual_state(),
        VerticalTabVisualState::Normal
    );
    assert!(!list.tabs_in_workspace(1)[0].show_close_button());
    assert_eq!(
        list.tabs_in_workspace(1)[1].visual_state(),
        VerticalTabVisualState::Active
    );
    assert!(list.tabs_in_workspace(1)[1].show_close_button());

    list.set_hovered(Some(t1));
    assert_eq!(
        list.tabs_in_workspace(1)[0].visual_state(),
        VerticalTabVisualState::Hovered
    );
    assert!(list.tabs_in_workspace(1)[0].show_close_button());
    assert!(
        list.tabs_in_workspace(1)[0]
            .truncated_title(20)
            .ends_with('…')
    );

    // Muted, Loading, Unresponsive states.
    list.get_mut(t1).unwrap().muted = true;
    assert_eq!(
        list.tabs_in_workspace(1)[0].visual_state(),
        VerticalTabVisualState::Muted
    );
    list.get_mut(t1).unwrap().loading = true;
    assert_eq!(
        list.tabs_in_workspace(1)[0].visual_state(),
        VerticalTabVisualState::Loading
    );
    list.get_mut(t1).unwrap().unresponsive = true;
    assert_eq!(
        list.tabs_in_workspace(1)[0].visual_state(),
        VerticalTabVisualState::Unresponsive
    );
    assert!(list.close(t2));
    assert!(list.tabs_in_workspace(1)[0].active);

    // Bottom sidebar controls: exact 5 spec entries with consistent line icons.
    let labels: Vec<&str> = SidebarBottomControl::ALL
        .iter()
        .map(|c| c.label())
        .collect();
    assert_eq!(
        labels,
        [
            "Bookmarks",
            "History",
            "Downloads",
            "Extensions",
            "Settings"
        ]
    );
    assert!(
        SidebarBottomControl::ALL
            .iter()
            .all(|c| !c.icon_name().is_empty())
    );
}

#[test]
fn cohesive_suggestions_compact_mode_and_minimalist_new_tab_meet_spec() {
    // Grouped suggestion dropdown in canonical order + keyboard navigation.
    let mut dropdown = AddressSuggestionDropdown::default();
    dropdown.set_items(vec![
        AddressSuggestion {
            group: SuggestionGroup::Actions,
            icon: "settings".into(),
            title: "Open Settings".into(),
            description: "rustic://settings".into(),
            shortcut: Some("Ctrl+,".into()),
        },
        AddressSuggestion {
            group: SuggestionGroup::Search,
            icon: "search".into(),
            title: "rustic browser".into(),
            description: "Search with DuckDuckGo".into(),
            shortcut: None,
        },
        AddressSuggestion {
            group: SuggestionGroup::OpenTabs,
            icon: "layout".into(),
            title: "GitHub".into(),
            description: "Switch to tab".into(),
            shortcut: Some("Alt+2".into()),
        },
        AddressSuggestion {
            group: SuggestionGroup::History,
            icon: "clock".into(),
            title: "MDN Web Docs".into(),
            description: "developer.mozilla.org".into(),
            shortcut: None,
        },
        AddressSuggestion {
            group: SuggestionGroup::Bookmarks,
            icon: "bookmark".into(),
            title: "Rust Reference".into(),
            description: "doc.rust-lang.org".into(),
            shortcut: None,
        },
    ]);
    assert!(dropdown.open);
    let groups: Vec<SuggestionGroup> = dropdown.items().iter().map(|i| i.group).collect();
    assert_eq!(groups, SuggestionGroup::ALL);
    assert_eq!(dropdown.selected().unwrap().group, SuggestionGroup::Search);
    dropdown.select_next();
    assert_eq!(dropdown.selected().unwrap().group, SuggestionGroup::History);
    dropdown.select_prev();
    assert_eq!(dropdown.selected().unwrap().group, SuggestionGroup::Search);

    // Compact Mode: 100% viewport area + edge-approach overlay reveal/hide.
    let mut compact = CompactModeState::default();
    assert!(!compact.enabled);
    compact.toggle();
    assert!(compact.enabled);
    let vp = compact.viewport_rect(1920, 1080);
    assert_eq!((vp.width, vp.height), (1920, 1080));
    compact.on_pointer_move(4, 400, 250, 48);
    assert!(compact.sidebar_overlay_visible);
    assert!(!compact.toolbar_overlay_visible);
    compact.on_pointer_move(500, 5, 250, 48);
    assert!(!compact.sidebar_overlay_visible);
    assert!(compact.toolbar_overlay_visible);
    compact.on_pointer_move(500, 300, 250, 48);
    assert!(!compact.sidebar_overlay_visible);
    assert!(!compact.toolbar_overlay_visible);

    // Minimalist New Tab: 500-600 px search width, 6-8 shortcuts, widgets off by default.
    let mut nt = NewTabConfig::default();
    assert!((NEW_TAB_SEARCH_MIN_PX..=NEW_TAB_SEARCH_MAX_PX).contains(&nt.search_width_px));
    assert!((6..=8).contains(&nt.shortcuts.len()));
    assert!(nt.enabled_widgets.is_empty());
    nt.set_search_width(900);
    assert_eq!(nt.search_width_px, NEW_TAB_SEARCH_MAX_PX);
    assert!(nt.toggle_widget(NewTabWidget::RecentPages));
    assert_eq!(nt.enabled_widgets, vec![NewTabWidget::RecentPages]);
    assert!(!nt.toggle_widget(NewTabWidget::RecentPages));
    assert!(nt.enabled_widgets.is_empty());
}
