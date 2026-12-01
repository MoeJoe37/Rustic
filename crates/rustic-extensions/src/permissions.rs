//! Extension permissions: API permissions, host permissions and the live
//! grant that every broker and API boundary checks (EXT-01, EXT-07).
//!
//! The grant is held by the browser, never by a renderer: a manifest's
//! claim is only a request. Each change to a grant bumps its epoch, so a
//! callback, port or response produced under an older grant can be
//! recognized and refused after revocation.

use std::collections::BTreeSet;

use rustic_url::Url;

use crate::manifest::ManifestError;
use crate::pattern::MatchPattern;

/// An API permission Rustic grants to extensions.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum ApiPermission {
    /// `rustic.storage`.
    Storage,
    /// Storage without the default quota.
    UnlimitedStorage,
    /// Tab URLs and titles in `rustic.tabs`.
    Tabs,
    /// Temporary host access to the active tab after a user gesture.
    ActiveTab,
    /// Observing requests (`rustic.webRequest`).
    WebRequest,
    /// Blocking request callbacks.
    WebRequestBlocking,
    /// `rustic.webNavigation`.
    WebNavigation,
    /// `rustic.alarms`.
    Alarms,
    /// `rustic.contextMenus`.
    ContextMenus,
    /// `rustic.notifications`.
    Notifications,
    /// Writing to the clipboard from a user gesture.
    ClipboardWrite,
    /// The separately reviewed streaming response filter (ADR 0102).
    ResponseFilter,
    /// Resolving host names through the broker (CNAME uncloaking).
    Dns,
    /// Reading and changing the browser's privacy settings that filters use.
    Privacy,
}

/// Permissions other browsers offer that Rustic does not give extensions.
pub const UNSUPPORTED_PERMISSIONS: &[&str] = &[
    "background",
    "browsingData",
    "contentSettings",
    "debugger",
    "desktopCapture",
    "downloads",
    "experimental",
    "fileSystemProvider",
    "gcm",
    "geolocation",
    "history",
    "identity",
    "management",
    "nativeMessaging",
    "pageCapture",
    "proxy",
    "system.cpu",
    "tabCapture",
    "vpnProvider",
];

impl ApiPermission {
    /// The manifest name.
    pub fn name(self) -> &'static str {
        match self {
            Self::Storage => "storage",
            Self::UnlimitedStorage => "unlimitedStorage",
            Self::Tabs => "tabs",
            Self::ActiveTab => "activeTab",
            Self::WebRequest => "webRequest",
            Self::WebRequestBlocking => "webRequestBlocking",
            Self::WebNavigation => "webNavigation",
            Self::Alarms => "alarms",
            Self::ContextMenus => "contextMenus",
            Self::Notifications => "notifications",
            Self::ClipboardWrite => "clipboardWrite",
            Self::ResponseFilter => "rustic.responseFilter",
            Self::Dns => "dns",
            Self::Privacy => "privacy",
        }
    }

    /// The permission a manifest names, if Rustic grants it.
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "storage" => Self::Storage,
            "unlimitedStorage" => Self::UnlimitedStorage,
            "tabs" => Self::Tabs,
            "activeTab" => Self::ActiveTab,
            "webRequest" => Self::WebRequest,
            "webRequestBlocking" => Self::WebRequestBlocking,
            "webNavigation" => Self::WebNavigation,
            "alarms" => Self::Alarms,
            "contextMenus" => Self::ContextMenus,
            "notifications" => Self::Notifications,
            "clipboardWrite" => Self::ClipboardWrite,
            "rustic.responseFilter" => Self::ResponseFilter,
            "dns" => Self::Dns,
            "privacy" => Self::Privacy,
            _ => return None,
        })
    }

    /// The warning shown in the trusted permission prompt, or `None` for
    /// permissions that need no warning.
    pub fn warning(self) -> Option<&'static str> {
        match self {
            Self::Tabs => Some("Read your browsing history"),
            Self::WebRequestBlocking => Some("Block and change network requests"),
            Self::WebRequest => Some("Observe network requests"),
            Self::WebNavigation => Some("Read your browsing history"),
            Self::Notifications => Some("Display notifications"),
            Self::ClipboardWrite => Some("Modify data you copy and paste"),
            Self::ResponseFilter => Some("Read and change the content of pages you visit"),
            Self::Privacy => Some("Change your privacy-related settings"),
            Self::Dns => Some("Look up the addresses of sites"),
            Self::Storage
            | Self::UnlimitedStorage
            | Self::ActiveTab
            | Self::Alarms
            | Self::ContextMenus => None,
        }
    }
}

