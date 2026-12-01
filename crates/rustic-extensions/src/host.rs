//! The in-process extension host (EXT-03 to EXT-06, EXT-09): background
//! pages as scripted documents, content scripts in isolated worlds over the
//! page's document, and the handling of every `rustic.*` request.
//!
//! The host owns the policy core ([`ExtensionSystem`]) and the script
//! contexts. Pages belong to the embedder; it lends them through [`Pages`]
//! when content worlds must run.

use std::collections::{BTreeMap, VecDeque};
use std::time::Duration;

use rustic_devtools::json::Value as Json;
use rustic_engine::{Engine, IsolatedWorld, ScriptedDocument, TaskLimits};
use rustic_html::ParserLimits;
use rustic_url::Url;

use crate::manifest::{Background, RunAt};
use crate::messaging::{ContextId, ContextKind, MessageError, PortEvent, PortId, Target};
use crate::package::{ExtensionId, Package, PackageError, PackageLimits};
use crate::permissions::{ApiPermission, PermissionSet};
use crate::runtime::{ApiBridge, Request, Role, RuntimeError, install_api};
use crate::system::{Effect, ExtensionSystem, SystemError};
use crate::ui::{ActionState, Level, PermissionPrompt};
use crate::web_request::{
    CallbackError, Decision, Event, ListenerId, RequestDetails, RequestFilter,
};

/// Heap for one content-script world.
pub const WORLD_HEAP_BYTES: usize = 32 << 20;
/// Most rounds of request handling in one [`ExtensionHost::pump`].
pub const MAX_PUMP_ROUNDS: usize = 64;
/// Maximum extension popup width in CSS pixels (trusted shell overlay cap).
pub const POPUP_MAX_WIDTH_PX: u32 = 600;
/// Maximum extension popup height in CSS pixels (trusted shell overlay cap).
pub const POPUP_MAX_HEIGHT_PX: u32 = 600;
/// Default extension popup width in CSS pixels.
pub const POPUP_DEFAULT_WIDTH_PX: u32 = 360;
/// Default extension popup height in CSS pixels.
pub const POPUP_DEFAULT_HEIGHT_PX: u32 = 420;

/// Toolbar button state for one extension on one tab.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ToolbarActionInfo {
    /// Owning extension.
    pub extension: ExtensionId,
    /// Verified manifest name.
    pub name: String,
    /// `browser_action` or `page_action`.
    pub kind: crate::manifest::ActionKind,
    /// Effective tooltip title.
    pub title: String,
    /// Effective badge text (at most 4 characters).
    pub badge_text: Option<String>,
    /// Effective badge background color (RGBA).
    pub badge_color: Option<[u8; 4]>,
    /// Default icon path in the package, if declared.
    pub icon_path: Option<String>,
    /// Effective popup page path in the package, if any.
    pub popup: Option<String>,
    /// Whether the action is enabled on this tab.
    pub enabled: bool,
    /// Whether the action is visible on this tab.
    pub visible: bool,
}

/// Snapshot of an open extension popup view for the trusted shell.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PopupView {
    /// Owning extension.
    pub extension: ExtensionId,
    /// Tab the popup was opened for.
    pub tab: u64,
    /// Package path of the popup HTML document.
    pub page_path: String,
    /// Extension-origin URL of the popup document.
    pub url: Url,
    /// Popup title (manifest name or action title).
    pub title: String,
    /// Rendered popup HTML markup (bounded).
    pub html: String,
    /// Popup width in CSS pixels (clamped to [`POPUP_MAX_WIDTH_PX`]).
    pub width_px: u32,
    /// Popup height in CSS pixels (clamped to [`POPUP_MAX_HEIGHT_PX`]).
    pub height_px: u32,
}

/// One matching content-script entry resolved to its CSS and JS source texts.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContentScriptBundle {
    /// Owning extension.
    pub extension: ExtensionId,
    /// When the bundle runs.
    pub run_at: RunAt,
    /// Stylesheet sources, in manifest order.
    pub css: Vec<String>,
    /// Script sources, in manifest order.
    pub js: Vec<String>,
    /// Whether this entry also applies to subframes.
    pub all_frames: bool,
}

/// The embedder's documents, by tab and frame.
pub trait Pages {
    /// The scripted document in `frame` of `tab`, if it is loaded.
    fn page(&mut self, tab: u64, frame: u64) -> Option<&mut ScriptedDocument>;
}

impl Pages for BTreeMap<(u64, u64), ScriptedDocument> {
    fn page(&mut self, tab: u64, frame: u64) -> Option<&mut ScriptedDocument> {
        self.get_mut(&(tab, frame))
    }
}

/// No pages (background-only pumping).
#[derive(Debug, Default)]
pub struct NoPages;

impl Pages for NoPages {
    fn page(&mut self, _tab: u64, _frame: u64) -> Option<&mut ScriptedDocument> {
        None
    }
}

struct BackgroundContext {
    document: ScriptedDocument,
    bridge: ApiBridge,
    context: ContextId,
}

struct PopupContext {
    extension: ExtensionId,
    tab: u64,
    page_path: String,
    url: Url,
    title: String,
    html: String,
    document: ScriptedDocument,
    bridge: ApiBridge,
    context: ContextId,
    width_px: u32,
    height_px: u32,
}

struct ContentWorld {
    extension: ExtensionId,
    world: IsolatedWorld,
    bridge: ApiBridge,
    context: ContextId,
    tab: u64,
    frame: u64,
}

/// Where a reply goes: the call that sent the message, and how many
/// receivers have yet to answer.
#[derive(Clone, Copy, Debug)]
struct ReplyRoute {
    to: ContextId,
    call_id: u64,
    waiting: usize,
}

/// Why the host refused an operation.
#[derive(Debug)]
pub enum HostError {
    /// The package is invalid.
    Package(PackageError),
    /// The system refused.
    System(SystemError),
    /// A script context failed.
    Runtime(RuntimeError),
    /// The page or document is gone.
    NoDocument,
}

impl std::fmt::Display for HostError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Package(error) => error.fmt(formatter),
            Self::System(error) => error.fmt(formatter),
            Self::Runtime(error) => error.fmt(formatter),
            Self::NoDocument => formatter.write_str("the document is gone"),
        }
    }
}

impl std::error::Error for HostError {}

/// A browser's extension host.
pub struct ExtensionHost {
    /// The policy core.
    pub system: ExtensionSystem,
    engine: Engine,
    backgrounds: BTreeMap<ExtensionId, BackgroundContext>,
    popup: Option<PopupContext>,
    worlds: Vec<ContentWorld>,
    reply_queues: BTreeMap<ContextId, VecDeque<u64>>,
    routes: BTreeMap<u64, ReplyRoute>,
    next_reply: u64,
    listeners: BTreeMap<(ExtensionId, u64), ListenerId>,
    alarms: BTreeMap<(ExtensionId, String), Duration>,
    options_requests: Vec<ExtensionId>,
    pending_responses: Vec<(ContextId, Json)>,
    outgoing: VecDeque<(ContextId, Json)>,
    gesture: bool,
    prompt_handler: Box<dyn FnMut(&PermissionPrompt) -> bool>,
    now: Duration,
}

impl std::fmt::Debug for ExtensionHost {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ExtensionHost")
            .field("backgrounds", &self.backgrounds.len())
            .field("popup", &self.popup.is_some())
            .field("worlds", &self.worlds.len())
            .finish_non_exhaustive()
    }
}

impl Default for ExtensionHost {
    fn default() -> Self {
        Self::new()
    }
}

fn extension_url(id: &ExtensionId, path: &str) -> Url {
    Url::parse(&format!("{}/{path}", id.origin()), None)
        .unwrap_or_else(|_| Url::parse("about:blank", None).expect("a valid URL"))
}

