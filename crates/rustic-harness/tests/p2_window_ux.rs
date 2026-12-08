//! Integration tests for P2 Wave 3 window UX & OS integration capabilities:
//! - `features.context_menus`: links, images, selections, editable spellcheck,
//!   media, and page navigation menus
//! - `features.file_dialogs`: HTML `accept` filter parsing, upload validation,
//!   Save As sanitization, and Linux/macOS/Windows native command generation
//! - `features.media`: playback controls clamping, Picture-in-Picture single-
//!   session controller, and per-site autoplay policy
//! - `features.windows`: multi-window per-process manager, cross-window tab
//!   movement with private/normal isolation, detach, and tab group commands
//! - `features.notifications`: OS web notifications with permission/DND/tag
//!   deduplication and anchored extension toolbar popups

use std::cell::RefCell;

use rustic_harness::Platform;
use rustic_harness::context_menu::{
    ContextAction, ContextMediaState, ContextTarget, build_context_menu,
};
use rustic_harness::file_dialogs::{
    FileFilter, OpenFileRequest, SaveFileRequest, os_open_dialog_command, os_save_dialog_command,
    validate_open_selection,
};
use rustic_harness::media::{
    AutoplayEvaluator, AutoplayPolicy, MediaControlCommand, MediaControlsState, PipController,
};
use rustic_harness::notifications::{
    ExtensionPopupController, ExtensionPopupWindow, NotificationManager, NotificationRequest,
    NotifyPermission, OsNotificationBridge, WebNotification, os_notification_command,
};
use rustic_harness::spellcheck::SpellChecker;
use rustic_harness::windows::{TabGroupColor, WindowManager};

#[derive(Default)]
struct MockNotifyBridge {
    shown: RefCell<Vec<WebNotification>>,
    dismissed: RefCell<Vec<u64>>,
}

impl OsNotificationBridge for MockNotifyBridge {
    fn present(&self, notification: &WebNotification) -> Result<(), String> {
        self.shown.borrow_mut().push(notification.clone());
        Ok(())
    }

    fn dismiss(&self, id: u64) {
        self.dismissed.borrow_mut().push(id);
    }
}

#[test]
fn context_menus_adapt_to_links_images_selections_editable_spellcheck_and_page() {
    // Link + image combined target.
    let link_img = build_context_menu(&ContextTarget {
        link_url: Some("https://example.org/post".to_owned()),
        image_url: Some("https://cdn.example/pic.png".to_owned()),
        ..ContextTarget::default()
    });
    let actions = link_img.actions();
    assert!(actions.contains(&&ContextAction::OpenLinkInNewTab(
        "https://example.org/post".to_owned()
    )));
    assert!(actions.contains(&&ContextAction::SaveImageAs(
        "https://cdn.example/pic.png".to_owned()
    )));
    assert!(actions.contains(&&ContextAction::InspectElement));

    // Editable target with misspelled word offers corrections & Add to dictionary.
    let sc = SpellChecker::new();
    let miss = sc.check_text("browzer").remove(0);
    let editable = build_context_menu(&ContextTarget {
        is_editable: true,
        misspelling: Some(miss),
        selection_text: Some("browzer".to_owned()),
        ..ContextTarget::default()
    });
    let e_actions = editable.actions();
    assert!(e_actions.contains(&&ContextAction::ReplaceMisspelling("browser".to_owned())));
    assert!(e_actions.contains(&&ContextAction::AddWordToDictionary("browzer".to_owned())));
    assert!(e_actions.contains(&&ContextAction::Cut));
    assert!(e_actions.contains(&&ContextAction::Paste));

    // Plain page target with text selection offers Search, navigation, save/print/source/inspect.
    let page = build_context_menu(&ContextTarget {
        selection_text: Some("post-quantum TLS".to_owned()),
        can_go_back: true,
        can_go_forward: false,
        ..ContextTarget::default()
    });
    let p_actions = page.actions();
    assert!(p_actions.contains(&&ContextAction::SearchSelection(
        "post-quantum TLS".to_owned()
    )));
    assert!(p_actions.contains(&&ContextAction::Back));
    assert!(p_actions.contains(&&ContextAction::SavePageAs));
    assert!(p_actions.contains(&&ContextAction::ViewSource));

    // Media target offers Play/Pause, Mute, PiP.
    let media = build_context_menu(&ContextTarget {
        media: Some(ContextMediaState {
            playing: true,
            muted: false,
            has_video: true,
        }),
        ..ContextTarget::default()
    });
    assert!(media.actions().contains(&&ContextAction::MediaPlayPause));
    assert!(media.actions().contains(&&ContextAction::MediaTogglePip));
}

