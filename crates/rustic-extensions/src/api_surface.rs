//! The declared `rustic.*` API surface and its Manifest V2 reference
//! (EXT-10).
//!
//! [`SUPPORTED`] lists every member the runtime defines, the world roles
//! that get it, and the Chrome Manifest V2 member whose behavior it follows.
//! The supported-API corpus (`tests/api_corpus.rs`) checks that the
//! installed objects match this table exactly and runs reference cases
//! against it. [`NOT_PROVIDED`] lists the MV2 namespaces Rustic does not
//! offer, with the reason; an extension that needs one is refused at
//! install through its permission or simply finds the namespace absent.

/// What kind of member an entry is.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    /// A function (callback and promise forms, as MV2 with the
    /// `browser.*` promise convention).
    Method,
    /// An event object with `addListener`, `removeListener`,
    /// `hasListener` and `hasListeners`.
    Event,
    /// A plain value.
    Property,
}

/// Which worlds get a member.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Roles {
    /// Background pages, popups and options pages only.
    Background,
    /// Those and content scripts.
    All,
}

/// One supported member.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Member {
    /// The path under `rustic`, such as `runtime.sendMessage`.
    pub path: &'static str,
    /// Its kind.
    pub kind: Kind,
    /// Which worlds see it.
    pub roles: Roles,
    /// The MV2 member it follows (under `chrome.`), and how it differs.
    pub reference: &'static str,
}

const fn m(path: &'static str, roles: Roles, reference: &'static str) -> Member {
    Member {
        path,
        kind: Kind::Method,
        roles,
        reference,
    }
}

const fn e(path: &'static str, roles: Roles, reference: &'static str) -> Member {
    Member {
        path,
        kind: Kind::Event,
        roles,
        reference,
    }
}

const fn p(path: &'static str, roles: Roles, reference: &'static str) -> Member {
    Member {
        path,
        kind: Kind::Property,
        roles,
        reference,
    }
}

use Roles::{All, Background};