impl ExtensionHost {
    /// A host with nothing installed.
    pub fn new() -> Self {
        Self {
            system: ExtensionSystem::new(),
            engine: Engine::new(1024),
            backgrounds: BTreeMap::new(),
            popup: None,
            worlds: Vec::new(),
            reply_queues: BTreeMap::new(),
            routes: BTreeMap::new(),
            next_reply: 0,
            listeners: BTreeMap::new(),
            alarms: BTreeMap::new(),
            options_requests: Vec::new(),
            pending_responses: Vec::new(),
            outgoing: VecDeque::new(),
            gesture: false,
            // Without trusted UI attached, runtime prompts are declined.
            prompt_handler: Box::new(|_| false),
            now: Duration::ZERO,
        }
    }

    /// Set the host clock (time since an arbitrary origin).
    pub fn set_time(&mut self, now: Duration) {
        self.now = now;
    }

    /// Verify package bytes and return the install prompt.
    pub fn request_install(&mut self, bytes: &[u8]) -> Result<PermissionPrompt, HostError> {
        let package =
            Package::open(bytes, &PackageLimits::default()).map_err(HostError::Package)?;
        self.system
            .request_install(package)
            .map_err(HostError::System)
    }

    /// The user accepted the install prompt: install and start.
    pub fn approve_install(&mut self, id: &ExtensionId) -> Result<(), HostError> {
        let effects = self
            .system
            .approve_install(id, self.now)
            .map_err(HostError::System)?;
        self.apply(effects);
        if self.backgrounds.contains_key(id) {
            self.fire(
                id,
                "runtime.onInstalled",
                vec![Json::object([("reason", Json::string("install"))])],
            );
        }
        Ok(())
    }

    /// Disable an extension.
    pub fn disable(&mut self, id: &ExtensionId) -> Result<(), HostError> {
        let effects = self.system.disable(id).map_err(HostError::System)?;
        self.apply(effects);
        Ok(())
    }

    /// Enable an extension.
    pub fn enable(&mut self, id: &ExtensionId) -> Result<(), HostError> {
        let effects = self
            .system
            .enable(id, self.now)
            .map_err(HostError::System)?;
        self.apply(effects);
        Ok(())
    }

    /// Revoke permissions now.
    pub fn revoke(
        &mut self,
        id: &ExtensionId,
        permissions: &PermissionSet,
    ) -> Result<(), HostError> {
        let effects = self
            .system
            .revoke(id, permissions)
            .map_err(HostError::System)?;
        self.apply(effects);
        self.listeners.retain(|(extension, _), listener| {
            extension != id
                || self
                    .system
                    .web_request
                    .listeners()
                    .iter()
                    .any(|l| l.id == *listener)
        });
        Ok(())
    }

    /// Whether `id` has a running background page.
    pub fn background_running(&self, id: &ExtensionId) -> bool {
        self.backgrounds.contains_key(id)
    }

    /// How many content worlds exist (for tests and diagnostics).
    pub fn world_count(&self) -> usize {
        self.worlds.len()
    }

    /// Options pages the extensions asked to open.
    pub fn take_options_requests(&mut self) -> Vec<ExtensionId> {
        std::mem::take(&mut self.options_requests)
    }

    /// Carry out system effects.
    pub fn apply(&mut self, effects: Vec<Effect>) {
        let mut queue: VecDeque<Effect> = effects.into();
        while let Some(effect) = queue.pop_front() {
            match effect {
                Effect::StartBackground(id) => match self.start_background(&id) {
                    Ok(()) => queue.extend(self.system.background_started(&id, self.now)),
                    Err(error) => {
                        self.system
                            .diagnose(&id, Level::Error, "background", error.to_string());
                        self.stop_background(&id);
                        queue.extend(self.system.background_crashed(&id, self.now));
                    }
                },
                Effect::StopBackground(id) => self.stop_background(&id),
                Effect::Deliver(id, events) => {
                    for event in events {
                        if let Ok(message) = Json::parse(&event) {
                            self.deliver_background(&id, &message);
                        }
                    }
                }
                Effect::RemoveWorlds(id) => {
                    let grant = self
                        .system
                        .get(&id)
                        .filter(|i| i.enabled)
                        .map(|i| i.grant.clone());
                    self.worlds.retain(|world| {
                        world.extension != id
                            || grant.as_ref().is_some_and(|grant| {
                                self.system
                                    .router
                                    .sender(world.context)
                                    .is_some_and(|sender| {
                                        grant.allows_url(&sender.url, Some(world.tab))
                                    })
                            })
                    });
                }
            }
        }
    }

    fn start_background(&mut self, id: &ExtensionId) -> Result<(), HostError> {
        let installed = self.system.get(id).ok_or(HostError::NoDocument)?;
        let package = installed.package.clone();
        let (page_path, markup, scripts) = match &package.manifest().background {
            Some(Background::Scripts { scripts, .. }) => (
                "_generated_background_page.html".to_owned(),
                "<!doctype html><html><head></head><body></body></html>".to_owned(),
                scripts.clone(),
            ),
            Some(Background::Page { page, .. }) => {
                let markup = package.text(page).unwrap_or_default().to_owned();
                let scripts = script_sources(&markup);
                (page.clone(), markup, scripts)
            }
            None => return Ok(()),
        };
        let mut load = self
            .engine
            .begin_document(ParserLimits::default())
            .map_err(|_| HostError::NoDocument)?;
        load.feed(markup.as_bytes())
            .map_err(|_| HostError::NoDocument)?;
        let mut document = load
            .finish()
            .map_err(|_| HostError::NoDocument)?
            .into_scripted(TaskLimits::default())
            .map_err(|_| HostError::NoDocument)?;
        // Extension pages never compile strings (their policy has no
        // 'unsafe-eval', ADR 0102).
        let _ = document.set_string_compilation_allowed(false);
        let agent = document
            .devtools_agent()
            .map_err(|_| HostError::NoDocument)?;
        let bridge = install_api(agent, Role::Background, id.as_str(), &id.origin())
            .map_err(HostError::Runtime)?;
        for script in &scripts {
            let source = package.text(script).unwrap_or_default();
            bridge
                .run_script(agent, source)
                .map_err(HostError::Runtime)?;
        }
        let context = self
            .system
            .register_context(
                id,
                ContextKind::Background,
                extension_url(id, &page_path),
                false,
            )
            .ok_or(HostError::NoDocument)?;
        self.backgrounds.insert(
            id.clone(),
            BackgroundContext {
                document,
                bridge,
                context,
            },
        );
        self.pump(&mut NoPages);
        Ok(())
    }

    fn stop_background(&mut self, id: &ExtensionId) {
        if let Some(background) = self.backgrounds.remove(id) {
            self.system.router.unregister(background.context);
            self.reply_queues.remove(&background.context);
        }
        if self.popup.as_ref().is_some_and(|p| &p.extension == id) {
            self.close_popup();
        }
        self.system.web_request.remove_extension(id);
        self.listeners.retain(|(extension, _), _| extension != id);
    }

    fn deliver_background(&mut self, id: &ExtensionId, message: &Json) {
        let Some(background) = self.backgrounds.get_mut(id) else {
            return;
        };
        let Ok(agent) = background.document.devtools_agent() else {
            return;
        };
        if let Err(error) = background.bridge.dispatch(agent, message) {
            self.system
                .diagnose(id, Level::Error, "background", error.to_string());
        }
    }

