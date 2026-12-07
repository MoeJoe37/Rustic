//! Operating-system web notifications and extension toolbar popups
//! (`features.notifications`).

use crate::Platform;
use crate::file_dialogs::OsDialogCommand;

/// Maximum concurrent visible OS web notifications tracked per session.
pub const MAX_ACTIVE_NOTIFICATIONS: usize = 32;
/// Minimum / maximum width of an anchored extension popup window.
pub const POPUP_MIN_WIDTH: u32 = 160;
/// Maximum width of an anchored extension popup window.
pub const POPUP_MAX_WIDTH: u32 = 800;
/// Minimum height of an anchored extension popup window.
pub const POPUP_MIN_HEIGHT: u32 = 120;
/// Maximum height of an anchored extension popup window.
pub const POPUP_MAX_HEIGHT: u32 = 600;

/// Permission posture for a site requesting OS web notifications.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NotifyPermission {
    /// Granted by user.
    Granted,
    /// Denied by user or policy.
    Denied,
    /// Not yet decided (cannot show silently).
    Default,
}

/// A web notification submitted to the OS desktop notification service.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WebNotification {
    /// Unique notification ID.
    pub id: u64,
    /// Originating site origin (always shown to prevent spoofing).
    pub origin: String,
    /// Notification title (sanitized, bounded).
    pub title: String,
    /// Notification body text (sanitized, bounded).
    pub body: String,
    /// Optional deduplication tag (`NotificationOptions.tag`).
    pub tag: Option<String>,
    /// Whether audio chime should be suppressed.
    pub silent: bool,
}

/// Host bridge delivering notifications to the OS notification daemon.
pub trait OsNotificationBridge {
    /// Deliver or replace `notification` on the host OS.
    fn present(&self, notification: &WebNotification) -> Result<(), String>;
    /// Dismiss a previously shown notification by ID.
    fn dismiss(&self, id: u64);
}

/// Manages active OS web notifications with permission checks, tag
/// replacement, Do Not Disturb mode, and click-to-focus routing.
#[derive(Clone, Debug, Default)]
pub struct NotificationManager {
    next_id: u64,
    do_not_disturb: bool,
    active: Vec<WebNotification>,
}

/// Parameters for requesting a new OS web notification.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NotificationRequest<'a> {
    /// Originating site origin.
    pub origin: &'a str,
    /// Notification title.
    pub title: &'a str,
    /// Notification body text.
    pub body: &'a str,
    /// Optional deduplication tag (`NotificationOptions.tag`).
    pub tag: Option<&'a str>,
    /// Whether audio chime should be suppressed.
    pub silent: bool,
    /// Site notification permission state.
    pub permission: NotifyPermission,
}

impl NotificationManager {
    /// Create a notification manager.
    pub fn new() -> Self {
        Self::default()
    }

    /// Toggle Do Not Disturb suppression.
    pub fn set_do_not_disturb(&mut self, enabled: bool) {
        self.do_not_disturb = enabled;
    }

    /// Active visible notifications.
    pub fn active(&self) -> &[WebNotification] {
        &self.active
    }

    /// Show a web notification if `request.permission == NotifyPermission::Granted`
    /// and Do Not Disturb is off. Replaces any existing notification with the
    /// same `(origin, tag)`.
    pub fn show(
        &mut self,
        request: NotificationRequest<'_>,
        bridge: Option<&dyn OsNotificationBridge>,
    ) -> Result<u64, &'static str> {
        if request.permission != NotifyPermission::Granted {
            return Err("notification permission not granted");
        }
        if self.do_not_disturb {
            return Err("notifications suppressed by Do Not Disturb");
        }
        let clean_origin = sanitize_text(request.origin, 256);
        let clean_title = sanitize_text(request.title, 256);
        let clean_body = sanitize_text(request.body, 1024);
        let clean_tag = request
            .tag
            .map(|t| sanitize_text(t, 128))
            .filter(|t| !t.is_empty());

        if let Some(ref t) = clean_tag {
            if let Some(existing) = self
                .active
                .iter_mut()
                .find(|n| n.origin == clean_origin && n.tag.as_deref() == Some(t.as_str()))
            {
                existing.title = clean_title;
                existing.body = clean_body;
                existing.silent = request.silent;
                let id = existing.id;
                if let Some(b) = bridge {
                    b.present(existing)
                        .map_err(|_| "OS notification delivery failed")?;
                }
                return Ok(id);
            }
        }

