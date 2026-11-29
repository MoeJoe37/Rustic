//! The browser's extension state: installed packages, grants, lifecycle,
//! messaging, storage, request listeners, actions and diagnostics
//! (EXT-05, EXT-07, EXT-09). No script runs here; [`crate::host`] runs the
//! contexts and calls into this policy core.

use std::collections::BTreeMap;
use std::time::Duration;

use rustic_url::Url;

use crate::background::{Action as LifecycleAction, Lifecycle};
use crate::manifest::Incognito;
use crate::messaging::{ContextKind, MessageRouter, Sender};
use crate::package::{ExtensionId, Package};
use crate::permissions::{ApiPermission, Grant, PermissionSet};
use crate::storage::{DEFAULT_QUOTA_BYTES, StorageArea, UNLIMITED_QUOTA_BYTES};
use crate::ui::{ActionModel, Diagnostic, Diagnostics, Level, PermissionPrompt, PromptKind};
use crate::updates::{RevocationList, UpdateError, UpdateOutcome, UpdateRecord, check_update};
use crate::web_request::{GrantLookup, WebRequestHub};

/// An installed extension.
#[derive(Debug)]
pub struct Installed {
    /// The verified package.
    pub package: Package,
    /// The live grant.
    pub grant: Grant,
    /// Whether it is enabled.
    pub enabled: bool,
    /// Install sequence number (higher is newer).
    pub order: u64,
    /// The background lifecycle, if it has a background page.
    pub lifecycle: Option<Lifecycle>,
    /// The toolbar action.
    pub action: Option<ActionModel>,
    /// `storage.local` for normal sessions.
    pub storage: StorageArea,
    /// `storage.local` for private sessions (split mode; spanning shares).
    pub private_storage: StorageArea,
    /// An update waiting for the user's approval.
    pub staged_update: Option<Package>,
}

/// Why an operation on an extension failed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SystemError {
    /// No such extension.
    Unknown,
    /// It is already installed (use an update).
    AlreadyInstalled,
    /// It is revoked by the browser.
    Revoked,
    /// No prompt is waiting for it.
    NoPrompt,
    /// The update was refused.
    Update(UpdateError),
}

impl std::fmt::Display for SystemError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unknown => formatter.write_str("no such extension"),
            Self::AlreadyInstalled => formatter.write_str("the extension is already installed"),
            Self::Revoked => formatter.write_str("the extension is revoked"),
            Self::NoPrompt => formatter.write_str("no permission prompt is waiting"),
            Self::Update(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for SystemError {}

/// What the host must do after a system change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Load the extension's background page.
    StartBackground(ExtensionId),
    /// Tear the background page down.
    StopBackground(ExtensionId),
    /// Deliver queued events to the background page.
    Deliver(ExtensionId, Vec<String>),
    /// Remove the extension's content-script worlds (all, or those whose
    /// host access was revoked).
    RemoveWorlds(ExtensionId),
}

/// The extension system of one browser profile.
#[derive(Debug, Default)]
pub struct ExtensionSystem {
    installed: BTreeMap<ExtensionId, Installed>,
    pending_installs: BTreeMap<ExtensionId, (Package, PermissionPrompt)>,
    /// The message router.
    pub router: MessageRouter,
    /// Request listeners.
    pub web_request: WebRequestHub,
    /// Developer diagnostics.
    pub diagnostics: Diagnostics,
    /// The browser's revocation list.
    pub revocations: RevocationList,
    next_order: u64,
}

impl GrantLookup for ExtensionSystem {
    fn grant(&self, extension: &ExtensionId) -> Option<&Grant> {
        self.installed
            .get(extension)
            .filter(|installed| installed.enabled)
            .map(|installed| &installed.grant)
    }

    fn install_order(&self, extension: &ExtensionId) -> u64 {
        self.installed
            .get(extension)
            .map_or(0, |installed| installed.order)
    }

    fn web_accessible(&self, extension: &ExtensionId, path: &str) -> bool {
        self.installed.get(extension).is_some_and(|installed| {
            installed.package.manifest().is_web_accessible(path)
                && installed.package.file(path).is_some()
        })
    }
}