    /// Fire a browser event at an extension's background page (through its
    /// lifecycle, so an event page starts for it).
    pub fn fire(&mut self, id: &ExtensionId, name: &str, args: Vec<Json>) {
        let message = Json::object([
            ("type", Json::string("event")),
            ("name", Json::string(name)),
            ("args", Json::Array(args)),
        ]);
        let effects = self
            .system
            .background_event(id, message.to_json(), self.now);
        self.apply(effects);
        self.pump(&mut NoPages);
    }

    /// The user clicked an extension's toolbar action in `tab`: a trusted
    /// gesture that grants `activeTab`.
    pub fn click_action(&mut self, id: &ExtensionId, tab: u64, url: &Url) {
        if let Some(installed) = self.system.get_mut(id) {
            installed.grant.grant_active_tab(tab);
        }
        let kind = match self
            .system
            .get(id)
            .and_then(|installed| installed.package.manifest().action.as_ref())
            .map(|action| action.kind)
        {
            Some(crate::manifest::ActionKind::Page) => "pageAction.onClicked",
            _ => "browserAction.onClicked",
        };
        self.fire(
            id,
            kind,
            vec![Json::object([
                ("id", Json::Number(tab as f64)),
                ("url", Json::string(url.serialize())),
            ])],
        );
    }

    /// Toolbar action state for every enabled extension that declares a
    /// `browser_action` or `page_action`, evaluated for `tab`.
    pub fn toolbar_actions(&self, tab: u64) -> Vec<ToolbarActionInfo> {
        let mut out = Vec::new();
        for installed in self.system.installed() {
            if !installed.enabled {
                continue;
            }
            let (Some(decl), Some(model)) = (
                installed.package.manifest().action.as_ref(),
                installed.action.as_ref(),
            ) else {
                continue;
            };
            let state = model.effective(tab);
            let enabled = state
                .enabled
                .unwrap_or(decl.kind == crate::manifest::ActionKind::Browser);
            out.push(ToolbarActionInfo {
                extension: installed.package.id().clone(),
                name: installed.package.manifest().name.clone(),
                kind: decl.kind,
                title: state
                    .title
                    .unwrap_or_else(|| installed.package.manifest().name.clone()),
                badge_text: state.badge_text,
                badge_color: state.badge_color,
                icon_path: decl.default_icon.clone(),
                popup: state.popup,
                enabled,
                visible: model.visible(tab),
            });
        }
        out
    }

    /// Click an extension's toolbar action: if it is enabled and has a popup
    /// page for `tab`, open that popup and return its snapshot; otherwise
    /// dispatch `browserAction.onClicked` / `pageAction.onClicked` and return
    /// `Ok(None)`.
    pub fn click_action_or_open_popup(
        &mut self,
        id: &ExtensionId,
        tab: u64,
        url: &Url,
    ) -> Result<Option<PopupView>, HostError> {
        let (enabled, popup) = {
            let Some(installed) = self.system.get(id).filter(|i| i.enabled) else {
                return Err(HostError::NoDocument);
            };
            let Some(decl) = installed.package.manifest().action.as_ref() else {
                return Err(HostError::NoDocument);
            };
            let Some(model) = installed.action.as_ref() else {
                return Err(HostError::NoDocument);
            };
            let state = model.effective(tab);
            let enabled = state
                .enabled
                .unwrap_or(decl.kind == crate::manifest::ActionKind::Browser);
            (enabled, state.popup)
        };
        if !enabled {
            return Ok(None);
        }
        if popup.is_some() {
            return self.open_popup(id, tab, url).map(Some);
        }
        self.click_action(id, tab, url);
        Ok(None)
    }

    /// Open `id`'s popup page for `tab` in an extension-origin scripted
    /// document with `Role::Popup` APIs installed.
    pub fn open_popup(
        &mut self,
        id: &ExtensionId,
        tab: u64,
        _url: &Url,
    ) -> Result<PopupView, HostError> {
        let (package, page_path, title) = {
            let installed = self
                .system
                .get(id)
                .filter(|i| i.enabled)
                .ok_or(HostError::NoDocument)?;
            let model = installed.action.as_ref().ok_or(HostError::NoDocument)?;
            let state = model.effective(tab);
            let page_path = state.popup.ok_or(HostError::NoDocument)?;
            let title = state
                .title
                .unwrap_or_else(|| installed.package.manifest().name.clone());
            (installed.package.clone(), page_path, title)
        };
        let markup = package.text(&page_path).ok_or(HostError::NoDocument)?;
        let scripts = script_sources(markup);
        self.close_popup();
        if let Some(installed) = self.system.get_mut(id) {
            installed.grant.grant_active_tab(tab);
        }
        let mut load = self
            .engine
            .begin_document(ParserLimits::default())
            .map_err(|_| HostError::NoDocument)?;
        load.feed(markup.as_bytes())
            .map_err(|_| HostError::NoDocument)?;
        let mut document = load
            .finish()
            .map_err(|_| HostError::NoDocument)?
            .into_scripted(TaskLimits::default())
            .map_err(|_| HostError::NoDocument)?;
        let _ = document.set_string_compilation_allowed(false);
        let agent = document
            .devtools_agent()
            .map_err(|_| HostError::NoDocument)?;
        let bridge = install_api(agent, Role::ExtensionPage, id.as_str(), &id.origin())
            .map_err(HostError::Runtime)?;
        for script in &scripts {
            let source = package.text(script).unwrap_or_default();
            bridge
                .run_script(agent, source)
                .map_err(HostError::Runtime)?;
        }
        let popup_url = extension_url(id, &page_path);
        let context = self
            .system
            .register_context(id, ContextKind::ExtensionPage, popup_url.clone(), false)
            .ok_or(HostError::NoDocument)?;
        let width_px = POPUP_DEFAULT_WIDTH_PX.min(POPUP_MAX_WIDTH_PX);
        let height_px = POPUP_DEFAULT_HEIGHT_PX.min(POPUP_MAX_HEIGHT_PX);
        let html = markup.to_owned();
        self.popup = Some(PopupContext {
            extension: id.clone(),
            tab,
            page_path: page_path.clone(),
            url: popup_url.clone(),
            title: title.clone(),
            html: html.clone(),
            document,
            bridge,
            context,
            width_px,
            height_px,
        });
        self.pump(&mut NoPages);
        Ok(PopupView {
            extension: id.clone(),
            tab,
            page_path,
            url: popup_url,
            title,
            html,
            width_px,
            height_px,
        })
    }

    /// Close the active extension popup, if any.
    pub fn close_popup(&mut self) -> bool {
        let Some(popup) = self.popup.take() else {
            return false;
        };
        self.system.router.unregister(popup.context);
        self.reply_queues.remove(&popup.context);
        true
    }

    /// Snapshot of the currently open extension popup, if any.
    pub fn active_popup_view(&self) -> Option<PopupView> {
        self.popup.as_ref().map(|p| PopupView {
            extension: p.extension.clone(),
            tab: p.tab,
            page_path: p.page_path.clone(),
            url: p.url.clone(),
            title: p.title.clone(),
            html: p.html.clone(),
            width_px: p.width_px,
            height_px: p.height_px,
        })
    }

    /// Evaluate `source` in the currently open popup document (tests/devtools).
    pub fn evaluate_in_popup(&mut self, source: &str) -> Result<String, HostError> {
        let popup = self.popup.as_mut().ok_or(HostError::NoDocument)?;
        let agent = popup
            .document
            .devtools_agent()
            .map_err(|_| HostError::NoDocument)?;
        let result = match agent.evaluate(source) {
            Ok(value) => {
                let _ = agent.run_jobs();
                Ok(agent.display(value))
            }
            Err(rustic_js::EvalError::Throw(value)) => Err(HostError::Runtime(
                RuntimeError::Threw(agent.describe_value(value)),
            )),
            Err(error) => Err(HostError::Runtime(RuntimeError::Threw(format!(
                "{error:?}"
            )))),
        };
        self.pump(&mut NoPages);
        result
    }