/// A set of API and host permissions.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PermissionSet {
    apis: BTreeSet<ApiPermission>,
    hosts: Vec<MatchPattern>,
}

impl PermissionSet {
    /// Add one manifest `permissions` entry: an API name or a match pattern.
    pub fn insert_entry(&mut self, entry: &str) -> Result<(), ManifestError> {
        if let Some(api) = ApiPermission::from_name(entry) {
            self.apis.insert(api);
            return Ok(());
        }
        if UNSUPPORTED_PERMISSIONS.contains(&entry) {
            return Err(ManifestError::UnsupportedPermission(entry.to_owned()));
        }
        match MatchPattern::parse(entry) {
            Ok(pattern) => {
                if !self.hosts.contains(&pattern) {
                    self.hosts.push(pattern);
                }
                Ok(())
            }
            Err(_) => Err(ManifestError::UnsupportedPermission(entry.to_owned())),
        }
    }

    /// A set from entries, for tests and runtime requests.
    pub fn from_entries<'a>(
        entries: impl IntoIterator<Item = &'a str>,
    ) -> Result<Self, ManifestError> {
        let mut set = Self::default();
        for entry in entries {
            set.insert_entry(entry)?;
        }
        Ok(set)
    }

    /// The API permissions.
    pub fn apis(&self) -> impl Iterator<Item = ApiPermission> + '_ {
        self.apis.iter().copied()
    }

    /// The host permissions.
    pub fn hosts(&self) -> &[MatchPattern] {
        &self.hosts
    }

    /// Whether the set has `api`.
    pub fn has(&self, api: ApiPermission) -> bool {
        self.apis.contains(&api)
    }

    /// Whether a host permission covers `url`.
    pub fn allows_url(&self, url: &Url) -> bool {
        self.hosts.iter().any(|pattern| pattern.matches(url))
    }

    /// Whether the set is empty.
    pub fn is_empty(&self) -> bool {
        self.apis.is_empty() && self.hosts.is_empty()
    }

    /// Whether every permission in `self` is in `other` (host patterns by
    /// coverage).
    pub fn is_subset_of(&self, other: &PermissionSet) -> bool {
        self.apis.is_subset(&other.apis)
            && self
                .hosts
                .iter()
                .all(|pattern| other.hosts.iter().any(|o| pattern.is_covered_by(o)))
    }

    /// Add every permission of `other`.
    pub fn extend(&mut self, other: &PermissionSet) {
        self.apis.extend(other.apis.iter().copied());
        for pattern in &other.hosts {
            if !self.hosts.contains(pattern) {
                self.hosts.push(pattern.clone());
            }
        }
    }

    /// Remove every permission of `other`.
    pub fn remove(&mut self, other: &PermissionSet) {
        for api in &other.apis {
            self.apis.remove(api);
        }
        self.hosts.retain(|pattern| !other.hosts.contains(pattern));
    }

    /// The permissions of `self` not covered by `other` (what an update
    /// would add).
    pub fn added_since(&self, other: &PermissionSet) -> PermissionSet {
        PermissionSet {
            apis: self.apis.difference(&other.apis).copied().collect(),
            hosts: self
                .hosts
                .iter()
                .filter(|pattern| !other.hosts.iter().any(|o| pattern.is_covered_by(o)))
                .cloned()
                .collect(),
        }
    }

    /// The lines of a trusted permission prompt for this set.
    pub fn warnings(&self) -> Vec<String> {
        let mut lines: Vec<String> = Vec::new();
        if self.hosts.iter().any(MatchPattern::matches_all_hosts) {
            lines.push("Read and change all your data on all websites".to_owned());
        } else if !self.hosts.is_empty() {
            let hosts: Vec<&str> = self.hosts.iter().map(MatchPattern::as_str).collect();
            lines.push(format!("Read and change your data on {}", hosts.join(", ")));
        }
        for api in &self.apis {
            if let Some(warning) = api.warning() {
                let warning = warning.to_owned();
                if !lines.contains(&warning) {
                    lines.push(warning);
                }
            }
        }
        lines
    }
}