fn effects(id: &ExtensionId, action: LifecycleAction) -> Vec<Effect> {
    match action {
        LifecycleAction::None => Vec::new(),
        LifecycleAction::Start => vec![Effect::StartBackground(id.clone())],
        LifecycleAction::Unload | LifecycleAction::Fail => {
            vec![Effect::StopBackground(id.clone())]
        }
        LifecycleAction::Deliver(events) => vec![Effect::Deliver(id.clone(), events)],
    }
}

impl ExtensionSystem {
    /// A system with nothing installed.
    pub fn new() -> Self {
        Self::default()
    }

    /// Start installing `package`: returns the trusted prompt the user must
    /// accept with [`Self::approve_install`].
    pub fn request_install(&mut self, package: Package) -> Result<PermissionPrompt, SystemError> {
        let id = package.id().clone();
        if self.installed.contains_key(&id) {
            return Err(SystemError::AlreadyInstalled);
        }
        if self.revocations.is_revoked(&id, package.manifest().version) {
            return Err(SystemError::Revoked);
        }
        let prompt = PermissionPrompt::new(
            PromptKind::Install,
            id.clone(),
            &package.manifest().name,
            package.manifest().permissions.clone(),
        );
        self.pending_installs.insert(id, (package, prompt.clone()));
        Ok(prompt)
    }

    /// The user accepted the install prompt: the extension is installed,
    /// enabled, and its required permissions granted.
    pub fn approve_install(
        &mut self,
        id: &ExtensionId,
        now: Duration,
    ) -> Result<Vec<Effect>, SystemError> {
        let (package, _) = self
            .pending_installs
            .remove(id)
            .ok_or(SystemError::NoPrompt)?;
        self.next_order += 1;
        let manifest = package.manifest();
        let grant = Grant::new(manifest.permissions.clone());
        let quota = if grant.has(ApiPermission::UnlimitedStorage) {
            UNLIMITED_QUOTA_BYTES
        } else {
            DEFAULT_QUOTA_BYTES
        };
        for warning in &manifest.warnings {
            self.diagnostics.push(Diagnostic {
                extension: id.clone(),
                level: Level::Warning,
                context: "manifest".to_owned(),
                message: warning.clone(),
            });
        }
        let installed = Installed {
            lifecycle: manifest
                .background
                .as_ref()
                .map(|background| Lifecycle::new(background.persistent())),
            action: manifest.action.as_ref().map(ActionModel::new),
            storage: StorageArea::new(quota),
            private_storage: StorageArea::ephemeral(quota),
            grant,
            enabled: false,
            order: self.next_order,
            staged_update: None,
            package,
        };
        self.installed.insert(id.clone(), installed);
        self.enable(id, now)
    }

    /// The user declined the install prompt.
    pub fn decline_install(&mut self, id: &ExtensionId) -> bool {
        self.pending_installs.remove(id).is_some()
    }

    /// An installed extension.
    pub fn get(&self, id: &ExtensionId) -> Option<&Installed> {
        self.installed.get(id)
    }

    /// An installed extension, mutably.
    pub fn get_mut(&mut self, id: &ExtensionId) -> Option<&mut Installed> {
        self.installed.get_mut(id)
    }

    /// Every installed extension, oldest first.
    pub fn installed(&self) -> impl Iterator<Item = &Installed> {
        let mut all: Vec<&Installed> = self.installed.values().collect();
        all.sort_by_key(|installed| installed.order);
        all.into_iter()
    }

    /// Enable an extension.
    pub fn enable(&mut self, id: &ExtensionId, now: Duration) -> Result<Vec<Effect>, SystemError> {
        let installed = self.installed.get_mut(id).ok_or(SystemError::Unknown)?;
        if self
            .revocations
            .is_revoked(id, installed.package.manifest().version)
        {
            return Err(SystemError::Revoked);
        }
        installed.enabled = true;
        Ok(installed
            .lifecycle
            .as_mut()
            .map(|lifecycle| effects(id, lifecycle.enable(now)))
            .unwrap_or_default())
    }