#[test]
fn file_dialogs_parse_accept_validate_uploads_and_build_platform_commands() {
    let filters = FileFilter::parse_accept("image/*, .pdf, application/json");
    assert_eq!(
        filters,
        vec![
            FileFilter::Image,
            FileFilter::Extension("pdf".to_owned()),
            FileFilter::Mime("application/json".to_owned()),
        ]
    );

    let req = OpenFileRequest {
        title: "Upload attachments".to_owned(),
        multiple: true,
        directory: false,
        filters,
        initial_directory: None,
    };
    let chosen = validate_open_selection(
        &req,
        &[
            "/tmp/photo.png".to_owned(),
            "/tmp/report.pdf".to_owned(),
            "/tmp/evil.exe".to_owned(),
            "/tmp/bad\0name.png".to_owned(),
        ],
    );
    assert_eq!(chosen, vec!["/tmp/photo.png", "/tmp/report.pdf"]);

    let single_req = OpenFileRequest {
        multiple: false,
        ..req.clone()
    };
    assert_eq!(validate_open_selection(&single_req, &chosen).len(), 1);

    let save = SaveFileRequest::new("Save Page", "../../index.html", None);
    assert_eq!(save.suggested_name, "index.html");

    for platform in [Platform::Linux, Platform::MacOs, Platform::Windows] {
        let open_cmd = os_open_dialog_command(platform, &req);
        let save_cmd = os_save_dialog_command(platform, &save);
        assert!(!open_cmd.program.is_empty() && !open_cmd.args.is_empty());
        assert!(!save_cmd.program.is_empty() && !save_cmd.args.is_empty());
    }
}

#[test]
fn media_controls_pip_and_autoplay_policy_enforce_bounds_and_permissions() {
    let mut autoplay = AutoplayEvaluator::new(AutoplayPolicy::AllowMuted);
    assert!(autoplay.may_autoplay("https://news.example", true, false));
    assert!(!autoplay.may_autoplay("https://news.example", false, false));
    assert!(autoplay.may_autoplay("https://news.example", false, true));

    autoplay.set_site_override("https://music.example", AutoplayPolicy::Allow);
    assert!(autoplay.may_autoplay("https://music.example", false, false));
    autoplay.set_site_override("https://quiet.example", AutoplayPolicy::BlockAll);
    assert!(!autoplay.may_autoplay("https://quiet.example", true, false));

    let mut ctrl = MediaControlsState {
        duration_secs: 260.0,
        ..MediaControlsState::default()
    };
    ctrl.apply(MediaControlCommand::TogglePlay);
    ctrl.apply(MediaControlCommand::SeekTo(65.0));
    ctrl.apply(MediaControlCommand::SetVolume(1.5));
    ctrl.apply(MediaControlCommand::SetPlaybackRate(2.0));
    ctrl.apply(MediaControlCommand::ToggleCaptions);
    assert!(ctrl.playing);
    assert_eq!(ctrl.formatted_time(), "01:05 / 04:20");
    assert_eq!(ctrl.volume, 1.0);
    assert_eq!(ctrl.playback_rate, 2.0);
    assert!(ctrl.captions_enabled);

    let mut pip = PipController::new();
    let w1 = pip.enter(1, 10, 16.0 / 9.0, 1920, 1080).clone();
    assert!(w1.x + w1.width <= 1920 && w1.y + w1.height <= 1080);
    // Entering PiP for a second video replaces the first cleanly.
    let w2 = pip.enter(2, 20, 16.0 / 9.0, 1920, 1080).clone();
    assert_eq!(w2.tab_id, 2);
    assert!(pip.exit().is_some());
    assert!(pip.active().is_none());
}