        if self.active.len() >= MAX_ACTIVE_NOTIFICATIONS {
            let oldest = self.active.remove(0);
            if let Some(b) = bridge {
                b.dismiss(oldest.id);
            }
        }
        self.next_id = self.next_id.saturating_add(1);
        let notif = WebNotification {
            id: self.next_id,
            origin: clean_origin,
            title: clean_title,
            body: clean_body,
            tag: clean_tag,
            silent: request.silent,
        };
        if let Some(b) = bridge {
            b.present(&notif)
                .map_err(|_| "OS notification delivery failed")?;
        }
        let id = notif.id;
        self.active.push(notif);
        Ok(id)
    }

    /// Handle clicking a notification: dismisses it and returns its origin so
    /// the browser focuses the originating tab.
    pub fn click(&mut self, id: u64, bridge: Option<&dyn OsNotificationBridge>) -> Option<String> {
        let pos = self.active.iter().position(|n| n.id == id)?;
        let removed = self.active.remove(pos);
        if let Some(b) = bridge {
            b.dismiss(id);
        }
        Some(removed.origin)
    }

    /// Dismiss a notification without focusing its tab.
    pub fn close(&mut self, id: u64, bridge: Option<&dyn OsNotificationBridge>) -> bool {
        let before = self.active.len();
        self.active.retain(|n| n.id != id);
        if self.active.len() != before {
            if let Some(b) = bridge {
                b.dismiss(id);
            }
            true
        } else {
            false
        }
    }
}

/// Build the native OS desktop notification command for `platform`.
pub fn os_notification_command(platform: Platform, notif: &WebNotification) -> OsDialogCommand {
    let summary = format!("{} — {}", notif.title, notif.origin);
    match platform {
        Platform::Linux => OsDialogCommand {
            program: "notify-send".to_owned(),
            args: vec![
                "--app-name=Rustic".to_owned(),
                "--icon=rustic".to_owned(),
                summary,
                notif.body.clone(),
            ],
        },
        Platform::MacOs => {
            let t = summary.replace('"', "");
            let b = notif.body.replace('"', "");
            OsDialogCommand {
                program: "osascript".to_owned(),
                args: vec![
                    "-e".to_owned(),
                    format!("display notification \"{b}\" with title \"{t}\""),
                ],
            }
        }
        Platform::Windows => {
            let t = summary.replace('\'', "''");
            let b = notif.body.replace('\'', "''");
            let ps = format!(
                "[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] > $null; \
                 Write-Output '{t}: {b}'"
            );
            OsDialogCommand {
                program: "powershell".to_owned(),
                args: vec!["-NoProfile".to_owned(), "-Command".to_owned(), ps],
            }
        }
    }
}

/// Anchored toolbar popup for a Rustic MV2 browser extension (`browserAction`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExtensionPopupWindow {
    /// Extension identifier.
    pub extension_id: String,
    /// Accessible popup title.
    pub title: String,
    /// Extension-local popup HTML resource (`rustic-extension://<id>/popup.html`).
    pub popup_url: String,
    /// Clamped logical width in CSS pixels.
    pub width: u32,
    /// Clamped logical height in CSS pixels.
    pub height: u32,
    /// Anchor X coordinate relative to the browser window.
    pub anchor_x: u32,
    /// Anchor Y coordinate relative to the browser window.
    pub anchor_y: u32,
}

/// Manages the single active extension toolbar popup anchored to the strip.
#[derive(Clone, Debug, Default)]
pub struct ExtensionPopupController {
    open: Option<ExtensionPopupWindow>,
}

impl ExtensionPopupController {
    /// Create a controller with no open popup.
    pub fn new() -> Self {
        Self::default()
    }

    /// Currently open extension popup, if any.
    pub fn current(&self) -> Option<&ExtensionPopupWindow> {
        self.open.as_ref()
    }

    /// Open (or toggle closed if the same extension's toolbar icon is clicked
    /// again) an anchored extension popup. Rejects non-extension URLs.
    pub fn toggle(
        &mut self,
        popup: ExtensionPopupWindow,
    ) -> Result<Option<&ExtensionPopupWindow>, &'static str> {
        if self
            .open
            .as_ref()
            .is_some_and(|p| p.extension_id == popup.extension_id)
        {
            self.open = None;
            return Ok(None);
        }
        if !popup.popup_url.starts_with("rustic-extension://") {
            return Err("extension popup URL must use rustic-extension:// scheme");
        }
        self.open = Some(ExtensionPopupWindow {
            extension_id: sanitize_text(&popup.extension_id, 128),
            title: sanitize_text(&popup.title, 128),
            popup_url: popup.popup_url,
            width: popup.width.clamp(POPUP_MIN_WIDTH, POPUP_MAX_WIDTH),
            height: popup.height.clamp(POPUP_MIN_HEIGHT, POPUP_MAX_HEIGHT),
            anchor_x: popup.anchor_x,
            anchor_y: popup.anchor_y,
        });
        Ok(self.open.as_ref())
    }

    /// Close the open popup (e.g. on Escape or clicking outside).
    pub fn dismiss(&mut self) -> bool {
        self.open.take().is_some()
    }
}

fn sanitize_text(raw: &str, max_chars: usize) -> String {
    raw.chars()
        .filter(|c| !c.is_control())
        .take(max_chars)
        .collect::<String>()
        .trim()
        .to_owned()
}