    /// Matching content-script bundles for a document at `url`.
    pub fn content_scripts_for_document(
        &self,
        url: &Url,
        tab: u64,
        top_frame: bool,
        private: bool,
    ) -> Vec<ContentScriptBundle> {
        let scripts = self
            .system
            .content_scripts_for(url, tab, top_frame, private);
        let mut out = Vec::new();
        for (id, index) in scripts {
            let Some(installed) = self.system.get(&id) else {
                continue;
            };
            let entry = &installed.package.manifest().content_scripts[index];
            let css = entry
                .css
                .iter()
                .filter_map(|path| installed.package.text(path).map(str::to_owned))
                .collect();
            let js = entry
                .js
                .iter()
                .filter_map(|path| installed.package.text(path).map(str::to_owned))
                .collect();
            out.push(ContentScriptBundle {
                extension: id,
                run_at: entry.run_at,
                css,
                js,
                all_frames: entry.all_frames,
            });
        }
        out
    }

    /// A frame's document is going away or navigating: its worlds and
    /// contexts end, and per-tab `activeTab` grants end for a top frame.
    pub fn document_gone(&mut self, tab: u64, frame: u64) {
        self.system.router.document_gone(tab, frame);
        self.worlds
            .retain(|world| !(world.tab == tab && world.frame == frame));
        if frame == 0 {
            if self.popup.as_ref().is_some_and(|p| p.tab == tab) {
                self.close_popup();
            }
            let ids: Vec<ExtensionId> = self
                .system
                .installed()
                .map(|installed| installed.package.id().clone())
                .collect();
            for id in ids {
                if let Some(installed) = self.system.get_mut(&id) {
                    installed.grant.end_active_tab(tab);
                    if let Some(action) = installed.action.as_mut() {
                        action.tab_gone(tab);
                    }
                }
            }
        }
    }