    /// Disable an extension: its contexts close, listeners go, worlds are
    /// removed; revocation is effective for every later check.
    pub fn disable(&mut self, id: &ExtensionId) -> Result<Vec<Effect>, SystemError> {
        let installed = self.installed.get_mut(id).ok_or(SystemError::Unknown)?;
        installed.enabled = false;
        let mut out = installed
            .lifecycle
            .as_mut()
            .map(|lifecycle| effects(id, lifecycle.disable()))
            .unwrap_or_default();
        self.router.unregister_extension(id);
        self.web_request.remove_extension(id);
        out.push(Effect::RemoveWorlds(id.clone()));
        Ok(out)
    }

    /// Uninstall: disable, then forget the package and its storage.
    pub fn uninstall(&mut self, id: &ExtensionId) -> Result<Vec<Effect>, SystemError> {
        let effects = self.disable(id)?;
        self.installed.remove(id);
        self.diagnostics.clear(id);
        Ok(effects)
    }

    /// Apply the browser's revocation list: revoked extensions are disabled.
    pub fn apply_revocations(&mut self) -> Vec<Effect> {
        let revoked: Vec<ExtensionId> = self
            .installed
            .iter()
            .filter(|(id, installed)| {
                installed.enabled
                    && self
                        .revocations
                        .is_revoked(id, installed.package.manifest().version)
            })
            .map(|(id, _)| id.clone())
            .collect();
        let mut out = Vec::new();
        for id in revoked {
            out.extend(self.disable(&id).unwrap_or_default());
            self.diagnostics.push(Diagnostic {
                extension: id,
                level: Level::Error,
                context: "browser".to_owned(),
                message: "disabled: this version is revoked".to_owned(),
            });
        }
        out
    }

    /// Revoke some of an extension's permissions (the user's choice in the
    /// extension manager, or `permissions.remove`). Listeners whose
    /// permission is gone are removed, and content worlds are rebuilt
    /// against the narrower grant.
    pub fn revoke(
        &mut self,
        id: &ExtensionId,
        permissions: &PermissionSet,
    ) -> Result<Vec<Effect>, SystemError> {
        let installed = self.installed.get_mut(id).ok_or(SystemError::Unknown)?;
        installed.grant.revoke(permissions);
        let grant = installed.grant.clone();
        if !grant.has(ApiPermission::WebRequest) {
            self.web_request.remove_extension(id);
        } else if !grant.has(ApiPermission::WebRequestBlocking) {
            let blocking: Vec<_> = self
                .web_request
                .listeners()
                .iter()
                .filter(|listener| listener.extension == *id && listener.blocking)
                .map(|listener| listener.id)
                .collect();
            for listener in blocking {
                self.web_request.remove_listener(listener);
            }
        }
        if !grant.has(ApiPermission::UnlimitedStorage) {
            installed.storage.set_quota(DEFAULT_QUOTA_BYTES);
            installed.private_storage.set_quota(DEFAULT_QUOTA_BYTES);
        }
        // Content contexts on pages the extension may no longer access close.
        let closing: Vec<_> = self
            .router
            .contexts_of(id)
            .filter(|(_, sender)| {
                matches!(sender.kind, ContextKind::ContentScript { tab, .. }
                    if !grant.allows_url(&sender.url, Some(tab)))
            })
            .map(|(context, _)| context)
            .collect();
        for context in closing {
            self.router.unregister(context);
        }
        Ok(vec![Effect::RemoveWorlds(id.clone())])
    }