/// Every member the runtime defines.
pub const SUPPORTED: &[Member] = &[
    p("runtime.id", All, "runtime.id"),
    p(
        "runtime.lastError",
        All,
        "runtime.lastError: set only inside a failed call's callback",
    ),
    m(
        "runtime.getURL",
        All,
        "runtime.getURL: the extension origin plus the path, leading slashes dropped",
    ),
    m("runtime.getManifest", All, "runtime.getManifest: a promise"),
    m(
        "runtime.sendMessage",
        All,
        "runtime.sendMessage: JSON messages; no receiver is an error",
    ),
    m("runtime.connect", All, "runtime.connect"),
    m(
        "runtime.openOptionsPage",
        Background,
        "runtime.openOptionsPage",
    ),
    e(
        "runtime.onMessage",
        All,
        "runtime.onMessage: return true or a promise to reply later",
    ),
    e("runtime.onConnect", All, "runtime.onConnect"),
    e("runtime.onInstalled", All, "runtime.onInstalled"),
    e("runtime.onStartup", All, "runtime.onStartup"),
    e("runtime.onSuspend", All, "runtime.onSuspend"),
    m(
        "extension.getURL",
        All,
        "extension.getURL (deprecated alias)",
    ),
    m(
        "storage.local.get",
        All,
        "storage.local.get: null, a key, keys or defaults",
    ),
    m("storage.local.set", All, "storage.local.set"),
    m("storage.local.remove", All, "storage.local.remove"),
    m("storage.local.clear", All, "storage.local.clear"),
    m(
        "storage.local.getBytesInUse",
        All,
        "storage.local.getBytesInUse",
    ),
    e(
        "storage.onChanged",
        All,
        "storage.onChanged: (changes, 'local')",
    ),
    m(
        "tabs.sendMessage",
        Background,
        "tabs.sendMessage: with options.frameId",
    ),
    m("tabs.connect", Background, "tabs.connect"),
    m(
        "tabs.query",
        Background,
        "tabs.query: url and title only with the tabs permission",
    ),
    e(
        "webRequest.onBeforeRequest",
        Background,
        "webRequest.onBeforeRequest: cancel and redirectUrl, bounded listener time",
    ),
    e(
        "webRequest.onBeforeSendHeaders",
        Background,
        "webRequest.onBeforeSendHeaders: requestHeaders, protected fields kept",
    ),
    e(
        "webRequest.onSendHeaders",
        Background,
        "webRequest.onSendHeaders",
    ),
    e(
        "webRequest.onHeadersReceived",
        Background,
        "webRequest.onHeadersReceived: responseHeaders, cancel",
    ),
    e(
        "webRequest.onAuthRequired",
        Background,
        "webRequest.onAuthRequired: observed only; credentials stay in the browser",
    ),
    e(
        "webRequest.onBeforeRedirect",
        Background,
        "webRequest.onBeforeRedirect",
    ),
    e(
        "webRequest.onResponseStarted",
        Background,
        "webRequest.onResponseStarted",
    ),
    e(
        "webRequest.onCompleted",
        Background,
        "webRequest.onCompleted",
    ),
    e(
        "webRequest.onErrorOccurred",
        Background,
        "webRequest.onErrorOccurred",
    ),
    m(
        "webRequest.handlerBehaviorChanged",
        Background,
        "webRequest.handlerBehaviorChanged",
    ),
    m(
        "browserAction.setTitle",
        Background,
        "browserAction.setTitle",
    ),
    m(
        "browserAction.setBadgeText",
        Background,
        "browserAction.setBadgeText: per tab or global",
    ),
    m(
        "browserAction.setBadgeBackgroundColor",
        Background,
        "browserAction.setBadgeBackgroundColor",
    ),
    m(
        "browserAction.setPopup",
        Background,
        "browserAction.setPopup",
    ),
    m("browserAction.enable", Background, "browserAction.enable"),
    m("browserAction.disable", Background, "browserAction.disable"),
    m(
        "browserAction.show",
        Background,
        "pageAction.show on a browser action",
    ),
    m(
        "browserAction.hide",
        Background,
        "pageAction.hide on a browser action",
    ),
    m(
        "browserAction.getTitle",
        Background,
        "browserAction.getTitle",
    ),
    m(
        "browserAction.getBadgeText",
        Background,
        "browserAction.getBadgeText",
    ),
    e(
        "browserAction.onClicked",
        Background,
        "browserAction.onClicked",
    ),
    m("pageAction.setTitle", Background, "pageAction.setTitle"),
    m(
        "pageAction.setBadgeText",
        Background,
        "no MV2 equivalent: page actions share the action model",
    ),
    m(
        "pageAction.setBadgeBackgroundColor",
        Background,
        "no MV2 equivalent: page actions share the action model",
    ),
    m("pageAction.setPopup", Background, "pageAction.setPopup"),
    m(
        "pageAction.enable",
        Background,
        "no MV2 equivalent: same as pageAction.show",
    ),
    m(
        "pageAction.disable",
        Background,
        "no MV2 equivalent: same as pageAction.hide",
    ),
    m("pageAction.show", Background, "pageAction.show"),
    m("pageAction.hide", Background, "pageAction.hide"),
    m("pageAction.getTitle", Background, "pageAction.getTitle"),
    m(
        "pageAction.getBadgeText",
        Background,
        "no MV2 equivalent: page actions share the action model",
    ),
    e("pageAction.onClicked", Background, "pageAction.onClicked"),
    m("permissions.contains", Background, "permissions.contains"),
    m("permissions.getAll", Background, "permissions.getAll"),
    m(
        "permissions.request",
        Background,
        "permissions.request: only during a user gesture, optional permissions only",
    ),
    m("permissions.remove", Background, "permissions.remove"),
    e("permissions.onAdded", Background, "permissions.onAdded"),
    e("permissions.onRemoved", Background, "permissions.onRemoved"),
    m(
        "alarms.create",
        Background,
        "alarms.create: at least one minute apart, as in release Chrome",
    ),
    m("alarms.clear", Background, "alarms.clear"),
    e("alarms.onAlarm", Background, "alarms.onAlarm"),
];

/// MV2 namespaces Rustic does not offer, and why. Each one either has
/// its permission in [`crate::permissions::UNSUPPORTED_PERMISSIONS`] (the
/// install is refused) or is a gap recorded as debt.
pub const NOT_PROVIDED: &[(&str, &str)] = &[
    ("bookmarks", "no bookmark store in the shell yet"),
    ("browsingData", "refused permission"),
    ("contentSettings", "refused permission"),
    (
        "contextMenus",
        "permission accepted, API not provided yet (TD-256)",
    ),
    ("cookies", "page cookies stay in the network process"),
    ("debugger", "refused permission"),
    ("dns", "permission accepted, API not provided yet (TD-256)"),
    ("downloads", "refused permission"),
    ("history", "refused permission"),
    ("identity", "refused permission"),
    ("management", "refused permission"),
    ("nativeMessaging", "refused permission"),
    (
        "notifications",
        "permission accepted, API not provided yet (TD-256)",
    ),
    (
        "privacy",
        "permission accepted, API not provided yet (TD-256)",
    ),
    ("proxy", "refused permission"),
    (
        "tabs.executeScript",
        "content scripts are declared in the manifest only",
    ),
    (
        "webNavigation",
        "permission accepted, API not provided yet (TD-256)",
    ),
];

/// The members a world of `role` gets (`content` or any other role).
pub fn for_role(content: bool) -> impl Iterator<Item = &'static Member> {
    SUPPORTED
        .iter()
        .filter(move |member| !content || member.roles == Roles::All)
}