    /// Run the content scripts for `run_at` in a frame's document. Each
    /// extension gets one isolated world per frame document, created on
    /// first use.
    #[allow(
        clippy::too_many_arguments,
        reason = "the frame identity the browser attributes contexts with"
    )]
    pub fn inject(
        &mut self,
        tab: u64,
        frame: u64,
        document_epoch: u64,
        url: &Url,
        private: bool,
        document: &mut ScriptedDocument,
        run_at: RunAt,
    ) -> Result<usize, HostError> {
        let scripts = self
            .system
            .content_scripts_for(url, tab, frame == 0, private);
        let mut ran = 0;
        for (id, index) in scripts {
            let Some(installed) = self.system.get(&id) else {
                continue;
            };
            let script = installed.package.manifest().content_scripts[index].clone();
            if script.run_at != run_at {
                continue;
            }
            let package = installed.package.clone();
            let position =
                match self.worlds.iter().position(|world| {
                    world.extension == id && world.tab == tab && world.frame == frame
                }) {
                    Some(position) => position,
                    None => {
                        let mut world = document
                            .create_isolated_world(WORLD_HEAP_BYTES)
                            .map_err(|_| HostError::NoDocument)?;
                        let bridge = document
                            .run_in_world(&mut world, |agent| {
                                install_api(agent, Role::Content, id.as_str(), &id.origin())
                            })
                            .map_err(|_| HostError::NoDocument)?
                            .map_err(HostError::Runtime)?;
                        let context = self
                            .system
                            .register_context(
                                &id,
                                ContextKind::ContentScript {
                                    tab,
                                    frame,
                                    document_epoch,
                                },
                                url.clone(),
                                private,
                            )
                            .ok_or(HostError::NoDocument)?;
                        self.worlds.push(ContentWorld {
                            extension: id.clone(),
                            world,
                            bridge,
                            context,
                            tab,
                            frame,
                        });
                        self.worlds.len() - 1
                    }
                };
            let content = &mut self.worlds[position];
            for path in &script.css {
                let css = package.text(path).unwrap_or_default();
                let inject = format!(
                    "(function(){{const s=document.createElement('style');s.textContent={};(document.head||document.documentElement).appendChild(s);}})()",
                    Json::string(css).to_json()
                );
                let bridge = &content.bridge;
                let result = document
                    .run_in_world(&mut content.world, |agent| {
                        bridge.run_script(agent, &inject)
                    })
                    .map_err(|_| HostError::NoDocument)?;
                if let Err(error) = result {
                    self.system
                        .diagnose(&id, Level::Error, "content script", error.to_string());
                }
            }
            for path in &script.js {
                let source = package.text(path).unwrap_or_default();
                let bridge = &content.bridge;
                let result = document
                    .run_in_world(&mut content.world, |agent| bridge.run_script(agent, source))
                    .map_err(|_| HostError::NoDocument)?;
                match result {
                    Ok(()) => ran += 1,
                    Err(error) => {
                        self.system.diagnose(
                            &id,
                            Level::Error,
                            "content script",
                            error.to_string(),
                        );
                    }
                }
            }
        }
        Ok(ran)
    }

    /// Run `source` in `id`'s isolated world in a frame (tests, devtools).
    pub fn evaluate_in_world(
        &mut self,
        id: &ExtensionId,
        tab: u64,
        frame: u64,
        document: &mut ScriptedDocument,
        source: &str,
    ) -> Result<String, HostError> {
        let world = self
            .worlds
            .iter_mut()
            .find(|world| world.extension == *id && world.tab == tab && world.frame == frame)
            .ok_or(HostError::NoDocument)?;
        document
            .run_in_world(&mut world.world, |agent| match agent.evaluate(source) {
                Ok(value) => Ok(agent.display(value)),
                Err(rustic_js::EvalError::Throw(value)) => Err(agent.describe_value(value)),
                Err(error) => Err(format!("{error:?}")),
            })
            .map_err(|_| HostError::NoDocument)?
            .map_err(|error| HostError::Runtime(RuntimeError::Threw(error)))
    }

    /// Run `source` in `id`'s background page.
    pub fn evaluate_in_background(
        &mut self,
        id: &ExtensionId,
        source: &str,
    ) -> Result<String, HostError> {
        let background = self.backgrounds.get_mut(id).ok_or(HostError::NoDocument)?;
        let agent = background
            .document
            .devtools_agent()
            .map_err(|_| HostError::NoDocument)?;
        let result = match agent.evaluate(source) {
            Ok(value) => {
                let _ = agent.run_jobs();
                Ok(agent.display(value))
            }
            Err(rustic_js::EvalError::Throw(value)) => Err(HostError::Runtime(
                RuntimeError::Threw(agent.describe_value(value)),
            )),
            Err(error) => Err(HostError::Runtime(RuntimeError::Threw(format!(
                "{error:?}"
            )))),
        };
        self.pump(&mut NoPages);
        result
    }

    /// Advance alarms and background lifecycles to the host time.
    pub fn tick(&mut self, pages: &mut dyn Pages) {
        let due: Vec<(ExtensionId, String)> = self
            .alarms
            .iter()
            .filter(|(_, at)| **at <= self.now)
            .map(|(key, _)| key.clone())
            .collect();
        for key in due {
            self.alarms.remove(&key);
            self.fire(
                &key.0,
                "alarms.onAlarm",
                vec![Json::object([("name", Json::string(key.1.clone()))])],
            );
        }
        let effects = self.system.tick(self.now);
        self.apply(effects);
        self.pump(pages);
    }

    /// Handle every context's requests and deliver queued messages until
    /// nothing is left (bounded by [`MAX_PUMP_ROUNDS`]).
    pub fn pump(&mut self, pages: &mut dyn Pages) {
        for _ in 0..MAX_PUMP_ROUNDS {
            let before = self.outgoing.len();
            self.flush_outgoing(pages);
            let mut work = self.outgoing.len() < before;
            // Requests.
            let ids: Vec<ExtensionId> = self.backgrounds.keys().cloned().collect();
            for id in ids {
                let requests = {
                    let Some(background) = self.backgrounds.get_mut(&id) else {
                        continue;
                    };
                    let Ok(agent) = background.document.devtools_agent() else {
                        continue;
                    };
                    (background.context, background.bridge.drain(agent))
                };
                work |= self.handle_requests(&id, requests.0, requests.1, Role::Background);
            }
            for index in 0..self.worlds.len() {
                let (tab, frame) = (self.worlds[index].tab, self.worlds[index].frame);
                let Some(document) = pages.page(tab, frame) else {
                    continue;
                };
                let world = &mut self.worlds[index];
                let bridge = &world.bridge;
                let Ok(requests) =
                    document.run_in_world(&mut world.world, |agent| bridge.drain(agent))
                else {
                    continue;
                };
                let (id, context) = (world.extension.clone(), world.context);
                work |= self.handle_requests(&id, context, requests, Role::Content);
            }
            if let Some((id, context, requests)) = self.popup.as_mut().and_then(|popup| {
                let agent = popup.document.devtools_agent().ok()?;
                Some((
                    popup.extension.clone(),
                    popup.context,
                    popup.bridge.drain(agent),
                ))
            }) {
                work |= self.handle_requests(&id, context, requests, Role::ExtensionPage);
            }
            // Deliveries.
            let contexts: Vec<ContextId> = self
                .backgrounds
                .values()
                .map(|background| background.context)
                .chain(self.popup.iter().map(|popup| popup.context))
                .chain(self.worlds.iter().map(|world| world.context))
                .collect();
            for context in contexts {
                let events = self.system.router.take(context);
                for event in events {
                    work = true;
                    let message = self.event_message(context, event);
                    self.deliver(context, &message, pages);
                }
            }
            if !work {
                return;
            }
        }
    }

    fn event_message(&mut self, context: ContextId, event: PortEvent) -> Json {
        match event {
            PortEvent::Message(delivery) if delivery.port.is_none() => {
                let reply = self
                    .reply_queues
                    .get_mut(&context)
                    .and_then(VecDeque::pop_front)
                    .unwrap_or(0);
                Json::object([
                    ("type", Json::string("message")),
                    ("sender", delivery.sender.to_json()),
                    ("payload", Json::string(delivery.payload)),
                    ("replyId", Json::Number(reply as f64)),
                ])
            }
            PortEvent::Message(delivery) => Json::object([
                ("type", Json::string("portMessage")),
                (
                    "port",
                    Json::Number(delivery.port.map_or(0, |port| port.0) as f64),
                ),
                ("payload", Json::string(delivery.payload)),
            ]),
            PortEvent::Connected { port, name, sender } => Json::object([
                ("type", Json::string("connect")),
                ("port", Json::Number(port.0 as f64)),
                ("name", Json::string(name)),
                ("sender", sender.to_json()),
            ]),
            PortEvent::Disconnected(port) => Json::object([
                ("type", Json::string("portDisconnect")),
                ("port", Json::Number(port.0 as f64)),
            ]),
        }
    }

    fn deliver(&mut self, context: ContextId, message: &Json, pages: &mut dyn Pages) {
        if let Some(id) = self
            .backgrounds
            .iter()
            .find(|(_, background)| background.context == context)
            .map(|(id, _)| id.clone())
        {
            self.deliver_background(&id, message);
            return;
        }
        if let Some(popup) = self.popup.as_mut().filter(|p| p.context == context) {
            let id = popup.extension.clone();
            if let Ok(agent) = popup.document.devtools_agent() {
                if let Err(error) = popup.bridge.dispatch(agent, message) {
                    self.system
                        .diagnose(&id, Level::Error, "popup", error.to_string());
                }
            }
            return;
        }
        let Some(world) = self
            .worlds
            .iter_mut()
            .find(|world| world.context == context)
        else {
            return;
        };
        let Some(document) = pages.page(world.tab, world.frame) else {
            return;
        };
        let bridge = &world.bridge;
        let result =
            document.run_in_world(&mut world.world, |agent| bridge.dispatch(agent, message));
        if let Ok(Err(error)) = result {
            let id = world.extension.clone();
            self.system
                .diagnose(&id, Level::Error, "content script", error.to_string());
        }
    }

    fn respond(&mut self, to: ContextId, call_id: u64, result: Result<Json, String>) {
        let message = match result {
            Ok(value) => Json::object([
                ("type", Json::string("response")),
                ("callId", Json::Number(call_id as f64)),
                ("result", value),
            ]),
            Err(error) => Json::object([
                ("type", Json::string("response")),
                ("callId", Json::Number(call_id as f64)),
                ("error", Json::string(error)),
            ]),
        };
        self.pending_responses.push((to, message));
    }

    fn handle_requests(
        &mut self,
        id: &ExtensionId,
        context: ContextId,
        requests: Result<Vec<Request>, RuntimeError>,
        role: Role,
    ) -> bool {
        let requests = match requests {
            Ok(requests) => requests,
            Err(error) => {
                self.system
                    .diagnose(id, Level::Error, "extension API", error.to_string());
                return false;
            }
        };
        let work = !requests.is_empty();
        for request in requests {
            match request {
                Request::Call {
                    call_id,
                    method,
                    args,
                } => {
                    if let Some(result) = self.call(id, context, role, call_id, &method, &args) {
                        self.respond(context, call_id, result);
                    }
                }
                Request::AddListener {
                    event,
                    listener,
                    filter,
                    extra,
                } => {
                    let outcome = (|| {
                        if role == Role::Content {
                            return Err("webRequest is not available in content scripts".to_owned());
                        }
                        let event = Event::from_name(&event).ok_or("unknown event")?;
                        let filter =
                            RequestFilter::from_json(&filter).map_err(|e| e.to_string())?;
                        let grant = &self.system.get(id).ok_or("not installed")?.grant;
                        let extra: Vec<&str> = extra.iter().map(String::as_str).collect();
                        let grant = grant.clone();
                        self.system
                            .web_request
                            .add_listener(id, &grant, event, filter, &extra)
                            .map_err(|e| e.to_string())
                    })();
                    match outcome {
                        Ok(registered) => {
                            self.listeners.insert((id.clone(), listener), registered);
                        }
                        Err(error) => self.system.diagnose(id, Level::Error, "webRequest", error),
                    }
                }
                Request::RemoveListener { listener } => {
                    if let Some(registered) = self.listeners.remove(&(id.clone(), listener)) {
                        self.system.web_request.remove_listener(registered);
                    }
                }
                Request::Reply { reply_id, payload } => self.reply(reply_id, payload),
                Request::PortPost { port, payload } => {
                    if let Err(error) = self.system.router.post(context, PortId(port), &payload) {
                        self.system
                            .diagnose(id, Level::Warning, "port", error.to_string());
                    }
                }
                Request::PortDisconnect { port } => {
                    let _ = self.system.router.disconnect(context, PortId(port));
                }
            }
        }
        let responses = std::mem::take(&mut self.pending_responses);
        for (to, message) in responses {
            self.deliver_response(to, message);
        }
        work
    }

    fn reply(&mut self, reply_id: u64, payload: Option<String>) {
        let Some(route) = self.routes.get_mut(&reply_id) else {
            return;
        };
        match payload {
            Some(payload) => {
                let route = *route;
                self.routes.remove(&reply_id);
                let value = Json::parse(&payload).unwrap_or(Json::Null);
                self.respond(route.to, route.call_id, Ok(value));
            }
            None => {
                route.waiting = route.waiting.saturating_sub(1);
                if route.waiting == 0 {
                    let route = *route;
                    self.routes.remove(&reply_id);
                    self.respond(route.to, route.call_id, Ok(Json::Null));
                }
            }
        }
        let responses = std::mem::take(&mut self.pending_responses);
        for (to, message) in responses {
            self.deliver_response(to, message);
        }
    }

    fn deliver_response(&mut self, to: ContextId, message: Json) {
        self.outgoing.push_back((to, message));
    }

    /// Deliver responses queued for contexts that need a page (content
    /// worlds): they go out on the next [`Self::pump`] with pages.
    fn flush_outgoing(&mut self, pages: &mut dyn Pages) {
        let outgoing: Vec<(ContextId, Json)> = self.outgoing.drain(..).collect();
        for (to, message) in outgoing {
            let needs_page = self.worlds.iter().any(|world| world.context == to);
            if needs_page
                && !self.worlds.iter().any(|world| {
                    world.context == to && pages.page(world.tab, world.frame).is_some()
                })
            {
                self.outgoing.push_back((to, message));
                continue;
            }
            self.deliver(to, &message, pages);
        }
    }

    fn send(
        &mut self,
        context: ContextId,
        target: &Target,
        payload: &str,
        call_id: u64,
    ) -> Option<Result<Json, String>> {
        match self.system.router.send(context, target, payload) {
            Ok(receivers) => {
                self.next_reply += 1;
                let reply = self.next_reply;
                for receiver in &receivers {
                    self.reply_queues
                        .entry(*receiver)
                        .or_default()
                        .push_back(reply);
                }
                self.routes.insert(
                    reply,
                    ReplyRoute {
                        to: context,
                        call_id,
                        waiting: receivers.len(),
                    },
                );
                None
            }
            Err(error) => Some(Err(error.to_string())),
        }
    }

    #[allow(
        clippy::too_many_lines,
        reason = "one dispatch table for the API surface keeps the permission checks in one place"
    )]
    fn call(
        &mut self,
        id: &ExtensionId,
        context: ContextId,
        role: Role,
        call_id: u64,
        method: &str,
        args: &[Json],
    ) -> Option<Result<Json, String>> {
        let private = self
            .system
            .router
            .sender(context)
            .is_some_and(|sender| sender.private);
        let arg = |index: usize| args.get(index).cloned().unwrap_or(Json::Null);
        let background_only = |role: Role| -> Result<(), String> {
            if role == Role::Content {
                Err(format!("{method} is not available in content scripts"))
            } else {
                Ok(())
            }
        };
        Some(match method {
            "storage.local.get" => {
                let Some(area) = self.system.storage_mut(id, private) else {
                    return Some(Err("the storage permission is required".to_owned()));
                };
                let mut out = Vec::new();
                match arg(0) {
                    Json::Null => {
                        for (key, value) in area.items() {
                            out.push((key.to_owned(), Json::parse(value).unwrap_or(Json::Null)));
                        }
                    }
                    Json::String(key) => {
                        if let Some(value) = area.get(&key) {
                            out.push((key, Json::parse(value).unwrap_or(Json::Null)));
                        }
                    }
                    Json::Array(keys) => {
                        for key in keys.iter().filter_map(Json::as_str) {
                            if let Some(value) = area.get(key) {
                                out.push((
                                    key.to_owned(),
                                    Json::parse(value).unwrap_or(Json::Null),
                                ));
                            }
                        }
                    }
                    Json::Object(defaults) => {
                        for (key, default) in defaults {
                            let value = area
                                .get(&key)
                                .and_then(|value| Json::parse(value).ok())
                                .unwrap_or(default);
                            out.push((key, value));
                        }
                    }
                    _ => return Some(Err("invalid keys".to_owned())),
                }
                Ok(Json::Object(out))
            }
            "storage.local.set" => {
                let Json::Object(items) = arg(0) else {
                    return Some(Err("items must be an object".to_owned()));
                };
                let entries: Vec<(String, String)> =
                    items.into_iter().map(|(k, v)| (k, v.to_json())).collect();
                let Some(area) = self.system.storage_mut(id, private) else {
                    return Some(Err("the storage permission is required".to_owned()));
                };
                match area.set(&entries) {
                    Ok(changes) => {
                        self.storage_changed(id, changes);
                        Ok(Json::Null)
                    }
                    Err(error) => Err(error.to_string()),
                }
            }
            "storage.local.remove" | "storage.local.clear" => {
                let Some(area) = self.system.storage_mut(id, private) else {
                    return Some(Err("the storage permission is required".to_owned()));
                };
                let changes = if method.ends_with("clear") {
                    area.clear()
                } else {
                    let keys: Vec<String> = match arg(0) {
                        Json::String(key) => vec![key],
                        Json::Array(keys) => keys
                            .iter()
                            .filter_map(Json::as_str)
                            .map(str::to_owned)
                            .collect(),
                        _ => Vec::new(),
                    };
                    area.remove(&keys)
                };
                self.storage_changed(id, changes);
                Ok(Json::Null)
            }
            "storage.local.getBytesInUse" => match self.system.storage_mut(id, private) {
                Some(area) => Ok(Json::Number(area.bytes_in_use() as f64)),
                None => Err("the storage permission is required".to_owned()),
            },
            "runtime.getManifest" => Ok(self
                .system
                .get(id)
                .and_then(|installed| installed.package.text("manifest.json"))
                .and_then(|text| Json::parse(text.trim_start_matches('\u{feff}')).ok())
                .unwrap_or(Json::Null)),
            "runtime.sendMessage" => {
                let target = match arg(0) {
                    Json::String(other) => match ExtensionId::parse(&other) {
                        Some(other) => Target::Extension(other),
                        None => return Some(Err(MessageError::NoReceiver.to_string())),
                    },
                    _ => Target::Runtime,
                };
                let payload = arg(1).as_str().unwrap_or("null").to_owned();
                return self.send(context, &target, &payload, call_id);
            }
            "tabs.sendMessage" => {
                if let Err(error) = background_only(role) {
                    return Some(Err(error));
                }
                let Some(tab) = arg(0).as_u64() else {
                    return Some(Err("invalid tab ID".to_owned()));
                };
                let target = Target::Tab {
                    tab,
                    frame: arg(1).as_u64(),
                    document_epoch: None,
                };
                let payload = arg(2).as_str().unwrap_or("null").to_owned();
                return self.send(context, &target, &payload, call_id);
            }
            "connect" => {
                let spec = arg(0);
                let target = if let Some(tab) = spec.get("tab").and_then(Json::as_u64) {
                    if let Err(error) = background_only(role) {
                        return Some(Err(error));
                    }
                    Target::Tab {
                        tab,
                        frame: spec.get("frame").and_then(Json::as_u64),
                        document_epoch: None,
                    }
                } else if let Some(other) = spec
                    .get("extension")
                    .and_then(Json::as_str)
                    .and_then(ExtensionId::parse)
                {
                    Target::Extension(other)
                } else {
                    Target::Runtime
                };
                let name = arg(1).as_str().unwrap_or("").to_owned();
                self.system
                    .router
                    .connect(context, &target, &name)
                    .map(|port| Json::Number(port.0 as f64))
                    .map_err(|error| error.to_string())
            }
            "tabs.query" => {
                if let Err(error) = background_only(role) {
                    return Some(Err(error));
                }
                let tabs_permission = self
                    .system
                    .get(id)
                    .is_some_and(|installed| installed.grant.has(ApiPermission::Tabs));
                let mut tabs: Vec<u64> = self
                    .worlds
                    .iter()
                    .filter(|world| world.frame == 0)
                    .map(|world| world.tab)
                    .collect();
                tabs.sort_unstable();
                tabs.dedup();
                Ok(Json::Array(
                    tabs.into_iter()
                        .map(|tab| {
                            let mut members = vec![("id".to_owned(), Json::Number(tab as f64))];
                            if tabs_permission {
                                if let Some(url) = self
                                    .worlds
                                    .iter()
                                    .find(|world| world.tab == tab && world.frame == 0)
                                    .and_then(|world| self.system.router.sender(world.context))
                                    .map(|sender| sender.url.serialize())
                                {
                                    members.push(("url".to_owned(), Json::string(url)));
                                }
                            }
                            Json::Object(members)
                        })
                        .collect(),
                ))
            }
            "webRequest.handlerBehaviorChanged" => Ok(Json::Null),
            "permissions.contains"
            | "permissions.getAll"
            | "permissions.request"
            | "permissions.remove" => {
                if let Err(error) = background_only(role) {
                    return Some(Err(error));
                }
                let wanted = match permissions_arg(&arg(0)) {
                    Ok(set) => set,
                    Err(error) => return Some(Err(error)),
                };
                let Some(installed) = self.system.get(id) else {
                    return Some(Err("not installed".to_owned()));
                };
                match method {
                    "permissions.contains" => Ok(Json::Bool(
                        wanted.is_subset_of(installed.grant.permissions()),
                    )),
                    "permissions.getAll" => Ok(permissions_json(installed.grant.permissions())),
                    "permissions.request" => {
                        let gesture = self.gesture;
                        match self.system.request_permissions(id, &wanted, gesture) {
                            Ok(None) => Ok(Json::Bool(true)),
                            Ok(Some(prompt)) => {
                                let accepted = (self.prompt_handler)(&prompt);
                                if accepted {
                                    let _ = self.system.accept_prompt(&prompt);
                                }
                                Ok(Json::Bool(accepted))
                            }
                            Err(error) => Err(error.to_owned()),
                        }
                    }
                    _ => {
                        let required = &installed.package.manifest().permissions;
                        if wanted.apis().any(|api| required.has(api)) {
                            Err("You cannot remove required permissions".to_owned())
                        } else {
                            let effects = self.system.revoke(id, &wanted).unwrap_or_default();
                            self.apply(effects);
                            Ok(Json::Bool(true))
                        }
                    }
                }
            }
            "alarms.create" => {
                if let Err(error) = background_only(role) {
                    return Some(Err(error));
                }
                let (name, info) = match (arg(0), arg(1)) {
                    (Json::String(name), info) => (name, info),
                    (info, _) => (String::new(), info),
                };
                let delay = info
                    .get("delayInMinutes")
                    .and_then(Json::as_f64)
                    .map(|minutes| minutes * 60.0)
                    .or_else(|| info.get("when").and_then(Json::as_f64).map(|_| 0.0))
                    .unwrap_or(0.0)
                    .clamp(0.0, 1e9);
                if self.alarms.keys().filter(|(ext, _)| ext == id).count() >= 500 {
                    return Some(Err("too many alarms".to_owned()));
                }
                self.alarms.insert(
                    (id.clone(), name),
                    self.now + Duration::from_secs_f64(delay),
                );
                Ok(Json::Null)
            }
            "alarms.clear" => {
                let name = arg(0).as_str().unwrap_or("").to_owned();
                Ok(Json::Bool(
                    self.alarms.remove(&(id.clone(), name)).is_some(),
                ))
            }
            "runtime.openOptionsPage" => {
                self.options_requests.push(id.clone());
                Ok(Json::Null)
            }
            _ if method.starts_with("browserAction.") || method.starts_with("pageAction.") => {
                if let Err(error) = background_only(role) {
                    return Some(Err(error));
                }
                let operation = method.split('.').nth(1).unwrap_or("");
                let details = arg(0);
                let tab = details
                    .get("tabId")
                    .and_then(Json::as_u64)
                    .or_else(|| details.as_u64());
                let Some(action) = self
                    .system
                    .get_mut(id)
                    .and_then(|installed| installed.action.as_mut())
                else {
                    return Some(Err("the extension has no action".to_owned()));
                };
                let text = |key: &str| details.get(key).and_then(Json::as_str).map(str::to_owned);
                let mut change = ActionState::default();
                match operation {
                    "setTitle" => change.title = text("title"),
                    "setBadgeText" => change.badge_text = text("text"),
                    "setPopup" => change.popup = text("popup"),
                    "setBadgeBackgroundColor" => {
                        change.badge_color = details.get("color").and_then(color);
                    }
                    "enable" => change.enabled = Some(true),
                    "disable" => change.enabled = Some(false),
                    "getTitle" => {
                        return Some(Ok(Json::string(
                            action.effective(tab.unwrap_or(0)).title.unwrap_or_default(),
                        )));
                    }
                    "getBadgeText" => {
                        return Some(Ok(Json::string(
                            action
                                .effective(tab.unwrap_or(0))
                                .badge_text
                                .unwrap_or_default(),
                        )));
                    }
                    _ => return Some(Err(format!("unknown method {method}"))),
                }
                action.set(tab, change);
                Ok(Json::Null)
            }
            _ => Err(format!("unknown method {method}")),
        })
    }

    fn storage_changed(&mut self, id: &ExtensionId, changes: Vec<crate::storage::Change>) {
        if changes.is_empty() {
            return;
        }
        let object = Json::Object(
            changes
                .into_iter()
                .map(|change| {
                    let mut members = Vec::new();
                    if let Some(old) = change.old_value {
                        members.push((
                            "oldValue".to_owned(),
                            Json::parse(&old).unwrap_or(Json::Null),
                        ));
                    }
                    if let Some(new) = change.new_value {
                        members.push((
                            "newValue".to_owned(),
                            Json::parse(&new).unwrap_or(Json::Null),
                        ));
                    }
                    (change.key, Json::Object(members))
                })
                .collect(),
        );
        let message = Json::object([
            ("type", Json::string("event")),
            ("name", Json::string("storage.onChanged")),
            ("args", Json::Array(vec![object, Json::string("local")])),
        ]);
        let contexts: Vec<ContextId> = self
            .system
            .router
            .contexts_of(id)
            .map(|(context, _)| context)
            .collect();
        for context in contexts {
            self.outgoing.push_back((context, message.clone()));
        }
    }

    /// Run the blocking and observing listeners of `event` for a request
    /// and merge their answers (see [`crate::web_request`]).
    pub fn web_request(&mut self, event: Event, details: &RequestDetails) -> Decision {
        let Self {
            system,
            backgrounds,
            listeners,
            ..
        } = self;
        let reverse: BTreeMap<ListenerId, u64> = listeners
            .iter()
            .map(|((_, js), registered)| (*registered, *js))
            .collect();
        let mut failures = Vec::new();
        let mut call = |listener: &crate::web_request::Listener, json: &Json| {
            let Some(background) = backgrounds.get_mut(&listener.extension) else {
                return Err(CallbackError::Failed);
            };
            let Some(js) = reverse.get(&listener.id) else {
                return Err(CallbackError::Failed);
            };
            let Ok(agent) = background.document.devtools_agent() else {
                return Err(CallbackError::Failed);
            };
            let message = Json::object([
                ("type", Json::string("webRequest")),
                ("listener", Json::Number(*js as f64)),
                ("details", json.clone()),
            ]);
            match background.bridge.dispatch(agent, &message) {
                Ok(text) => Json::parse(&text).map_err(|_| CallbackError::Failed),
                Err(RuntimeError::Cancelled) => {
                    failures.push((
                        listener.extension.clone(),
                        "listener ran out of time".to_owned(),
                    ));
                    Err(CallbackError::Timeout)
                }
                Err(error) => {
                    failures.push((listener.extension.clone(), error.to_string()));
                    Err(CallbackError::Failed)
                }
            }
        };
        let mut observed: Vec<(ExtensionId, u64, Json)> = Vec::new();
        let mut notify = |listener: &crate::web_request::Listener, json: &Json| {
            if let Some(js) = reverse.get(&listener.id) {
                observed.push((listener.extension.clone(), *js, json.clone()));
            }
        };
        let decision =
            system
                .web_request
                .dispatch(event, details, &*system, &mut call, &mut notify);
        for (id, js, json) in observed {
            if let Some(background) = self.backgrounds.get_mut(&id) {
                if let Ok(agent) = background.document.devtools_agent() {
                    let message = Json::object([
                        ("type", Json::string("webRequest")),
                        ("listener", Json::Number(js as f64)),
                        ("details", json),
                    ]);
                    let _ = background.bridge.dispatch(agent, &message);
                }
            }
        }
        for (id, failure) in failures {
            self.system
                .diagnose(&id, Level::Error, "webRequest", failure);
        }
        for note in &decision.notes {
            if let Some((id, _)) = note.split_once(':') {
                if let Some(id) = ExtensionId::parse(id) {
                    self.system
                        .diagnose(&id, Level::Warning, "webRequest", note.clone());
                }
            }
        }
        self.pump(&mut NoPages);
        decision
    }

    /// The body and type of an extension's packaged resource (a redirect
    /// target), if it is web accessible.
    pub fn resource(&self, id: &ExtensionId, path: &str) -> Option<(String, Vec<u8>)> {
        use crate::web_request::GrantLookup;
        if !self.system.web_accessible(id, path) {
            return None;
        }
        let body = self.system.get(id)?.package.file(path)?.to_vec();
        Some((content_type(path).to_owned(), body))
    }

    /// Set whether the next API calls run inside a user gesture (the
    /// embedder sets it around trusted input delivery).
    pub fn set_user_gesture(&mut self, gesture: bool) {
        self.gesture = gesture;
    }

    /// Set the trusted UI's answer to runtime permission prompts.
    pub fn set_prompt_handler(&mut self, handler: Box<dyn FnMut(&PermissionPrompt) -> bool>) {
        self.prompt_handler = handler;
    }

    /// Deliver pending responses, including those for content worlds.
    pub fn flush(&mut self, pages: &mut dyn Pages) {
        self.flush_outgoing(pages);
        self.pump(pages);
        self.flush_outgoing(pages);
    }
}