    /// `permissions.request`: a trusted prompt for optional permissions.
    /// Only optional permissions the manifest declared can be requested, and
    /// only from a user gesture.
    pub fn request_permissions(
        &mut self,
        id: &ExtensionId,
        wanted: &PermissionSet,
        user_gesture: bool,
    ) -> Result<Option<PermissionPrompt>, &'static str> {
        let installed = self.installed.get(id).ok_or("no such extension")?;
        if !user_gesture {
            return Err("This function must be called during a user gesture");
        }
        let manifest = installed.package.manifest();
        let mut declared = manifest.optional_permissions.clone();
        declared.extend(&manifest.permissions);
        if !wanted.is_subset_of(&declared) {
            return Err("Only permissions specified in the manifest may be requested");
        }
        let added = wanted.added_since(installed.grant.permissions());
        if added.is_empty() {
            return Ok(None);
        }
        Ok(Some(PermissionPrompt::new(
            PromptKind::Runtime,
            id.clone(),
            &manifest.name,
            added,
        )))
    }

    /// The user accepted a runtime or update prompt.
    pub fn accept_prompt(&mut self, prompt: &PermissionPrompt) -> Result<(), SystemError> {
        let installed = self
            .installed
            .get_mut(&prompt.extension)
            .ok_or(SystemError::Unknown)?;
        match prompt.kind {
            PromptKind::Install => return Err(SystemError::NoPrompt),
            PromptKind::Runtime => installed.grant.widen(&prompt.permissions),
            PromptKind::Update => {
                let staged = installed
                    .staged_update
                    .take()
                    .ok_or(SystemError::NoPrompt)?;
                installed.grant.widen(&prompt.permissions);
                installed.package = staged;
            }
        }
        if installed.grant.has(ApiPermission::UnlimitedStorage) {
            installed.storage.set_quota(UNLIMITED_QUOTA_BYTES);
            installed.private_storage.set_quota(UNLIMITED_QUOTA_BYTES);
        }
        Ok(())
    }

    /// Offer an update: verified against the installed key, version and
    /// record digest. Returns a prompt when it asks for new permissions
    /// (the old version keeps running until the user accepts).
    pub fn offer_update(
        &mut self,
        id: &ExtensionId,
        record_json: &str,
        signature: &[u8],
        package: Package,
    ) -> Result<Option<PermissionPrompt>, SystemError> {
        let installed = self.installed.get_mut(id).ok_or(SystemError::Unknown)?;
        let record = UpdateRecord::verify(record_json, signature, installed.package.public_key())
            .map_err(SystemError::Update)?;
        match check_update(
            &installed.package,
            installed.grant.permissions(),
            &record,
            package,
            &self.revocations,
        )
        .map_err(SystemError::Update)?
        {
            UpdateOutcome::Apply(package) => {
                installed.package = *package;
                installed.staged_update = None;
                Ok(None)
            }
            UpdateOutcome::NeedsApproval { package, added } => {
                let prompt = PermissionPrompt::new(
                    PromptKind::Update,
                    id.clone(),
                    &package.manifest().name,
                    added,
                );
                installed.staged_update = Some(*package);
                Ok(Some(prompt))
            }
        }
    }

    /// Allow or disallow an extension in private sessions.
    pub fn set_private_allowed(
        &mut self,
        id: &ExtensionId,
        allowed: bool,
    ) -> Result<(), SystemError> {
        let installed = self.installed.get_mut(id).ok_or(SystemError::Unknown)?;
        let allowed = allowed && installed.package.manifest().incognito != Incognito::NotAllowed;
        installed.grant.set_private_allowed(allowed);
        Ok(())
    }

    /// The content scripts that run in a frame at `url`: enabled extensions
    /// whose grant covers the URL (and private sessions, when allowed).
    pub fn content_scripts_for(
        &self,
        url: &Url,
        tab: u64,
        top_frame: bool,
        private: bool,
    ) -> Vec<(ExtensionId, usize)> {
        let mut out = Vec::new();
        for installed in self.installed() {
            if !installed.enabled
                || private && !installed.grant.private_allowed()
                || !installed.grant.allows_url(url, Some(tab))
            {
                continue;
            }
            for (index, script) in installed
                .package
                .manifest()
                .content_scripts
                .iter()
                .enumerate()
            {
                if script.applies_to(url, top_frame) {
                    out.push((installed.package.id().clone(), index));
                }
            }
        }
        out
    }

    /// Register a context with the router, attributed by the browser.
    pub fn register_context(
        &mut self,
        id: &ExtensionId,
        kind: ContextKind,
        url: Url,
        private: bool,
    ) -> Option<crate::messaging::ContextId> {
        let installed = self
            .installed
            .get(id)
            .filter(|installed| installed.enabled)?;
        if private && !installed.grant.private_allowed() {
            return None;
        }
        Some(self.router.register(Sender {
            extension: id.clone(),
            kind,
            url,
            private,
        }))
    }

    /// Deliver an event to an extension's background page through its
    /// lifecycle (starting an event page when needed).
    pub fn background_event(
        &mut self,
        id: &ExtensionId,
        event: String,
        now: Duration,
    ) -> Vec<Effect> {
        let Some(lifecycle) = self
            .installed
            .get_mut(id)
            .filter(|installed| installed.enabled)
            .and_then(|installed| installed.lifecycle.as_mut())
        else {
            return Vec::new();
        };
        effects(id, lifecycle.dispatch(event, now))
    }

    /// The host finished loading a background page.
    pub fn background_started(&mut self, id: &ExtensionId, now: Duration) -> Vec<Effect> {
        self.lifecycle_call(id, |lifecycle| lifecycle.started(now))
    }

    /// A background page crashed (or threw while loading).
    pub fn background_crashed(&mut self, id: &ExtensionId, now: Duration) -> Vec<Effect> {
        let out = self.lifecycle_call(id, |lifecycle| lifecycle.crashed(now));
        self.diagnostics.push(Diagnostic {
            extension: id.clone(),
            level: Level::Error,
            context: "background".to_owned(),
            message: "the background page crashed".to_owned(),
        });
        out
    }

    /// Periodic lifecycle checks for every extension.
    pub fn tick(&mut self, now: Duration) -> Vec<Effect> {
        let ids: Vec<ExtensionId> = self.installed.keys().cloned().collect();
        ids.iter()
            .flat_map(|id| self.lifecycle_call(id, |lifecycle| lifecycle.tick(now)))
            .collect()
    }

    /// The OS suspended (or resumed) the browser.
    pub fn os_suspend(&mut self, suspended: bool, now: Duration) -> Vec<Effect> {
        let ids: Vec<ExtensionId> = self.installed.keys().cloned().collect();
        ids.iter()
            .flat_map(|id| {
                self.lifecycle_call(id, |lifecycle| {
                    if suspended {
                        lifecycle.os_suspend()
                    } else {
                        lifecycle.os_resume(now)
                    }
                })
            })
            .collect()
    }

    fn lifecycle_call(
        &mut self,
        id: &ExtensionId,
        call: impl FnOnce(&mut Lifecycle) -> LifecycleAction,
    ) -> Vec<Effect> {
        self.installed
            .get_mut(id)
            .and_then(|installed| installed.lifecycle.as_mut())
            .map(|lifecycle| effects(id, call(lifecycle)))
            .unwrap_or_default()
    }

    /// The storage area a context of `id` uses.
    pub fn storage_mut(&mut self, id: &ExtensionId, private: bool) -> Option<&mut StorageArea> {
        let installed = self.installed.get_mut(id)?;
        if !installed.grant.has(ApiPermission::Storage) {
            return None;
        }
        let split = installed.package.manifest().incognito == Incognito::Split;
        Some(if private && split {
            &mut installed.private_storage
        } else {
            &mut installed.storage
        })
    }

    /// Record a diagnostic.
    pub fn diagnose(&mut self, id: &ExtensionId, level: Level, context: &str, message: String) {
        self.diagnostics.push(Diagnostic {
            extension: id.clone(),
            level,
            context: context.to_owned(),
            message,
        });
    }

    /// The developer view of every extension: one line each.
    pub fn developer_summary(&self) -> Vec<String> {
        self.installed()
            .map(|installed| {
                let id = installed.package.id();
                let manifest = installed.package.manifest();
                let errors = self
                    .diagnostics
                    .of(id)
                    .filter(|entry| entry.level == Level::Error)
                    .count();
                let listeners = self
                    .web_request
                    .listeners()
                    .iter()
                    .filter(|listener| listener.extension == *id)
                    .count();
                format!(
                    "{id} {} {} {} background={} listeners={listeners} errors={errors}",
                    manifest.name,
                    manifest.version,
                    if installed.enabled {
                        "enabled"
                    } else {
                        "disabled"
                    },
                    installed
                        .lifecycle
                        .as_ref()
                        .map_or("none".to_owned(), |lifecycle| format!(
                            "{:?}",
                            lifecycle.state()
                        )),
                )
            })
            .collect()
    }
}