/// The browser's live grant for one extension.
#[derive(Clone, Debug, Default)]
pub struct Grant {
    granted: PermissionSet,
    /// Hosts the user withheld from the required host permissions
    /// (runtime host restriction).
    withheld: Vec<MatchPattern>,
    /// Tabs with a temporary `activeTab` grant, by tab ID.
    active_tabs: BTreeSet<u64>,
    /// Whether the user allowed the extension in private sessions.
    private_allowed: bool,
    epoch: u64,
}

impl Grant {
    /// A grant of `permissions`.
    pub fn new(permissions: PermissionSet) -> Self {
        Self {
            granted: permissions,
            ..Self::default()
        }
    }

    /// The granted permissions.
    pub fn permissions(&self) -> &PermissionSet {
        &self.granted
    }

    /// The revocation epoch: it changes on every narrowing or widening.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Whether `api` is granted.
    pub fn has(&self, api: ApiPermission) -> bool {
        self.granted.has(api)
    }

    /// Whether the extension may access `url` (in tab `tab`, if known).
    pub fn allows_url(&self, url: &Url, tab: Option<u64>) -> bool {
        if self.withheld.iter().any(|pattern| pattern.matches(url)) {
            return tab.is_some_and(|tab| self.active_tabs.contains(&tab));
        }
        self.granted.allows_url(url)
            || tab.is_some_and(|tab| {
                self.granted.has(ApiPermission::ActiveTab)
                    && self.active_tabs.contains(&tab)
                    && matches!(url.scheme(), "http" | "https" | "file")
            })
    }

    /// Whether the extension runs in private sessions.
    pub fn private_allowed(&self) -> bool {
        self.private_allowed
    }

    /// Allow or disallow private sessions (a separate user grant).
    pub fn set_private_allowed(&mut self, allowed: bool) {
        if self.private_allowed != allowed {
            self.private_allowed = allowed;
            self.epoch += 1;
        }
    }

    /// Add permissions the user approved.
    pub fn widen(&mut self, permissions: &PermissionSet) {
        self.granted.extend(permissions);
        self.withheld
            .retain(|pattern| !permissions.hosts().contains(pattern));
        self.epoch += 1;
    }

    /// Remove permissions; effective at once for every later check.
    pub fn revoke(&mut self, permissions: &PermissionSet) {
        self.granted.remove(permissions);
        self.epoch += 1;
    }

    /// Withhold a host the extension otherwise has (the user's site access
    /// control).
    pub fn withhold_host(&mut self, pattern: MatchPattern) {
        if !self.withheld.contains(&pattern) {
            self.withheld.push(pattern);
        }
        self.epoch += 1;
    }

    /// The user invoked the extension on tab `tab` (a trusted gesture).
    pub fn grant_active_tab(&mut self, tab: u64) {
        if self.active_tabs.insert(tab) {
            self.epoch += 1;
        }
    }

    /// Tab `tab` navigated to another site or closed: `activeTab` ends.
    pub fn end_active_tab(&mut self, tab: u64) {
        if self.active_tabs.remove(&tab) {
            self.epoch += 1;
        }
    }
}