fn color(value: &Json) -> Option<[u8; 4]> {
    match value {
        Json::Array(items) if items.len() == 4 => {
            let mut out = [0; 4];
            for (slot, item) in out.iter_mut().zip(items) {
                *slot = u8::try_from(item.as_u64()?).ok()?;
            }
            Some(out)
        }
        Json::String(text) => {
            let hex = text.strip_prefix('#')?;
            let bytes = rustic_net::crypto::parse_hex::<3>(hex)?;
            Some([bytes[0], bytes[1], bytes[2], 255])
        }
        _ => None,
    }
}

fn permissions_arg(value: &Json) -> Result<PermissionSet, String> {
    let mut set = PermissionSet::default();
    for key in ["permissions", "origins"] {
        if let Some(list) = value.get(key).and_then(Json::as_array) {
            for entry in list.iter().filter_map(Json::as_str) {
                set.insert_entry(entry).map_err(|error| error.to_string())?;
            }
        }
    }
    Ok(set)
}

fn permissions_json(set: &PermissionSet) -> Json {
    Json::object([
        (
            "permissions",
            Json::Array(set.apis().map(|api| Json::string(api.name())).collect()),
        ),
        (
            "origins",
            Json::Array(
                set.hosts()
                    .iter()
                    .map(|pattern| Json::string(pattern.as_str()))
                    .collect(),
            ),
        ),
    ])
}

