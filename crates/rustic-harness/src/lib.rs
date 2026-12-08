//! The browser harness: the application model of the Rustic browser
//! (M13, [ADR 0095](../../../docs/adr/0095-browser-harness-crate.md),
//! [HARNESS.md](../../../docs/HARNESS.md)).
//!
//! The harness owns what a browser *is* apart from its engine: settings,
//! the visual design tokens its trusted UI is drawn with, the commands a
//! user can give and the keys bound to them, and how text typed into the
//! address field becomes a navigation or a search. It holds no pixels,
//! opens no windows, parses no documents and runs no page code.
//!
//! The crate depends on `std` alone. Engine crates, `rustic-shell` and
//! `rustic-cli` may depend on it; it never depends on them. The broker in
//! `rustic-cli` translates platform input into harness [`keymap::Chord`]s,
//! asks the harness what they mean, and carries out the resulting
//! navigations with the engine. Persistence is bytes in and bytes out
//! ([`settings::Settings::to_text`]); the caller writes them through
//! `rustic-storage`.
//!
//! Modules:
//! - [`bookmarks`]: the bookmark tree and the Netscape bookmark file
//!   format other browsers import and export.
//! - [`downloads`]: the download list and which file types are
//!   dangerous.
//! - [`history`]: browsing history, frecency, address suggestions with
//!   inline completion, clearing.
//! - [`i18n`]: interface languages: message tables, CLDR plural
//!   categories and text direction.
//! - [`icons`]: the strip's vector icons, their accessible names and
//!   right-to-left mirroring.
//! - [`tokens`]: color roles, themes, spacing and sizing, with the WCAG
//!   contrast arithmetic that checks every theme.
//! - [`settings`]: the typed settings schema, validation, policy locks and
//!   the versioned text format.
//! - [`keymap`]: browser commands, key chords, per-platform default
//!   bindings, user overrides and the chords a page may never take.
//! - [`omnibox`]: classification of address-field input into a URL, a
//!   search, an internal page or nothing.
//! - [`permissions`]: site permission decisions, prompts, embargo,
//!   auto-revocation and their text form.
//! - [`session`]: each tab's history, load state, zoom and find query,
//!   and the one-line fields the strip edits.

pub mod app_icon;
pub mod autofill;
pub mod bookmarks;
pub mod context_menu;
pub mod crash_reports;
pub mod downloads;
pub mod file_dialogs;
pub mod first_run;
pub mod history;
pub mod i18n;
pub mod icons;
pub mod keymap;
pub mod media;
pub mod memory_budget;
pub mod notifications;
pub mod omnibox;
pub mod os_theme;
pub mod passwords;
pub mod permissions;
pub mod profiles;
pub mod scrolling;
pub mod session;
pub mod settings;
pub mod spellcheck;
pub mod tab_strip;
pub mod tokens;
pub mod ui_quality;
pub mod ui_shell;
pub mod ui_tabs_and_modes;
pub mod ui_theme;
pub mod ui_workspace_views;
pub mod windows;

/// The operating-system family whose conventions the harness follows.
///
/// It is a value, not a `cfg`, so every platform's keymap and tokens are
/// tested on every host.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum Platform {
    /// Windows.
    Windows,
    /// macOS.
    MacOs,
    /// Linux and the BSDs.
    Linux,
}

impl Platform {
    /// The platform this build runs on (Linux conventions for any Unix
    /// that is not macOS).
    pub const fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(target_os = "windows") {
            Self::Windows
        } else {
            Self::Linux
        }
    }

    /// Every platform, for tests and the settings page.
    pub const ALL: [Self; 3] = [Self::Windows, Self::MacOs, Self::Linux];
}