#[test]
fn multi_window_manager_moves_tabs_enforces_privacy_and_runs_tab_group_commands() {
    let mut wm = WindowManager::new();
    let (w1, t1) = wm.open_window(false, "https://a.example", "A").unwrap();
    let t2 = wm.open_tab(w1, "https://b.example", "B").unwrap();
    let t3 = wm.open_tab(w1, "https://c.example", "C").unwrap();
    let (w_priv, _tp) = wm
        .open_window(true, "https://private.example", "P")
        .unwrap();

    // Moving a tab between normal and private windows is strictly forbidden.
    assert!(wm.move_tab(w1, t2, w_priv, 0).is_err());

    // Detach tab into a brand-new normal window, then move another tab into it.
    let w2 = wm.detach_tab_to_new_window(w1, t3).unwrap();
    assert_eq!(wm.get(w2).unwrap().tabs.len(), 1);
    wm.move_tab(w1, t2, w2, 0).unwrap();
    assert_eq!(wm.get(w2).unwrap().tabs.len(), 2);
    assert_eq!(wm.get(w1).unwrap().tabs.len(), 1);

    // Tab group commands: create, rename/recolor, collapse, ungroup, close group.
    let gid = wm
        .create_tab_group(w2, "Research", TabGroupColor::Blue, &[t2, t3])
        .unwrap();
    wm.update_tab_group(w2, gid, Some("Docs"), Some(TabGroupColor::Orange))
        .unwrap();
    assert_eq!(wm.get(w2).unwrap().groups[0].title, "Docs");
    assert_eq!(wm.get(w2).unwrap().groups[0].color, TabGroupColor::Orange);
    assert!(wm.toggle_group_collapsed(w2, gid).unwrap());
    let closed = wm.close_tab_group(w2, gid).unwrap();
    assert_eq!(closed, 2);
    // Closing all tabs in w2 closes w2 automatically.
    assert!(wm.get(w2).is_none());
    assert_eq!(wm.get(w1).unwrap().tabs[0].id, t1);
}

#[test]
fn os_notifications_and_extension_popups_enforce_permissions_tags_and_bounds() {
    let bridge = MockNotifyBridge::default();
    let mut nm = NotificationManager::new();

    // Denied/Default permissions cannot show notifications.
    assert!(
        nm.show(
            NotificationRequest {
                origin: "https://mail.example",
                title: "New mail",
                body: "Hello",
                tag: None,
                silent: false,
                permission: NotifyPermission::Default,
            },
            Some(&bridge)
        )
        .is_err()
    );

    let id1 = nm
        .show(
            NotificationRequest {
                origin: "https://mail.example",
                title: "Inbox",
                body: "1 unread",
                tag: Some("inbox"),
                silent: false,
                permission: NotifyPermission::Granted,
            },
            Some(&bridge),
        )
        .unwrap();
    // Same (origin, tag) replaces in place instead of spawning duplicates.
    let id2 = nm
        .show(
            NotificationRequest {
                origin: "https://mail.example",
                title: "Inbox",
                body: "2 unread",
                tag: Some("inbox"),
                silent: false,
                permission: NotifyPermission::Granted,
            },
            Some(&bridge),
        )
        .unwrap();
    assert_eq!(id1, id2);
    assert_eq!(nm.active().len(), 1);
    assert_eq!(nm.active()[0].body, "2 unread");

    let cmd = os_notification_command(Platform::Linux, &nm.active()[0]);
    assert_eq!(cmd.program, "notify-send");
    assert!(cmd.args.iter().any(|a| a.contains("https://mail.example")));

    assert_eq!(
        nm.click(id1, Some(&bridge)).as_deref(),
        Some("https://mail.example")
    );
    assert!(nm.active().is_empty());

    // Extension popup controller validates rustic-extension:// scheme, clamps size, and toggles.
    let mut popups = ExtensionPopupController::new();
    assert!(
        popups
            .toggle(ExtensionPopupWindow {
                extension_id: "ubo".to_owned(),
                title: "uBO".to_owned(),
                popup_url: "https://evil.example/popup.html".to_owned(),
                width: 300,
                height: 400,
                anchor_x: 900,
                anchor_y: 40,
            })
            .is_err()
    );
    let opened = popups
        .toggle(ExtensionPopupWindow {
            extension_id: "ubo".to_owned(),
            title: "uBlock Origin".to_owned(),
            popup_url: "rustic-extension://ubo/popup.html".to_owned(),
            width: 1200,
            height: 900,
            anchor_x: 900,
            anchor_y: 40,
        })
        .unwrap()
        .expect("opened");
    assert_eq!((opened.width, opened.height), (800, 600));
    // Clicking the same toolbar button again toggles it closed.
    assert!(
        popups
            .toggle(ExtensionPopupWindow {
                extension_id: "ubo".to_owned(),
                title: "uBlock Origin".to_owned(),
                popup_url: "rustic-extension://ubo/popup.html".to_owned(),
                width: 300,
                height: 400,
                anchor_x: 900,
                anchor_y: 40,
            })
            .unwrap()
            .is_none()
    );
}