/// The `Content-Type` of a packaged resource, by extension.
pub fn content_type(path: &str) -> &'static str {
    let extension = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match extension.as_str() {
        "js" | "mjs" => "text/javascript",
        "css" => "text/css",
        "html" | "htm" => "text/html",
        "json" => "application/json",
        "txt" => "text/plain",
        "png" => "image/png",
        "gif" => "image/gif",
        "jpg" | "jpeg" => "image/jpeg",
        "svg" => "image/svg+xml",
        "webp" => "image/webp",
        "mp3" => "audio/mpeg",
        "mp4" => "video/mp4",
        "woff2" => "font/woff2",
        _ => "application/octet-stream",
    }
}

/// The `src` of each `<script src="…">` in a background page, in order.
fn script_sources(markup: &str) -> Vec<String> {
    let lower = markup.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(start) = lower[at..].find("<script") {
        let tag_start = at + start;
        let Some(end) = lower[tag_start..].find('>') else {
            break;
        };
        let tag = &markup[tag_start..tag_start + end];
        let tag_lower = &lower[tag_start..tag_start + end];
        if let Some(src) = tag_lower.find("src=") {
            let value = &tag[src + 4..];
            let quote = value.chars().next().unwrap_or(' ');
            let path = if quote == '"' || quote == '\'' {
                value[1..].split(quote).next().unwrap_or("")
            } else {
                value
                    .split(|c: char| c.is_whitespace() || c == '>')
                    .next()
                    .unwrap_or("")
            };
            let path = path.trim_start_matches("./").trim_start_matches('/');
            if !path.is_empty() && !path.contains("://") {
                out.push(path.to_owned());
            }
        }
        at = tag_start + end;
    }
    out
}

