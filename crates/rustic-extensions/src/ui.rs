//! Browser and page actions, trusted permission prompts and developer
//! diagnostics (EXT-05, EXT-08).
//!
//! Everything here is browser state rendered by trusted browser UI: an
//! extension asks for a title or badge through the API, but the prompt
//! text, the extension's name in it and the decision come from the
//! browser, so a page or extension cannot draw or answer a prompt.

use std::collections::{BTreeMap, VecDeque};

use crate::manifest::{Action, ActionKind};
use crate::package::ExtensionId;
use crate::permissions::PermissionSet;

/// Longest badge text shown.
pub const MAX_BADGE_CHARS: usize = 4;
/// Most diagnostics kept per browser.
pub const MAX_DIAGNOSTICS: usize = 1000;

/// One tab's (or the default) action state.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ActionState {
    /// Tooltip.
    pub title: Option<String>,
    /// Badge text (at most [`MAX_BADGE_CHARS`] characters).
    pub badge_text: Option<String>,
    /// Badge background as RGBA.
    pub badge_color: Option<[u8; 4]>,
    /// Popup page.
    pub popup: Option<String>,
    /// Whether the action is enabled (page actions start hidden).
    pub enabled: Option<bool>,
}

/// An extension's toolbar action.
#[derive(Clone, Debug)]
pub struct ActionModel {
    kind: ActionKind,
    default: ActionState,
    tabs: BTreeMap<u64, ActionState>,
}

impl ActionModel {
    /// The model for a manifest action.
    pub fn new(action: &Action) -> Self {
        Self {
            kind: action.kind,
            default: ActionState {
                title: action.default_title.clone(),
                badge_text: None,
                badge_color: None,
                popup: action.default_popup.clone(),
                enabled: Some(action.kind == ActionKind::Browser),
            },
            tabs: BTreeMap::new(),
        }
    }

    /// Change the default (`tab` `None`) or one tab's state; only the
    /// fields set in `change` are applied.
    pub fn set(&mut self, tab: Option<u64>, change: ActionState) {
        let target = match tab {
            Some(tab) => self.tabs.entry(tab).or_default(),
            None => &mut self.default,
        };
        if let Some(title) = change.title {
            target.title = Some(title.chars().take(256).collect());
        }
        if let Some(text) = change.badge_text {
            target.badge_text = Some(text.chars().take(MAX_BADGE_CHARS).collect());
        }
        if change.badge_color.is_some() {
            target.badge_color = change.badge_color;
        }
        if change.popup.is_some() {
            target.popup = change.popup;
        }
        if change.enabled.is_some() {
            target.enabled = change.enabled;
        }
    }

    /// What the toolbar shows for `tab`.
    pub fn effective(&self, tab: u64) -> ActionState {
        let mut state = self.default.clone();
        if let Some(over) = self.tabs.get(&tab) {
            if over.title.is_some() {
                state.title.clone_from(&over.title);
            }
            if over.badge_text.is_some() {
                state.badge_text.clone_from(&over.badge_text);
            }
            if over.badge_color.is_some() {
                state.badge_color = over.badge_color;
            }
            if over.popup.is_some() {
                state.popup.clone_from(&over.popup);
            }
            if over.enabled.is_some() {
                state.enabled = over.enabled;
            }
        }
        state
    }

    /// Whether the action is visible for `tab`.
    pub fn visible(&self, tab: u64) -> bool {
        self.kind == ActionKind::Browser || self.effective(tab).enabled == Some(true)
    }

    /// Tab `tab` closed or navigated: per-tab state ends.
    pub fn tab_gone(&mut self, tab: u64) {
        self.tabs.remove(&tab);
    }
}

/// Why a prompt is shown.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PromptKind {
    /// Installing.
    Install,
    /// An update asks for more.
    Update,
    /// `permissions.request` at run time (needs a user gesture).
    Runtime,
}

/// A trusted permission prompt.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PermissionPrompt {
    /// Why.
    pub kind: PromptKind,
    /// The extension.
    pub extension: ExtensionId,
    /// Its name, from the verified manifest.
    pub name: String,
    /// The warning lines.
    pub lines: Vec<String>,
    /// What accepting grants.
    pub permissions: PermissionSet,
}

impl PermissionPrompt {
    /// A prompt for `permissions`.
    pub fn new(
        kind: PromptKind,
        extension: ExtensionId,
        name: &str,
        permissions: PermissionSet,
    ) -> Self {
        Self {
            kind,
            extension,
            name: name.chars().take(75).collect(),
            lines: permissions.warnings(),
            permissions,
        }
    }

    /// The prompt as text, as the trusted UI renders it.
    pub fn render(&self) -> String {
        let verb = match self.kind {
            PromptKind::Install => "Add",
            PromptKind::Update => "Update",
            PromptKind::Runtime => "Allow",
        };
        let mut out = format!("{verb} \"{}\"?\n", self.name);
        if self.lines.is_empty() {
            out.push_str("It needs no special permissions.\n");
        } else {
            out.push_str("It can:\n");
            for line in &self.lines {
                out.push_str("  - ");
                out.push_str(line);
                out.push('\n');
            }
        }
        out
    }
}

/// How serious a diagnostic is.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Level {
    /// Informational.
    Info,
    /// A warning (an ignored manifest field, a conflicting redirect).
    Warning,
    /// An error (an uncaught exception, a refused call).
    Error,
}

/// One diagnostic for the extension manager's developer view.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Diagnostic {
    /// The extension.
    pub extension: ExtensionId,
    /// Severity.
    pub level: Level,
    /// The context (`background`, `content tab 3`, `webRequest`…).
    pub context: String,
    /// The message (no page content or credentials).
    pub message: String,
}

/// A bounded diagnostics log.
#[derive(Clone, Debug, Default)]
pub struct Diagnostics {
    entries: VecDeque<Diagnostic>,
    dropped: u64,
}

impl Diagnostics {
    /// Record a diagnostic; the oldest goes when full.
    pub fn push(&mut self, diagnostic: Diagnostic) {
        if self.entries.len() == MAX_DIAGNOSTICS {
            self.entries.pop_front();
            self.dropped += 1;
        }
        let mut diagnostic = diagnostic;
        diagnostic.message = redact_credentials(&diagnostic.message);
        self.entries.push_back(diagnostic);
    }

    /// An extension's diagnostics.
    pub fn of<'a>(&'a self, extension: &'a ExtensionId) -> impl Iterator<Item = &'a Diagnostic> {
        self.entries
            .iter()
            .filter(move |entry| entry.extension == *extension)
    }

    /// Every diagnostic.
    pub fn all(&self) -> impl Iterator<Item = &Diagnostic> {
        self.entries.iter()
    }

    /// How many were dropped.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// Clear an extension's diagnostics.
    pub fn clear(&mut self, extension: &ExtensionId) {
        self.entries.retain(|entry| entry.extension != *extension);
    }
}

/// Remove URL user information (`scheme://user:password@host`) from text,
/// so diagnostics and logs never keep credentials.
pub fn redact_credentials(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("://") {
        let (head, tail) = rest.split_at(at + 3);
        out.push_str(head);
        let end = tail
            .find(|c: char| c == '/' || c == '?' || c == '#' || c.is_whitespace())
            .unwrap_or(tail.len());
        let authority = &tail[..end];
        match authority.rfind('@') {
            Some(index) => out.push_str(&authority[index + 1..]),
            None => out.push_str(authority),
        }
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}