/// Apply all matching [`ContentScriptBundle`]s for `run_at` into `document`,
/// reusing or creating one isolated world per extension in `worlds`.
/// Returns how many scripts executed.
pub fn apply_content_scripts<C: rustic_base::Clock>(
    document: &mut ScriptedDocument<C>,
    worlds: &mut BTreeMap<ExtensionId, (IsolatedWorld, ApiBridge)>,
    bundles: &[ContentScriptBundle],
    run_at: RunAt,
) -> Result<usize, HostError> {
    let mut ran = 0usize;
    for bundle in bundles {
        if bundle.run_at != run_at {
            continue;
        }
        let entry = match worlds.entry(bundle.extension.clone()) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => {
                let mut world = document
                    .create_isolated_world(WORLD_HEAP_BYTES)
                    .map_err(|_| HostError::NoDocument)?;
                let bridge = document
                    .run_in_world(&mut world, |agent| {
                        install_api(
                            agent,
                            Role::Content,
                            bundle.extension.as_str(),
                            &bundle.extension.origin(),
                        )
                    })
                    .map_err(|_| HostError::NoDocument)?
                    .map_err(HostError::Runtime)?;
                entry.insert((world, bridge))
            }
        };
        let (world, bridge) = entry;
        for css in &bundle.css {
            let inject = format!(
                "(function(){{const s=document.createElement('style');\
                 s.setAttribute('data-rustic-extension',{});\
                 s.textContent={};\
                 (document.head||document.documentElement).appendChild(s);}})()",
                Json::string(bundle.extension.as_str()).to_json(),
                Json::string(css.as_str()).to_json()
            );
            let result = document
                .run_in_world(world, |agent| bridge.run_script(agent, &inject))
                .map_err(|_| HostError::NoDocument)?;
            if let Err(error) = result {
                return Err(HostError::Runtime(error));
            }
        }
        for js in &bundle.js {
            let result = document
                .run_in_world(world, |agent| bridge.run_script(agent, js))
                .map_err(|_| HostError::NoDocument)?;
            match result {
                Ok(()) => ran += 1,
                Err(error) => return Err(HostError::Runtime(error)),
            }
        }
    }
    Ok(ran)
}
