//! The browser shell's model (UI-01): tabs, each with its session history,
//! load state, zoom, scroll position and find query; the address field and
//! find field being edited; and the keyboard shortcuts and strip clicks
//! that drive them. It holds no pixels and starts no processes: the
//! window's content ([`crate::view`]) renders what it asks for and reports
//! back. Everything here is the browser's own state, kept apart from any
//! document (UI-01: "keep chrome separate from DOM").

use std::path::{Path, PathBuf};

use rustic_shell::{Ime, Input, Key, Modifiers, Response, ScrollInput};

use crate::chrome::{self, AddressView, FindView, Region, Strip, TabView};
use crate::settings_page::{self, PageState};
use rustic_harness::bookmarks::Bookmarks;
use rustic_harness::downloads::{Downloads, Outcome};
use rustic_harness::history::{Completion, History as Visits};
use rustic_harness::omnibox::{InternalPage, Interpretation};
use rustic_harness::settings::Settings;
use rustic_harness::tokens::{self, Theme};

#[cfg(test)]
pub use rustic_harness::session::MAX_HISTORY;
use rustic_harness::session::{
    ClosedTabs, Composition, EditKey, History, SavedSession, SavedTab, SiteZoom, Zoom,
};
pub use rustic_harness::session::{Find, LineEdit, Load, MAX_TABS};

/// What a tab shows.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Target {
    /// The empty page.
    Blank,
    /// A local file.
    File(PathBuf),
    /// A network URL (`http:` or `https:`), serialized.
    Url(String),
    /// A page the browser draws itself (`rustic://settings`).
    Internal(InternalPage),
    /// The source text of a page (`view-source:`).
    Source(Box<Target>),
    /// A page in reader mode (`reader:`).
    Reader(Box<Target>),
}

impl Target {
    /// What the user typed into the address field, as a target. Absolute
    /// `http(s):` and `file:` URLs, existing local paths (relative to
    /// `base`), `about:blank`, and bare host names (which get `https://`).
    /// There is no search: anything else is an error the field shows.
    pub fn from_entry(text: &str, base: &Path) -> Result<Self, String> {
        let text = text.trim();
        if text.is_empty() || text.eq_ignore_ascii_case("about:blank") {
            return Ok(Self::Blank);
        }
        for (prefix, reader) in [("view-source:", false), ("reader:", true)] {
            if text.len() > prefix.len() && text[..prefix.len()].eq_ignore_ascii_case(prefix) {
                let inner = Self::from_entry(&text[prefix.len()..], base)?;
                if !matches!(inner, Self::File(_) | Self::Url(_)) {
                    return Err(format!("{prefix} needs a web page or a file"));
                }
                let inner = Box::new(inner);
                return Ok(if reader {
                    Self::Reader(inner)
                } else {
                    Self::Source(inner)
                });
            }
        }
        if text.len() >= 7 && text[..7].eq_ignore_ascii_case("rustic:") {
            let search = rustic_harness::omnibox::engine("duckduckgo");
            return match rustic_harness::omnibox::interpret(text, search) {
                Interpretation::Internal(InternalPage::NewTab, _) => Ok(Self::Blank),
                Interpretation::Internal(
                    page @ (InternalPage::Settings
                    | InternalPage::History
                    | InternalPage::Bookmarks
                    | InternalPage::Downloads
                    | InternalPage::Shields
                    | InternalPage::Extensions),
                    _,
                ) => Ok(Self::Internal(page)),
                Interpretation::Internal(page, _) => {
                    Err(format!("{} is not available yet", page.url()))
                }
                Interpretation::Refused(why) => Err(why.to_owned()),
                _ => Err(format!("\"{}\" is not a browser page", fit_label(text))),
            };
        }
        if let Ok(url) = rustic_url::Url::parse(text, None) {
            match url.scheme() {
                "http" | "https" => return Ok(Self::Url(url.serialize())),
                "file" => {
                    return Ok(Self::File(PathBuf::from(url.pathname())));
                }
                // A Windows drive path parses as a one-letter scheme.
                scheme if scheme.len() > 1 => {
                    return Err(format!("{scheme}: addresses cannot be opened here"));
                }
                _ => {}
            }
        }
        let path = base.join(text);
        if path.is_file() {
            return Ok(Self::File(path));
        }
        let host = text.split(['/', '?', '#']).next().unwrap_or_default();
        if !text.contains(char::is_whitespace)
            && host.contains('.')
            && !host.starts_with('.')
            && !host.ends_with('.')
        {
            if let Ok(url) = rustic_url::Url::parse(&format!("https://{text}"), None) {
                return Ok(Self::Url(url.serialize()));
            }
        }
        Err(format!(
            "\"{}\" is not an address or a file (there is no search)",
            text.chars().take(80).collect::<String>()
        ))
    }

    /// How the tab and the edited address show it.
    pub fn label(&self) -> String {
        match self {
            Self::Blank => "about:blank".to_owned(),
            Self::File(path) => path.to_string_lossy().into_owned(),
            Self::Url(url) => url.clone(),
            Self::Internal(page) => page.url(),
            Self::Source(inner) => format!("view-source:{}", inner.label()),
            Self::Reader(inner) => format!("reader:{}", inner.label()),
        }
    }

    /// Whether the browser draws this target itself (no renderer).
    pub fn is_browser_page(&self) -> bool {
        matches!(self, Self::Internal(_) | Self::Source(_) | Self::Reader(_))
    }
}

/// A target's label without its scheme or directories, for titles.
fn short_label(target: &Target) -> String {
    match target {
        Target::File(path) => path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned()),
        other => {
            let label = other.label();
            label.split_once("://").map_or(label.clone(), |(_, rest)| {
                rest.trim_end_matches('/').to_owned()
            })
        }
    }
}

/// At most 80 characters of `text`, for messages.
fn fit_label(text: &str) -> String {
    text.chars().take(80).collect()
}

/// Detect the host operating system's `(dark_mode, high_contrast)` preference
/// once per process so `"system"` theme follows Windows, macOS, and Linux.
fn detect_host_os_theme() -> (bool, bool) {
    static CACHED: std::sync::OnceLock<(bool, bool)> = std::sync::OnceLock::new();
    *CACHED.get_or_init(|| {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let dark = std::process::Command::new("reg.exe")
                .args([
                    "query",
                    r"HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
                    "/v",
                    "AppsUseLightTheme",
                ])
                .creation_flags(CREATE_NO_WINDOW)
                .stdin(std::process::Stdio::null())
                .output()
                .ok()
                .filter(|out| out.status.success())
                .map(|out| String::from_utf8_lossy(&out.stdout).to_ascii_lowercase())
                .is_some_and(|text| text.contains("0x0"));
            let pref = rustic_harness::os_theme::parse_windows_registry(
                if dark { 0 } else { 1 },
                None,
                false,
                false,
            );
            return (
                pref.appearance == rustic_harness::os_theme::OsThemeAppearance::Dark,
                pref.appearance == rustic_harness::os_theme::OsThemeAppearance::HighContrast,
            );
        }
        #[cfg(target_os = "macos")]
        {
            let style = std::process::Command::new("defaults")
                .args(["read", "-g", "AppleInterfaceStyle"])
                .stdin(std::process::Stdio::null())
                .output()
                .ok()
                .filter(|out| out.status.success())
                .map(|out| String::from_utf8_lossy(&out.stdout).into_owned());
            let pref = rustic_harness::os_theme::parse_macos_defaults(
                style.as_deref(),
                None,
                false,
                false,
            );
            return (
                pref.appearance == rustic_harness::os_theme::OsThemeAppearance::Dark,
                pref.appearance == rustic_harness::os_theme::OsThemeAppearance::HighContrast,
            );
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            let pref = rustic_harness::os_theme::detect_from_env();
            (
                pref.appearance == rustic_harness::os_theme::OsThemeAppearance::Dark,
                pref.appearance == rustic_harness::os_theme::OsThemeAppearance::HighContrast,
            )
        }
    })
}

/// One session history entry.
pub type Entry = rustic_harness::session::Entry<Target>;

/// One tab.
#[derive(Clone, Debug)]
pub struct Tab {
    /// Owning workspace, including for pinned tabs.
    pub workspace: usize,
    /// Its identity in this window (never reused).
    pub id: u64,
    history: History<Target>,
    /// Its load state.
    pub load: Load,
    /// Its zoom factor.
    pub zoom: f64,
    /// The committed URL the broker reported for the current entry (the
    /// address display's source; never a renderer's claim).
    pub committed: Option<rustic_url::Url>,
    /// Its find bar, when open.
    pub find: Option<Find>,
    /// Bumped by every navigation, reload and stop, so results of older
    /// loads are recognized and dropped.
    pub generation: u64,
    /// Whether the tab is pinned.
    pub pinned: bool,
    /// The tab's group.
    pub group: Option<String>,
    /// The structured error for the current failed load, when `load` is `Load::Failed`.
    pub last_error: Option<crate::error_pages::PageError>,
}

impl Tab {
    fn new(target: Target, id: u64) -> Self {
        Self {
            id,
            workspace: 0,
            history: History::new(target),
            load: Load::Idle,
            zoom: 1.0,
            committed: None,
            find: None,
            generation: 0,
            pinned: false,
            group: None,
            last_error: None,
        }
    }

    /// The tab as a session keeps it.
    fn saved(&self) -> SavedTab {
        SavedTab {
            workspace: self.workspace,
            selected: false,
            entries: self
                .history
                .entries()
                .iter()
                .map(|e| (e.target.label(), e.scroll))
                .collect(),
            index: self.history.index(),
            pinned: self.pinned,
            group: self.group.clone(),
        }
    }

    /// A tab from a session; entries that no longer open (a deleted
    /// file) are dropped, and a tab left without entries is not made.
    fn from_saved(saved: SavedTab, id: u64, base: &Path) -> Option<Self> {
        let current = saved.index;
        let mut index = 0;
        let mut targets = Vec::new();
        for (at, (label, scroll)) in saved.entries.into_iter().enumerate() {
            if let Ok(target) = Target::from_entry(&label, base) {
                if at <= current {
                    index = targets.len();
                }
                targets.push((target, scroll));
            }
        }
        let history = History::restore(targets, index)?;
        let mut tab = Self::new(Target::Blank, id);
        tab.history = history;
        if saved.workspace < crate::zen_shell::LIVE_WORKSPACES.len() {
            tab.workspace = saved.workspace;
        }
        tab.pinned = saved.pinned;
        tab.group = saved.group;
        tab.start_load();
        Some(tab)
    }

    /// The current entry.
    pub fn entry(&self) -> &Entry {
        self.history.current()
    }

    /// The current entry, mutably (the scroll position).
    pub fn entry_mut(&mut self) -> &mut Entry {
        self.history.current_mut()
    }

    /// Whether back leads anywhere.
    pub fn can_back(&self) -> bool {
        self.history.can_back()
    }

    /// Whether forward leads anywhere.
    pub fn can_forward(&self) -> bool {
        self.history.can_forward()
    }

    /// Whether the history still holds the entry `id`.
    pub fn has_entry(&self, id: u64) -> bool {
        self.history.has_entry(id)
    }

    /// The history, oldest first, and the current index.
    #[cfg(test)]
    pub fn history(&self) -> (&[Entry], usize) {
        (self.history.entries(), self.history.index())
    }

    fn start_load(&mut self) {
        self.generation += 1;
        self.committed = None;
        self.last_error = None;
        self.load = if self.entry().target == Target::Blank || self.entry().target.is_browser_page()
        {
            Load::Idle
        } else {
            Load::Loading
        };
        if let Some(find) = &mut self.find {
            find.reset();
        }
    }

    fn navigate(&mut self, target: Target) {
        self.history.push(target);
        self.start_load();
    }

    pub(crate) fn title(&self) -> String {
        match (&self.committed, &self.entry().target) {
            (Some(url), _) => {
                let address = chrome::address(url);
                if url.scheme() == "file" {
                    address
                        .detail
                        .rsplit('/')
                        .next()
                        .unwrap_or_default()
                        .to_owned()
                } else {
                    // The host is the title; its scheme adds nothing there.
                    address
                        .host
                        .split_once("://")
                        .map_or(address.host.clone(), |(_, host)| host.to_owned())
                }
            }
            (None, Target::File(path)) => path
                .file_name()
                .map_or_else(String::new, |n| n.to_string_lossy().into_owned()),
            (None, Target::Internal(InternalPage::Settings)) => "Settings".to_owned(),
            (None, Target::Internal(InternalPage::History)) => "History".to_owned(),
            (None, Target::Internal(InternalPage::Bookmarks)) => "Bookmarks".to_owned(),
            (None, Target::Internal(InternalPage::Downloads)) => "Downloads".to_owned(),
            (None, Target::Internal(InternalPage::Shields)) => "Shields".to_owned(),
            (None, Target::Internal(InternalPage::Extensions)) => "Extensions".to_owned(),
            (None, Target::Source(inner)) => format!("Source: {}", short_label(inner)),
            (None, Target::Reader(inner)) => format!("Reader: {}", short_label(inner)),
            (None, target) => target.label(),
        }
    }
}

/// The editing key a shell key is in a text field, if any.
fn edit_key(key: &Key) -> Option<EditKey> {
    Some(match key {
        Key::Backspace => EditKey::Backspace,
        Key::Delete => EditKey::Delete,
        Key::Left => EditKey::Left,
        Key::Right => EditKey::Right,
        Key::Home => EditKey::Home,
        Key::End => EditKey::End,
        _ => return None,
    })
}

/// Apply an editing key to `field`; returns whether it was one.
fn edit(field: &mut LineEdit, key: &Key) -> bool {
    match edit_key(key) {
        Some(key) => {
            field.key(key);
            true
        }
        None => false,
    }
}

/// Apply an input-method event to `field`.
fn compose(field: &mut LineEdit, ime: &Ime) {
    field.compose(match ime {
        Ime::Preedit(text, _) => Composition::Preedit(text),
        Ime::Commit(text) => Composition::Commit(text),
        Ime::Enabled | Ime::Disabled => Composition::Clear,
    });
}

/// Where keyboard input goes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Focus {
    /// The page (scrolling; page input once renderers are long-lived).
    Page,
    /// The address field.
    Address,
    /// The find field.
    Find,
}

/// A browser command, from a shortcut or a strip click.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    /// Open a tab with the empty page and edit its address.
    NewTab,
    /// Close a tab (the active one with `None`); the last one closes the
    /// window.
    CloseTab(Option<usize>),
    /// Switch to the next tab (wrapping).
    NextTab,
    /// Switch to the previous tab (wrapping).
    PreviousTab,
    /// Switch to this tab (the last one for 9, as in other browsers).
    SelectTab(usize),
    /// Go back in the active tab's history.
    Back,
    /// Go forward.
    Forward,
    /// Reload the active tab.
    Reload,
    /// Stop its load.
    Stop,
    /// Zoom in one step.
    ZoomIn,
    /// Zoom out one step.
    ZoomOut,
    /// Back to 100%.
    ZoomReset,
    /// Edit the address (everything selected).
    FocusAddress,
    /// Open or focus the find bar.
    Find,
    /// The next match.
    FindNext,
    /// The previous match.
    FindPrevious,
    /// Close the find bar.
    CloseFind,
    /// Open this target in the active tab.
    Navigate(Target),
    /// Close the download notice.
    CloseDownload,
    /// Bookmark the active page on the bar, or remove its bookmark.
    Bookmark,
    /// Reopen the most recently closed tab.
    ReopenClosedTab,
    /// Pin or unpin the active tab.
    PinTab,
    /// Search the open tabs by title and address.
    TabSearch,
    /// Open a browser page in a new tab (or switch to it if open).
    OpenPage(InternalPage),
    /// Open a private window (a new process with a private profile).
    NewPrivateWindow,
    /// Open the page's source in a new tab.
    ViewSource,
    /// Show the page in reader mode, or leave it.
    ReaderMode,
    /// Print the page to a PDF in the download folder.
    Print,
    /// Save the page's source in the download folder.
    SavePage,
    /// Enter or leave full screen.
    Fullscreen,
}

/// A page tool the window carries out (it needs the document options).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ToolRequest {
    /// Print this target to PDF.
    Print(Target),
    /// Save this target's source.
    Save(Target),
}

/// The browser shortcut for a key, if any: the harness keymap's default
/// bindings for this platform (HAR-02), limited to the commands this
/// window carries out. `mod` is Command on macOS and Control elsewhere.
pub fn shortcut(key: &Key, modifiers: Modifiers) -> Option<Command> {
    use rustic_harness::keymap::{self, Chord, Command as H, Keymap, Mods};
    static KEYMAP: std::sync::OnceLock<Keymap> = std::sync::OnceLock::new();
    let key = match key {
        Key::Enter => keymap::Key::Enter,
        Key::Escape => keymap::Key::Escape,
        Key::Backspace => keymap::Key::Backspace,
        Key::Delete => keymap::Key::Delete,
        Key::Tab => keymap::Key::Tab,
        Key::Left => keymap::Key::Left,
        Key::Right => keymap::Key::Right,
        Key::Up => keymap::Key::Up,
        Key::Down => keymap::Key::Down,
        Key::Home => keymap::Key::Home,
        Key::End => keymap::Key::End,
        Key::PageUp => keymap::Key::PageUp,
        Key::PageDown => keymap::Key::PageDown,
        Key::Space => keymap::Key::Space,
        Key::Function(n) => keymap::Key::F(*n),
        Key::Character(c) => keymap::Key::Char(c.to_ascii_lowercase()),
    };
    let mods = Mods {
        ctrl: modifiers.ctrl,
        alt: modifiers.alt,
        shift: modifiers.shift,
        meta: modifiers.meta,
    };
    let keymap = KEYMAP.get_or_init(|| Keymap::defaults(rustic_harness::Platform::current()));
    Some(match keymap.lookup(Chord::new(key, mods))? {
        H::NewTab => Command::NewTab,
        H::CloseTab => Command::CloseTab(None),
        H::NextTab => Command::NextTab,
        H::PreviousTab => Command::PreviousTab,
        H::SelectTab(n) => Command::SelectTab(usize::from(n)),
        H::Back => Command::Back,
        H::Forward => Command::Forward,
        H::Reload | H::HardReload => Command::Reload,
        H::FocusAddress => Command::FocusAddress,
        H::Find => Command::Find,
        H::FindNext => Command::FindNext,
        H::FindPrevious => Command::FindPrevious,
        H::ZoomIn => Command::ZoomIn,
        H::ZoomOut => Command::ZoomOut,
        H::ZoomReset => Command::ZoomReset,
        H::Bookmark => Command::Bookmark,
        H::ReopenClosedTab => Command::ReopenClosedTab,
        H::PinTab => Command::PinTab,
        H::TabSearch => Command::TabSearch,
        H::ShowBookmarks => Command::OpenPage(InternalPage::Bookmarks),
        H::ShowHistory => Command::OpenPage(InternalPage::History),
        H::ShowDownloads => Command::OpenPage(InternalPage::Downloads),
        H::OpenSettings => Command::OpenPage(InternalPage::Settings),
        H::NewPrivateWindow => Command::NewPrivateWindow,
        H::ViewSource => Command::ViewSource,
        H::ReaderMode => Command::ReaderMode,
        H::Print => Command::Print,
        H::SavePage => Command::SavePage,
        H::Fullscreen => Command::Fullscreen,
        _ => return None,
    })
}

/// What the window's content must do after the browser changed.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Effect {
    /// Repaint the window.
    pub redraw: bool,
    /// Close the window.
    pub close: bool,
}

/// One browser window.
#[derive(Debug)]
pub struct Browser {
    last_tab: [Option<u64>; crate::zen_shell::LIVE_WORKSPACES.len()],
    pub(crate) collapsed: bool,
    tabs: Vec<Tab>,
    active: usize,
    focus: Focus,
    address: LineEdit,
    /// Why the last address entry was refused, shown until the next edit.
    pub entry_error: Option<String>,
    /// The window's permission decisions and prompt (TD-173).
    pub permissions: chrome::Permissions,
    /// The download notice.
    pub download: Option<String>,
    /// The profile's label.
    pub profile: String,
    /// Where relative address entries resolve.
    base: PathBuf,
    next_id: u64,
    /// The browser's settings (HAR-04): defaults, the user's choices and
    /// administrator policy.
    pub settings: Settings,
    /// The settings page's search, field and message.
    page: PageState,
    /// Settings changed since the last save (the window saves them).
    pub settings_dirty: bool,
    /// Whether the site panel is open.
    site_panel: bool,
    /// The browsing history (HAR-06).
    pub history: Visits,
    /// History changed since the last save.
    pub history_dirty: bool,
    /// Suggestions and inline completion for the address being edited.
    completion: Completion,
    /// The highlighted suggestion.
    selected: Option<usize>,
    /// Tabs whose current navigation the user typed.
    typed: Vec<u64>,
    /// The bookmarks (HAR-07).
    pub bookmarks: Bookmarks,
    /// Bookmarks changed since the last save.
    pub bookmarks_dirty: bool,
    /// The bookmark manager's path field and message.
    bookmark_page: crate::bookmarks_page::PageState,
    /// The download list (HAR-08).
    pub downloads: Downloads,
    /// The download list changed since the last save.
    pub downloads_dirty: bool,
    /// Whether the downloads panel is open.
    downloads_panel: bool,
    /// Recently closed tabs (HAR-09).
    closed: ClosedTabs,
    /// Whether the address field searches the open tabs.
    tab_search: bool,
    /// The tabs matching the tab search, by index.
    tab_matches: Vec<usize>,
    /// Whether this window is private (nothing it does is kept).
    pub private: bool,
    /// A private window was asked for (the window opens it).
    pub open_private: bool,
    /// A print or save the window should carry out.
    pub tool_request: Option<ToolRequest>,
    /// Zoom remembered per site (HAR-10).
    pub site_zoom: SiteZoom,
    /// Site zooms changed since the last save.
    pub zoom_dirty: bool,
    /// The Shields state of the active page, from the window (HAR-11).
    pub shields_info: Option<chrome::ShieldsView>,
    /// Whether the Shields panel is open.
    shields_panel: bool,
    /// Turn Shields down (or up) for this host: the window applies it.
    pub shields_toggle: Option<String>,
    /// The Shields page's figures, from the window.
    pub shields_page: crate::tool_pages::ShieldsPage,
    /// A trusted site the Shields page removed: the window applies it.
    pub shields_untrust: Option<String>,
    /// The extension toolbar actions (name, badge), from the window.
    pub extension_actions: Vec<(String, Option<String>)>,
    /// Whether the extensions panel is open.
    extensions_panel: bool,
    /// An extension action was clicked: the window runs it.
    pub extension_click: Option<usize>,
    /// Whether the window is full screen.
    pub fullscreen: bool,
    /// When full screen began (the exit notice shows for four seconds).
    fullscreen_since: Option<std::time::Instant>,
    /// The user asked to make Rustic the default browser.
    pub make_default: bool,
}

impl Browser {
    /// A window with one tab showing `first`.
    pub fn new(first: Target, profile: String, base: PathBuf) -> Self {
        let mut tab = Tab::new(first, 0);
        tab.start_load();
        let focus = if tab.entry().target == Target::Blank {
            Focus::Address
        } else {
            Focus::Page
        };
        Self {
            last_tab: Default::default(),
            collapsed: false,
            tabs: vec![tab],
            active: 0,
            focus,
            address: LineEdit::default(),
            entry_error: None,
            permissions: chrome::Permissions::default(),
            download: None,
            profile,
            base,
            next_id: 1,
            settings: Settings::new(),
            page: PageState::default(),
            settings_dirty: false,
            site_panel: false,
            history: Visits::new(),
            history_dirty: false,
            completion: Completion::default(),
            selected: None,
            typed: Vec::new(),
            bookmarks: Bookmarks::new(),
            bookmarks_dirty: false,
            bookmark_page: crate::bookmarks_page::PageState::default(),
            downloads: Downloads::new(),
            downloads_dirty: false,
            downloads_panel: false,
            closed: ClosedTabs::default(),
            tab_search: false,
            tab_matches: Vec::new(),
            private: false,
            open_private: false,
            tool_request: None,
            site_zoom: SiteZoom::default(),
            zoom_dirty: false,
            shields_info: None,
            shields_panel: false,
            shields_toggle: None,
            shields_page: crate::tool_pages::ShieldsPage::default(),
            shields_untrust: None,
            extension_actions: Vec::new(),
            extensions_panel: false,
            extension_click: None,
            fullscreen: false,
            fullscreen_since: None,
            make_default: false,
        }
    }

    /// How long the full-screen exit notice stays.
    pub const FULLSCREEN_NOTICE: std::time::Duration = std::time::Duration::from_secs(4);

    /// Whether the full-screen exit notice is up.
    pub fn fullscreen_notice(&self) -> bool {
        self.fullscreen
            && self
                .fullscreen_since
                .is_some_and(|since| since.elapsed() < Self::FULLSCREEN_NOTICE)
    }

    /// Whether the strip is drawn at all (not after the full-screen
    /// notice).
    pub fn strip_shown(&self) -> bool {
        !self.fullscreen || self.fullscreen_notice()
    }

    /// The active page's host for Shields ("" without a web page).
    pub fn shields_host(&self) -> String {
        self.tab()
            .committed
            .as_ref()
            .filter(|url| matches!(url.scheme(), "http" | "https"))
            .and_then(|url| url.host().map(rustic_url::Host::serialize))
            .unwrap_or_default()
    }

    /// Close every panel hanging from the toolbar.
    fn close_panels(&mut self) {
        self.shields_panel = false;
        self.extensions_panel = false;
        self.downloads_panel = false;
        self.site_panel = false;
    }

    /// The page the tools work on: the active entry, or what a source or
    /// reader view shows.
    fn tool_target(&self) -> Option<Target> {
        match &self.tab().entry().target {
            target @ (Target::File(_) | Target::Url(_)) => Some(target.clone()),
            Target::Source(inner) | Target::Reader(inner) => Some((**inner).clone()),
            _ => None,
        }
    }

    /// The site a tab's zoom is remembered for: its committed origin
    /// (local files share one zoom).
    fn zoom_site(tab: &Tab) -> Option<String> {
        match (&tab.committed, &tab.entry().target) {
            (Some(url), _) if url.scheme() == "file" => Some("file:".to_owned()),
            (Some(url), _) => Some(url.origin().serialize()).filter(|o| o != "null"),
            (None, Target::File(_)) => Some("file:".to_owned()),
            _ => None,
        }
    }

    /// The window's tabs as a session keeps them.
    pub fn session(&self) -> SavedSession {
        SavedSession {
            collapsed: self.collapsed,
            tabs: self
                .tabs
                .iter()
                .map(|tab| {
                    let mut saved = tab.saved();
                    saved.selected = if tab.workspace == self.tab().workspace {
                        tab.id == self.tab().id
                    } else {
                        self.last_tab[tab.workspace] == Some(tab.id)
                    };
                    saved
                })
                .collect(),
            active: self.active,
        }
    }

    /// Restore a saved session's tabs in place of the current ones; with
    /// `keep_current`, the current active tab stays and is added after
    /// them as the active tab (a page named on the command line).
    pub fn restore(&mut self, session: SavedSession, keep_current: bool) {
        let mut tabs = Vec::new();
        let mut last_tab = [None; crate::zen_shell::LIVE_WORKSPACES.len()];
        for saved in session.tabs.into_iter().take(MAX_TABS) {
            let selected = saved.selected;
            if let Some(tab) = Tab::from_saved(saved, self.next_id, &self.base) {
                self.next_id += 1;
                if selected {
                    last_tab[tab.workspace] = Some(tab.id);
                }
                tabs.push(tab);
            }
        }
        if tabs.is_empty() {
            return;
        }
        let mut active = session.active.min(tabs.len() - 1);
        if keep_current && tabs.len() < MAX_TABS {
            let current = self.tabs.swap_remove(self.active);
            tabs.push(current);
            active = tabs.len() - 1;
        }
        self.collapsed = session.collapsed;
        self.last_tab = last_tab;
        self.tabs = tabs;
        self.active = active;
        self.order_pinned();
        self.after_switch();
    }

    /// Keep pinned tabs first, in their order, without changing which tab
    /// is active.
    fn order_pinned(&mut self) {
        let active = self.tabs[self.active].id;
        self.tabs.sort_by_key(|tab| !tab.pinned);
        self.active = self.tabs.iter().position(|t| t.id == active).unwrap_or(0);
    }

    /// The open tabs whose title or address holds every word of `query`.
    fn search_tabs(&self, query: &str) -> Vec<usize> {
        let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        self.tabs
            .iter()
            .enumerate()
            .filter(|(_, tab)| {
                let haystack =
                    format!("{} {}", tab.title(), tab.entry().target.label()).to_lowercase();
                words.iter().all(|w| haystack.contains(w.as_str()))
            })
            .map(|(index, _)| index)
            .take(Self::SUGGESTIONS)
            .collect()
    }

    /// A download from `url` ended: keep it in the list and open the
    /// panel so it is seen.
    pub fn record_download(&mut self, name: &str, url: &str, outcome: Outcome) {
        self.downloads
            .add(name, url, outcome, chrome::epoch_seconds());
        self.downloads_dirty = true;
        self.downloads_panel = true;
    }

    /// Whether the active tab shows the downloads page.
    fn on_downloads(&self) -> bool {
        self.tab().entry().target == Target::Internal(InternalPage::Downloads)
    }

    /// A click on the downloads page at page coordinates.
    fn downloads_click(&mut self, x: f64, y: f64, width: f64) -> Effect {
        use crate::downloads_page::{Hit, hit};
        let scroll = self.tab().entry().scroll.1;
        match hit(&self.downloads, width, x, y + scroll) {
            Some(Hit::ClearAll) => self.downloads.clear(),
            Some(Hit::Remove(index)) => {
                self.downloads.remove(index);
            }
            None => return Effect::default(),
        }
        self.downloads_dirty = true;
        Effect {
            redraw: true,
            close: false,
        }
    }

    /// The URL the star bookmarks: the committed address, or the file.
    fn bookmark_url(&self) -> Option<String> {
        match (&self.tab().committed, &self.tab().entry().target) {
            (Some(url), _) => Some(url.serialize_without_fragment()),
            (None, Target::File(path)) => {
                let text = path.to_string_lossy().replace('\\', "/");
                let slash = if text.starts_with('/') { "" } else { "/" };
                rustic_url::Url::parse(&format!("file://{slash}{text}"), None)
                    .ok()
                    .map(|url| url.serialize())
            }
            _ => None,
        }
    }

    /// Whether the active tab shows the bookmark manager.
    fn on_bookmarks(&self) -> bool {
        self.tab().entry().target == Target::Internal(InternalPage::Bookmarks)
    }

    /// Run the bookmark manager's import or export.
    fn bookmark_file(&mut self, import: bool) {
        let text = self.bookmark_page.path.text().trim().to_owned();
        if text.is_empty() {
            self.bookmark_page.message =
                Some(("Type the path of a bookmark file first.".to_owned(), true));
            return;
        }
        let path = self.base.join(text);
        let outcome = if import {
            let outcome = crate::bookmarks_page::import(&mut self.bookmarks, &path);
            self.bookmarks_dirty |= outcome.is_ok();
            outcome
        } else {
            crate::bookmarks_page::export(&self.bookmarks, &path)
        };
        self.bookmark_page.editing = false;
        self.bookmark_page.message = Some(match outcome {
            Ok(said) => (said, false),
            Err(said) => (said, true),
        });
    }

    /// A click on the bookmark manager at page coordinates.
    fn bookmarks_click(&mut self, x: f64, y: f64, width: f64) -> Effect {
        use crate::bookmarks_page::{Hit, hit};
        let scroll = self.tab().entry().scroll.1;
        let redraw = Effect {
            redraw: true,
            close: false,
        };
        let target = hit(&self.bookmarks, width, x, y + scroll);
        if target != Some(Hit::Path) {
            self.bookmark_page.editing = false;
        }
        match target {
            Some(Hit::Path) => {
                self.bookmark_page.editing = true;
                redraw
            }
            Some(Hit::Import) => {
                self.bookmark_file(true);
                redraw
            }
            Some(Hit::Export) => {
                self.bookmark_file(false);
                redraw
            }
            Some(Hit::Remove(id)) => {
                self.bookmarks_dirty |= self.bookmarks.remove(id);
                redraw
            }
            Some(Hit::Open(id)) => {
                let url = match self.bookmarks.get(id).map(|n| &n.kind) {
                    Some(rustic_harness::bookmarks::Kind::Link(url)) => url.clone(),
                    _ => return Effect::default(),
                };
                match Target::from_entry(&url, &self.base) {
                    Ok(target) => self.apply(Command::Navigate(target)),
                    Err(_) => Effect::default(),
                }
            }
            None => redraw,
        }
    }

    /// Most suggestions under the address field.
    const SUGGESTIONS: usize = 6;

    /// Tab `id`'s navigation `generation` committed `url`: show it, and
    /// keep the visit in the history (typed if the user typed it).
    pub fn commit(&mut self, id: u64, generation: u64, url: Option<rustic_url::Url>) {
        let typed = self.typed.contains(&id);
        let Some(index) = self.tabs.iter().position(|t| t.id == id) else {
            return;
        };
        if self.tabs[index].generation != generation {
            return;
        }
        self.tabs[index].committed = url;
        // The site's remembered zoom.
        if let Some(site) = Self::zoom_site(&self.tabs[index]) {
            self.tabs[index].zoom = self.site_zoom.get(&site);
        }
        let tab = &self.tabs[index];
        let Some(url) = tab.committed.clone() else {
            return;
        };
        let title = tab.title();
        self.typed.retain(|&t| t != id);
        let before = self.history.len();
        self.history.record(
            &url.serialize_without_fragment(),
            &title,
            typed,
            chrome::epoch_seconds(),
        );
        self.history_dirty |= self.history.len() != before || !self.history.is_empty();
    }

    /// Recompute the suggestions for the address text; `inline` asks for
    /// an inline completion (not after deleting, as other browsers do).
    fn refresh_completion(&mut self, inline: bool) {
        if self.tab_search {
            self.tab_matches = self.search_tabs(self.address.text());
            self.selected = (!self.tab_matches.is_empty()).then_some(0);
            return;
        }
        let text = self.address.text().to_owned();
        let view = self.address.view();
        let at_end = view.caret == text.chars().count() && !view.selected;
        self.completion =
            if text.trim().is_empty() || text.contains("://") && !text.starts_with("http") {
                Completion::default()
            } else {
                self.history
                    .complete(&text, chrome::epoch_seconds(), Self::SUGGESTIONS)
            };
        if !(inline && at_end) {
            self.completion.inline = None;
        }
        self.selected = None;
    }

    /// Forget the suggestions.
    fn close_suggestions(&mut self) {
        self.completion = Completion::default();
        self.selected = None;
        self.tab_search = false;
        self.tab_matches.clear();
    }

    /// How many suggestions hang from the address field.
    fn suggestion_count(&self) -> usize {
        if self.tab_search {
            self.tab_matches.len()
        } else {
            self.completion.suggestions.len()
        }
    }

    /// Switch to the tab-search result at `at`.
    fn pick_tab(&mut self, at: usize) -> Effect {
        let index = self.tab_matches.get(at).copied();
        self.close_suggestions();
        self.leave_address();
        if let Some(index) = index {
            self.switch(index);
        }
        Effect {
            redraw: true,
            close: false,
        }
    }

    /// The active page's origin for site permissions ("" without one).
    fn site_origin(&self) -> String {
        self.tab()
            .committed
            .as_ref()
            .map(|url| url.origin())
            .filter(|origin| !origin.is_opaque())
            .map(|origin| origin.serialize())
            .unwrap_or_default()
    }

    /// The site panel's contents, when open.
    fn site_view(&self) -> Option<chrome::SiteView> {
        self.site_panel.then(|| {
            let origin = self.site_origin();
            let entries = if origin.is_empty() {
                Vec::new()
            } else {
                self.permissions.store.site(&origin)
            };
            chrome::SiteView { origin, entries }
        })
    }

    /// The theme the strip and the browser's pages use: `RUSTIC_THEME`
    /// if set, else the `appearance.theme` setting (`system` is light
    /// until the OS appearance is read, TD-298).
    pub fn theme(&self) -> Theme {
        let setting = std::env::var("RUSTIC_THEME")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| self.settings.text("appearance.theme"))
            .unwrap_or_default();
        let (os_dark, os_high_contrast) = detect_host_os_theme();
        Theme::get(tokens::resolve(setting.trim(), os_dark, os_high_contrast))
    }

    /// The interface language: the `languages.interface` setting, or for
    /// `system` the environment's (`LC_ALL`, `LC_MESSAGES`, `LANG`).
    pub fn language(&self) -> rustic_harness::i18n::Language {
        let setting = self
            .settings
            .text("languages.interface")
            .unwrap_or_default();
        let tag = if setting.is_empty() || setting == "system" {
            ["LC_ALL", "LC_MESSAGES", "LANG"]
                .iter()
                .find_map(|name| std::env::var(name).ok().filter(|v| !v.is_empty()))
                .unwrap_or_default()
        } else {
            setting
        };
        rustic_harness::i18n::Language::from_tag(&tag)
    }

    /// The UI scale on top of the display's: `RUSTIC_UI_SCALE` if set,
    /// else the `appearance.ui_scale` setting (percent).
    pub fn ui_scale(&self) -> f64 {
        if std::env::var_os("RUSTIC_UI_SCALE").is_some() {
            return chrome::ui_scale();
        }
        let percent = self.settings.integer("appearance.ui_scale").unwrap_or(100);
        (percent as f64 / 100.0).clamp(0.5, 3.0)
    }

    /// Whether the active tab shows the settings page.
    fn on_settings(&self) -> bool {
        self.tab().entry().target == Target::Internal(InternalPage::Settings)
    }

    /// Whether the active tab shows the history page.
    fn on_history(&self) -> bool {
        self.tab().entry().target == Target::Internal(InternalPage::History)
    }

    /// The active browser page as a document `width` by `height` CSS
    /// pixels.
    pub fn internal_document(&self, width: f64, height: f64) -> String {
        let scroll = self.tab().entry().scroll.1;
        match &self.tab().entry().target {
            Target::Internal(InternalPage::Shields) => {
                return crate::tool_pages::shields_document(
                    &self.shields_page,
                    width,
                    height,
                    scroll,
                    &self.theme(),
                );
            }
            Target::Internal(InternalPage::Extensions) => {
                return crate::tool_pages::extensions_document(
                    &self.extension_actions,
                    width,
                    height,
                    &self.theme(),
                );
            }
            _ => {}
        }
        if self.on_downloads() {
            return crate::downloads_page::document(
                &self.downloads,
                width,
                height,
                scroll,
                &self.theme(),
            );
        }
        if self.on_bookmarks() {
            return crate::bookmarks_page::document(
                &self.bookmarks,
                &self.bookmark_page,
                width,
                height,
                scroll,
                &self.theme(),
            );
        }
        if self.on_history() {
            return crate::history_page::document(
                &self.history,
                width,
                height,
                scroll,
                chrome::epoch_seconds(),
                &self.theme(),
            );
        }
        settings_page::document(
            &self.settings,
            &self.page,
            width,
            height,
            scroll,
            &self.theme(),
        )
    }

    /// A click on the history page at page coordinates.
    fn history_click(&mut self, x: f64, y: f64, width: f64) -> Effect {
        use crate::history_page::{Hit, hit, url_at};
        let scroll = self.tab().entry().scroll.1;
        let redraw = Effect {
            redraw: true,
            close: false,
        };
        match hit(&self.history, width, x, y + scroll) {
            Some(Hit::ClearAll) => {
                self.history.clear(rustic_harness::history::Range::All);
                self.history_dirty = true;
                redraw
            }
            Some(Hit::Remove(index)) => {
                if let Some(url) = url_at(&self.history, index) {
                    self.history.remove(&url);
                    self.history_dirty = true;
                }
                redraw
            }
            Some(Hit::Open(index)) => {
                match url_at(&self.history, index).map(|url| Target::from_entry(&url, &self.base)) {
                    Some(Ok(target)) => self.apply(Command::Navigate(target)),
                    _ => Effect::default(),
                }
            }
            None => Effect::default(),
        }
    }

    /// A click on the settings page at page coordinates.
    fn settings_click(&mut self, x: f64, y: f64, width: f64) -> bool {
        let scroll = self.tab().entry().scroll.1;
        let Some(hit) = settings_page::hit(&self.settings, &self.page, width, x, y + scroll) else {
            let was = self.page.editing();
            self.page.cancel();
            return was;
        };
        if hit == settings_page::Hit::MakeDefault {
            self.make_default = true;
            return true;
        }
        if self.page.click(&mut self.settings, hit).is_some() {
            self.settings_dirty = true;
        }
        true
    }

    /// The active tab's index.
    #[cfg(test)]
    pub fn active(&self) -> usize {
        self.active
    }

    /// The active tab.
    pub fn tab(&self) -> &Tab {
        &self.tabs[self.active]
    }

    /// All open tabs in this browser window.
    pub fn tabs(&self) -> &[Tab] {
        &self.tabs
    }

    /// Index of the currently active tab.
    pub fn active_index(&self) -> usize {
        self.active
    }

    /// The active tab, mutably.
    pub fn tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active]
    }

    /// A tab by identity, mutably.
    pub fn tab_by_id(&mut self, id: u64) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|tab| tab.id == id)
    }

    /// The navigation in tab `id` turned out to be a download: say so in
    /// the download notice and, as other browsers do, keep the page that
    /// was shown before it (the entry for the download is dropped).
    pub fn download_finished(&mut self, id: u64, notice: String) {
        self.download = Some(notice.clone());
        let Some(tab) = self.tab_by_id(id) else {
            return;
        };
        if tab.history.drop_current() {
            tab.start_load();
        } else {
            tab.load = Load::Failed(notice);
        }
    }

    /// Where keyboard input goes.
    pub fn focus(&self) -> Focus {
        self.focus
    }

    fn focus_address(&mut self) {
        let shown = match (&self.tab().committed, &self.tab().entry().target) {
            (Some(url), _) => url.serialize_without_fragment(),
            (None, target) => match target {
                Target::Blank => String::new(),
                other => other.label(),
            },
        };
        self.address = LineEdit::selected(&shown);
        self.close_suggestions();
        self.focus = Focus::Address;
    }

    /// Apply a command.
    pub fn apply(&mut self, command: Command) -> Effect {
        let redraw = Effect {
            redraw: true,
            close: false,
        };
        match command {
            Command::NewTab => {
                if self.tabs.len() >= MAX_TABS {
                    return Effect::default();
                }
                self.open_in(Target::Blank, self.tab().workspace);
                self.focus_address();
            }
            Command::CloseTab(index) => {
                let index = index.unwrap_or(self.active);
                if index >= self.tabs.len() {
                    return Effect::default();
                }
                let closing = &self.tabs[index];
                if closing.entry().target != Target::Blank || closing.history.can_back() {
                    self.closed.push(closing.saved());
                }
                if self.tabs.len() == 1 {
                    return Effect {
                        redraw: false,
                        close: true,
                    };
                }
                let workspace = self.tab().workspace;
                self.tabs.remove(index);
                if self.active > index || self.active >= self.tabs.len() {
                    self.active = self.active.saturating_sub(1);
                }
                if self.tab().workspace != workspace {
                    if let Some(i) = self.tabs.iter().position(|t| t.workspace == workspace) {
                        self.active = i;
                    }
                }
                self.after_switch();
            }
            Command::NextTab | Command::PreviousTab => {
                let step = if command == Command::NextTab {
                    1
                } else {
                    self.tabs.len() - 1
                };
                let mut i = (self.active + step) % self.tabs.len();
                while self.tabs[i].workspace != self.tab().workspace {
                    i = (i + step) % self.tabs.len();
                }
                self.switch(i);
            }
            Command::SelectTab(index) => {
                let selected = if index >= 8 {
                    self.workspace_tabs().last()
                } else {
                    self.workspace_tabs().nth(index)
                };
                let Some((i, _)) = selected else {
                    return Effect::default();
                };
                self.switch(i);
            }
            Command::Back | Command::Forward => {
                let tab = self.tab_mut();
                let can = if command == Command::Back {
                    tab.can_back()
                } else {
                    tab.can_forward()
                };
                if !can {
                    return Effect::default();
                }
                if command == Command::Back {
                    tab.history.back();
                } else {
                    tab.history.forward();
                }
                tab.start_load();
                self.leave_address();
                self.permissions.navigated(std::time::Instant::now());
            }
            Command::Reload => {
                self.tab_mut().start_load();
                self.permissions.navigated(std::time::Instant::now());
            }
            Command::Stop => {
                let tab = self.tab_mut();
                if tab.load != Load::Loading {
                    return Effect::default();
                }
                tab.generation += 1;
                tab.load = Load::Stopped;
            }
            Command::ZoomIn | Command::ZoomOut | Command::ZoomReset => {
                let tab = self.tab_mut();
                let step = match command {
                    Command::ZoomIn => Zoom::In,
                    Command::ZoomOut => Zoom::Out,
                    _ => Zoom::Reset,
                };
                tab.zoom = rustic_harness::session::zoom(tab.zoom, step);
                let zoom = tab.zoom;
                if let Some(site) = Self::zoom_site(self.tab()) {
                    self.zoom_dirty |= self.site_zoom.set(&site, zoom);
                }
            }
            Command::FocusAddress => self.focus_address(),
            Command::Find => {
                let tab = self.tab_mut();
                match &mut tab.find {
                    Some(find) => find.field.select_all(),
                    None => tab.find = Some(Find::default()),
                }
                self.focus = Focus::Find;
            }
            Command::FindNext | Command::FindPrevious => {
                let Some(find) = &mut self.tab_mut().find else {
                    return self.apply(Command::Find);
                };
                if !find.step(command == Command::FindNext) {
                    return Effect::default();
                }
            }
            Command::CloseFind => {
                self.tab_mut().find = None;
                if self.focus == Focus::Find {
                    self.focus = Focus::Page;
                }
            }
            Command::Navigate(target) => {
                self.site_panel = false;
                self.tab_mut().navigate(target);
                self.leave_address();
                self.permissions.navigated(std::time::Instant::now());
            }
            Command::CloseDownload => self.download = None,
            Command::ReopenClosedTab => {
                if self.tabs.len() >= MAX_TABS {
                    return Effect::default();
                }
                let Some(saved) = self.closed.pop() else {
                    return Effect::default();
                };
                let Some(tab) = Tab::from_saved(saved, self.next_id, &self.base) else {
                    return Effect::default();
                };
                self.next_id += 1;
                self.tabs.push(tab);
                self.switch(self.tabs.len() - 1);
                self.order_pinned();
            }
            Command::PinTab => {
                let tab = self.tab_mut();
                tab.pinned = !tab.pinned;
                self.order_pinned();
            }
            Command::TabSearch => {
                self.focus_address();
                self.address = LineEdit::default();
                self.tab_search = true;
                self.tab_matches = self.search_tabs("");
            }
            Command::OpenPage(page) => {
                let target = Target::Internal(page);
                if let Some(index) = self.tabs.iter().position(|t| t.entry().target == target) {
                    self.switch(index);
                } else {
                    if self.tabs.len() >= MAX_TABS {
                        return Effect::default();
                    }
                    self.open_in(target, self.tab().workspace);
                }
            }
            Command::NewPrivateWindow => self.open_private = true,
            Command::Fullscreen => {
                self.fullscreen = !self.fullscreen;
                self.fullscreen_since = self.fullscreen.then(std::time::Instant::now);
                self.close_panels();
                self.leave_address();
            }
            Command::ViewSource => {
                let Some(target) = self.tool_target() else {
                    return Effect::default();
                };
                if self.tabs.len() >= MAX_TABS {
                    return Effect::default();
                }
                self.open_in(Target::Source(Box::new(target)), self.tab().workspace);
            }
            Command::ReaderMode => {
                let next = match &self.tab().entry().target {
                    Target::Reader(inner) => (**inner).clone(),
                    Target::File(_) | Target::Url(_) => {
                        Target::Reader(Box::new(self.tab().entry().target.clone()))
                    }
                    _ => return Effect::default(),
                };
                return self.apply(Command::Navigate(next));
            }
            Command::Print | Command::SavePage => {
                let Some(target) = self.tool_target() else {
                    return Effect::default();
                };
                self.tool_request = Some(if command == Command::Print {
                    ToolRequest::Print(target)
                } else {
                    ToolRequest::Save(target)
                });
            }
            Command::Bookmark => {
                let Some(url) = self.bookmark_url() else {
                    return Effect::default();
                };
                let title = self.tab().title();
                self.bookmarks.toggle(&url, &title, chrome::epoch_seconds());
                self.bookmarks_dirty = true;
            }
        }
        redraw
    }

    pub(crate) fn workspace_tabs(&self) -> impl Iterator<Item = (usize, &Tab)> {
        self.tabs
            .iter()
            .enumerate()
            .filter(|(_, t)| t.workspace == self.tab().workspace)
    }

    pub(crate) fn workspace_row(&self) -> usize {
        self.workspace_tabs()
            .position(|(index, _)| index == self.active)
            .unwrap_or(0)
    }

    /// Only shift peers in the same workspace and pin group.
    pub(crate) fn move_active(&mut self, row: usize) {
        let Some((target, tab)) = self.workspace_tabs().nth(row) else {
            return;
        };
        if tab.pinned != self.tab().pinned {
            return;
        }
        let from = self.active;
        let indices: Vec<_> = self
            .workspace_tabs()
            .map(|(i, _)| i)
            .filter(|&i| (target.min(from)..=target.max(from)).contains(&i))
            .collect();
        if target > from {
            for pair in indices.windows(2) {
                self.tabs.swap(pair[0], pair[1]);
            }
        } else {
            for pair in indices.windows(2).rev() {
                self.tabs.swap(pair[0], pair[1]);
            }
        }
        self.active = target;
        self.close_suggestions();
    }

    fn open_in(&mut self, target: Target, workspace: usize) {
        let mut tab = Tab::new(target, self.next_id);
        tab.workspace = workspace;
        self.tabs.push(tab);
        self.next_id += 1;
        self.switch(self.tabs.len() - 1);
    }

    pub(crate) fn select_workspace(&mut self, ws: usize) {
        if ws >= self.last_tab.len() || ws == self.tab().workspace {
            return;
        }
        let selected = self
            .tabs
            .iter()
            .position(|t| t.workspace == ws && Some(t.id) == self.last_tab[ws])
            .or_else(|| self.tabs.iter().position(|t| t.workspace == ws));
        if let Some(i) = selected {
            self.switch(i);
        } else if self.tabs.len() < MAX_TABS {
            self.open_in(Target::Blank, ws);
        }
    }

    pub(crate) fn select_id(&mut self, id: u64) {
        if let Some(i) = self.tabs.iter().position(|t| t.id == id) {
            self.switch(i);
        }
    }

    fn switch(&mut self, index: usize) {
        self.last_tab[self.tab().workspace] = Some(self.tab().id);
        if index != self.active {
            // The prompt belongs to the tab's document; switching away
            // dismisses it, so its answer cannot land on another page.
            self.permissions.navigated(std::time::Instant::now());
        }
        self.active = index;
        self.after_switch();
    }

    fn after_switch(&mut self) {
        self.site_panel = false;
        if self.tab().entry().target == Target::Blank && self.tab().load == Load::Idle {
            self.focus_address();
        } else {
            self.leave_address();
        }
    }

    fn leave_address(&mut self) {
        self.entry_error = None;
        self.close_suggestions();
        if self.focus == Focus::Address {
            self.focus = Focus::Page;
        }
    }

    /// One input from the window. Returns the shell's response and what
    /// to do.
    pub fn input(&mut self, input: &Input, strip_width: f64) -> (Response, Effect) {
        let handled = |effect: Effect| {
            (
                Response {
                    handled: true,
                    redraw: effect.redraw,
                    close: effect.close,
                },
                effect,
            )
        };
        match input {
            Input::Key(key, modifiers) => {
                if let Some(command) = shortcut(key, *modifiers) {
                    return handled(self.apply(command));
                }
                self.key(key, *modifiers)
            }
            Input::Text(text) => match self.focus {
                Focus::Address => {
                    self.address.insert(text);
                    self.entry_error = None;
                    self.refresh_completion(true);
                    handled(Effect {
                        redraw: true,
                        close: false,
                    })
                }
                Focus::Find => {
                    self.edit_find(|field| field.insert(text));
                    handled(Effect {
                        redraw: true,
                        close: false,
                    })
                }
                Focus::Page if self.on_bookmarks() && self.bookmark_page.editing => {
                    self.bookmark_page.path.insert(text);
                    handled(Effect {
                        redraw: true,
                        close: false,
                    })
                }
                Focus::Page if self.on_settings() && self.page.editing() => {
                    self.page.text(text);
                    handled(Effect {
                        redraw: true,
                        close: false,
                    })
                }
                Focus::Page => (Response::UNHANDLED, Effect::default()),
            },
            Input::Ime(ime) => match self.focus {
                Focus::Address => {
                    compose(&mut self.address, ime);
                    self.refresh_completion(matches!(ime, Ime::Commit(_)));
                    handled(Effect {
                        redraw: true,
                        close: false,
                    })
                }
                Focus::Find => {
                    let commits = matches!(ime, Ime::Commit(_));
                    if commits {
                        self.edit_find(|field| compose(field, ime));
                    } else if let Some(find) = &mut self.tab_mut().find {
                        compose(&mut find.field, ime);
                    }
                    handled(Effect {
                        redraw: true,
                        close: false,
                    })
                }
                Focus::Page => (Response::UNHANDLED, Effect::default()),
            },
            Input::ChromeClick(x, y) => {
                let region = self.with_strip(|strip| chrome::hit(strip, strip_width, *x, *y));
                match region {
                    Some(region) => handled(self.click(region)),
                    None => (Response::HANDLED, Effect::default()),
                }
            }
            Input::PageClick(x, y, _)
                if self.tab().entry().target == Target::Internal(InternalPage::Shields) =>
            {
                self.focus = Focus::Page;
                let scroll = self.tab().entry().scroll.1;
                let hit = crate::tool_pages::shields_hit(
                    &self.shields_page,
                    strip_width,
                    *x,
                    *y + scroll,
                );
                if let Some(host) = hit {
                    self.shields_untrust = Some(host);
                }
                handled(Effect {
                    redraw: true,
                    close: false,
                })
            }
            Input::PageClick(x, y, _) if self.on_downloads() => {
                self.focus = Focus::Page;
                self.entry_error = None;
                let effect = self.downloads_click(*x, *y, strip_width);
                handled(effect)
            }
            Input::PageClick(x, y, _) if self.on_bookmarks() => {
                self.focus = Focus::Page;
                self.entry_error = None;
                let effect = self.bookmarks_click(*x, *y, strip_width);
                handled(effect)
            }
            Input::PageClick(x, y, _) if self.on_history() => {
                self.focus = Focus::Page;
                self.entry_error = None;
                let effect = self.history_click(*x, *y, strip_width);
                handled(effect)
            }
            Input::PageClick(x, y, _) if self.on_settings() => {
                self.focus = Focus::Page;
                self.entry_error = None;
                let redraw = self.settings_click(*x, *y, strip_width);
                handled(Effect {
                    redraw,
                    close: false,
                })
            }
            Input::PageClick(x, y, _) if matches!(self.tab().load, Load::Failed(_)) => {
                self.focus = Focus::Page;
                self.entry_error = None;
                if crate::error_pages::error_page_hit(strip_width, *x, *y) {
                    handled(self.apply(Command::Reload))
                } else {
                    handled(Effect::default())
                }
            }
            Input::PageClick(..) => {
                // A click on the page takes focus from the fields.
                let was = self.focus;
                self.focus = Focus::Page;
                if was == Focus::Address {
                    self.entry_error = None;
                }
                (
                    Response {
                        handled: false,
                        redraw: was != Focus::Page,
                        close: false,
                    },
                    Effect {
                        redraw: was != Focus::Page,
                        close: false,
                    },
                )
            }
            Input::Scroll(_)
            | Input::PageMiddleClick(..)
            | Input::PageHover(..)
            | Input::SidebarDrop(..)
            | Input::SidebarScroll(..)
            | Input::SidebarMiddleClick(..)
            | Input::SidebarClick(..) => (Response::UNHANDLED, Effect::default()),
        }
    }

    fn edit_find(&mut self, change: impl FnOnce(&mut LineEdit)) {
        if let Some(find) = &mut self.tab_mut().find {
            find.edit(change);
        }
    }

    fn key(&mut self, key: &Key, modifiers: Modifiers) -> (Response, Effect) {
        let redraw = Effect {
            redraw: true,
            close: false,
        };
        let done = |effect: Effect| {
            (
                Response {
                    handled: true,
                    redraw: effect.redraw,
                    close: effect.close,
                },
                effect,
            )
        };
        match self.focus {
            Focus::Address => match key {
                Key::Down | Key::Up if self.suggestion_count() > 0 => {
                    let count = self.suggestion_count();
                    self.selected = Some(match (self.selected, key) {
                        (None, Key::Down) => 0,
                        (None, _) => count - 1,
                        (Some(at), Key::Down) => (at + 1) % count,
                        (Some(at), _) => (at + count - 1) % count,
                    });
                    done(redraw)
                }
                Key::Right | Key::End if self.completion.inline.is_some() => {
                    // Accept the inline completion.
                    if let Some(rest) = self.completion.inline.take() {
                        self.address.insert(&rest);
                    }
                    self.refresh_completion(false);
                    done(redraw)
                }
                Key::Enter if self.tab_search => {
                    let at = self.selected.unwrap_or(0);
                    done(self.pick_tab(at))
                }
                Key::Enter => {
                    let chosen = self
                        .selected
                        .and_then(|at| self.completion.suggestions.get(at))
                        .map(|s| s.url.clone());
                    let typed = match (chosen, &self.completion.inline) {
                        (Some(url), _) => url,
                        (None, Some(rest)) => format!("{}{rest}", self.address.text()),
                        (None, None) => self.address.text().to_owned(),
                    };
                    self.close_suggestions();
                    let resolved = match Target::from_entry(&typed, &self.base) {
                        Ok(target) => Ok(target),
                        Err(error) => {
                            let engine_key = self
                                .settings
                                .text("search.engine")
                                .unwrap_or_else(|| "duckduckgo".to_owned());
                            let search_engine = rustic_harness::omnibox::engine(&engine_key);
                            match rustic_harness::omnibox::interpret(&typed, search_engine) {
                                Interpretation::Search { url, .. } => Ok(Target::Url(url)),
                                _ => Err(error),
                            }
                        }
                    };
                    match resolved {
                        Ok(target) => {
                            let id = self.tab().id;
                            if !self.typed.contains(&id) {
                                self.typed.push(id);
                            }
                            done(self.apply(Command::Navigate(target)))
                        }
                        Err(error) => {
                            self.entry_error = Some(error);
                            done(redraw)
                        }
                    }
                }
                Key::Escape => {
                    self.leave_address();
                    done(redraw)
                }
                Key::Tab => {
                    self.leave_address();
                    done(redraw)
                }
                other => {
                    // Typed characters arrive as text; their key presses
                    // are used here so the page does not scroll.
                    if self.completion.inline.is_some()
                        && matches!(other, Key::Backspace | Key::Delete)
                    {
                        // Deleting first removes the completion itself.
                        self.completion.inline = None;
                        return done(redraw);
                    }
                    if edit(&mut self.address, other) {
                        self.entry_error = None;
                        self.refresh_completion(false);
                    }
                    done(redraw)
                }
            },
            Focus::Find => match key {
                Key::Enter if modifiers.shift => done(self.apply(Command::FindPrevious)),
                Key::Enter => done(self.apply(Command::FindNext)),
                Key::Escape => done(self.apply(Command::CloseFind)),
                other => {
                    let other = other.clone();
                    self.edit_find(|field| {
                        edit(field, &other);
                    });
                    done(redraw)
                }
            },
            Focus::Page if self.on_bookmarks() && self.bookmark_page.editing => match key {
                Key::Enter => {
                    self.bookmark_file(true);
                    done(redraw)
                }
                Key::Escape => {
                    self.bookmark_page.editing = false;
                    done(redraw)
                }
                other => {
                    if let Some(key) = edit_key(other) {
                        self.bookmark_page.path.key(key);
                    }
                    done(redraw)
                }
            },
            Focus::Page if self.on_settings() && self.page.editing() => match key {
                Key::Enter => {
                    if self.page.commit(&mut self.settings).is_some() {
                        self.settings_dirty = true;
                    }
                    done(redraw)
                }
                Key::Escape => {
                    self.page.cancel();
                    done(redraw)
                }
                other => {
                    if let Some(key) = edit_key(other) {
                        self.page.key(key);
                    }
                    done(redraw)
                }
            },
            Focus::Page => match key {
                Key::Escape if self.fullscreen => {
                    self.fullscreen = false;
                    self.fullscreen_since = None;
                    done(redraw)
                }
                Key::Escape if self.shields_panel || self.extensions_panel => {
                    self.close_panels();
                    done(redraw)
                }
                Key::Escape if self.downloads_panel => {
                    self.downloads_panel = false;
                    done(redraw)
                }
                Key::Escape if self.site_panel => {
                    self.site_panel = false;
                    done(redraw)
                }
                Key::Escape if self.permissions.pending().is_some() => {
                    let answered = self
                        .permissions
                        .answer(chrome::Answer::Dismiss, std::time::Instant::now())
                        .is_some();
                    done(Effect {
                        redraw: answered,
                        close: false,
                    })
                }
                Key::Escape if self.tab().load == Load::Loading => done(self.apply(Command::Stop)),
                Key::Escape if self.tab().find.is_some() => done(self.apply(Command::CloseFind)),
                _ => (Response::UNHANDLED, Effect::default()),
            },
        }
    }

    fn click(&mut self, region: Region) -> Effect {
        let now = std::time::Instant::now();
        let redraw = Effect {
            redraw: true,
            close: false,
        };
        match region {
            Region::Tab(row) | Region::CloseTab(row) => {
                let index = self.workspace_tabs().nth(row).map(|(i, _)| i);
                if let Some(index) = index {
                    if matches!(region, Region::CloseTab(_)) {
                        return self.apply(Command::CloseTab(Some(index)));
                    }
                    self.switch(index);
                }
                redraw
            }
            Region::NewTab => self.apply(Command::NewTab),
            Region::Back => self.apply(Command::Back),
            Region::Forward => self.apply(Command::Forward),
            Region::Reload if self.tab().load == Load::Loading => self.apply(Command::Stop),
            Region::Reload => self.apply(Command::Reload),
            Region::Address => {
                if self.focus != Focus::Address {
                    self.focus_address();
                }
                redraw
            }
            Region::Zoom => self.apply(Command::ZoomReset),
            Region::FindField => {
                self.focus = Focus::Find;
                redraw
            }
            Region::FindPrevious => self.apply(Command::FindPrevious),
            Region::FindNext => self.apply(Command::FindNext),
            Region::FindClose => self.apply(Command::CloseFind),
            Region::Allow | Region::Block => {
                let answer = if region == Region::Allow {
                    chrome::Answer::Allow
                } else {
                    chrome::Answer::Block
                };
                Effect {
                    redraw: self.permissions.answer(answer, now).is_some(),
                    close: false,
                }
            }
            Region::DownloadClose => self.apply(Command::CloseDownload),
            Region::Suggestion(index) if self.tab_search => self.pick_tab(index),
            Region::Suggestion(index) => {
                let url = self
                    .completion
                    .suggestions
                    .get(index)
                    .map(|s| s.url.clone());
                self.close_suggestions();
                match url.map(|url| Target::from_entry(&url, &self.base)) {
                    Some(Ok(target)) => self.apply(Command::Navigate(target)),
                    _ => redraw,
                }
            }
            Region::Star => self.apply(Command::Bookmark),
            Region::Downloads => {
                let open = !self.downloads_panel;
                self.close_panels();
                self.downloads_panel = open;
                redraw
            }
            Region::Shields => {
                let open = !self.shields_panel;
                self.close_panels();
                self.shields_panel = open;
                redraw
            }
            Region::ShieldsToggle => {
                let host = self.shields_host();
                if !host.is_empty() {
                    self.shields_toggle = Some(host);
                }
                redraw
            }
            Region::ShieldsPage => {
                self.close_panels();
                self.apply(Command::OpenPage(InternalPage::Shields))
            }
            Region::Extensions => {
                let open = !self.extensions_panel;
                self.close_panels();
                self.extensions_panel = open;
                redraw
            }
            Region::ExtensionAction(index) => {
                self.close_panels();
                self.extension_click = Some(index);
                redraw
            }
            Region::ExtensionsPage => {
                self.close_panels();
                self.apply(Command::OpenPage(InternalPage::Extensions))
            }
            Region::AllDownloads => {
                self.downloads_panel = false;
                self.apply(Command::Navigate(Target::Internal(InternalPage::Downloads)))
            }
            Region::BarItem(index) => {
                let url = self
                    .bookmarks
                    .children(rustic_harness::bookmarks::BAR)
                    .get(index)
                    .and_then(|&id| match self.bookmarks.get(id).map(|n| &n.kind) {
                        Some(rustic_harness::bookmarks::Kind::Link(url)) => Some(url.clone()),
                        _ => None,
                    });
                match url.map(|url| Target::from_entry(&url, &self.base)) {
                    Some(Ok(target)) => self.apply(Command::Navigate(target)),
                    _ => Effect::default(),
                }
            }
            Region::SiteInfo => {
                self.site_panel = !self.site_panel;
                redraw
            }
            Region::SiteReset(index) => {
                let origin = self.site_origin();
                let entry = self
                    .site_view()
                    .and_then(|site| site.entries.get(index).copied());
                if let Some((permission, _)) = entry {
                    self.permissions.reset(&origin, permission);
                }
                redraw
            }
        }
    }

    /// The strip for the current state.
    pub fn with_strip<R>(&self, f: impl FnOnce(&Strip<'_>) -> R) -> R {
        let tabs: Vec<TabView> = self
            .workspace_tabs()
            .map(|(_, tab)| {
                let group = tab.group.as_ref().map(|name| {
                    // Each group keeps one colour slot: its order of first
                    // appearance.
                    let mut names: Vec<&String> = Vec::new();
                    for other in &self.tabs {
                        if let Some(g) = &other.group {
                            if !names.contains(&g) {
                                names.push(g);
                            }
                        }
                    }
                    names.iter().position(|g| *g == name).unwrap_or(0)
                });
                TabView {
                    title: tab.title(),
                    loading: tab.load == Load::Loading,
                    pinned: tab.pinned,
                    group,
                }
            })
            .collect();
        let tab = self.tab();
        let address = if self.focus == Focus::Address {
            let rustic_harness::session::FieldView {
                text,
                caret,
                selected,
                preedit,
            } = self.address.view();
            let inline = self.completion.inline.clone().unwrap_or_default();
            AddressView::Editing {
                inline,
                text,
                caret,
                selected,
                preedit,
            }
        } else {
            AddressView::Committed(match (&tab.committed, &tab.entry().target) {
                (Some(url), _) => chrome::address(url),
                (None, target) => chrome::Address {
                    security: match target {
                        Target::File(_) => chrome::Security::File,
                        _ => chrome::Security::Opaque,
                    },
                    host: match target {
                        Target::File(_) => "file://".to_owned(),
                        other => other.label(),
                    },
                    detail: match target {
                        Target::File(path) => path.to_string_lossy().into_owned(),
                        _ => String::new(),
                    },
                },
            })
        };
        let find = tab.find.as_ref().map(|find| {
            let rustic_harness::session::FieldView {
                text,
                caret,
                preedit,
                ..
            } = find.field.view();
            FindView {
                text,
                caret,
                preedit,
                result: find.result.map(|(count, active, ..)| (count, active)),
            }
        });
        let download = self.download.clone().or_else(|| self.entry_error.clone());
        let strip = Strip {
            tabs: &tabs,
            active: self.workspace_row(),
            back: tab.can_back(),
            forward: tab.can_forward(),
            loading: tab.load == Load::Loading,
            address,
            zoom: tab.zoom,
            find,
            prompt: self.permissions.pending(),
            download,
            profile: &self.profile,
            rtl: chrome::interface_rtl() || self.language().rtl(),
            language: self.language(),
            theme: self.theme(),
            site: self.site_view(),
            suggestions: if self.focus == Focus::Address && self.tab_search {
                self.tab_matches
                    .iter()
                    .filter_map(|&i| self.tabs.get(i))
                    .map(|t| (t.title(), t.entry().target.label()))
                    .collect()
            } else if self.focus == Focus::Address {
                self.completion
                    .suggestions
                    .iter()
                    .map(|s| (s.title.clone(), s.url.clone()))
                    .collect()
            } else {
                Vec::new()
            },
            selected: self.selected,
            private: self.private,
            shields_count: self
                .shields_info
                .as_ref()
                .filter(|s| s.available)
                .map(|s| s.blocked),
            shields: self.shields_panel.then(|| {
                self.shields_info.clone().unwrap_or(chrome::ShieldsView {
                    host: String::new(),
                    blocked: 0,
                    up: false,
                    available: false,
                })
            }),
            has_extensions: !self.extension_actions.is_empty(),
            extensions: self
                .extensions_panel
                .then(|| self.extension_actions.clone()),
            fullscreen: self.fullscreen_notice().then(|| {
                self.tab()
                    .committed
                    .as_ref()
                    .map(|url| url.origin().serialize())
                    .filter(|o| o != "null")
                    .unwrap_or_else(|| self.tab().title())
            }),
            bookmarked: self
                .bookmark_url()
                .is_some_and(|url| self.bookmarks.find(&url).is_some()),
            downloads: self.downloads_panel.then(|| {
                self.downloads
                    .list()
                    .iter()
                    .take(4)
                    .map(|d| {
                        let (said, warn) = crate::downloads_page::detail(&d.outcome, d.danger());
                        (d.name.clone(), said, warn)
                    })
                    .collect()
            }),
            bar: self
                .settings
                .bool("appearance.bookmarks_bar")
                .unwrap_or(false)
                .then(|| {
                    self.bookmarks
                        .children(rustic_harness::bookmarks::BAR)
                        .iter()
                        .filter_map(|&id| self.bookmarks.get(id).map(|n| n.title.clone()))
                        .collect()
                }),
        };
        f(&strip)
    }

    /// The strip's controls for assistive technology (HAR-14): every
    /// region of the strip with its role, name and box (strip CSS pixels).
    pub fn accessible_strip(&self, width: f64) -> Vec<rustic_shell::ChromeNode> {
        use rustic_shell::{ChromeNode, ChromeRole};
        let regions = self.with_strip(|strip| chrome::layout(strip, width));
        let tab = self.tab();
        let address = match (&tab.committed, &tab.entry().target) {
            (Some(url), _) => url.serialize_without_fragment(),
            (None, target) => target.label(),
        };
        let mut out = Vec::new();
        for (region, bounds) in regions {
            let (role, label) = match region {
                Region::Tab(i) => match self.workspace_tabs().nth(i) {
                    Some((index, t)) => (ChromeRole::Tab(index == self.active), t.title()),
                    None => continue,
                },
                Region::CloseTab(i) => (
                    ChromeRole::Button,
                    format!(
                        "Close {}",
                        self.workspace_tabs()
                            .nth(i)
                            .map(|(_, t)| t.title())
                            .unwrap_or_default()
                    ),
                ),
                Region::NewTab => (ChromeRole::Button, "New tab".to_owned()),
                Region::Back => (ChromeRole::Button, "Back".to_owned()),
                Region::Forward => (ChromeRole::Button, "Forward".to_owned()),
                Region::Reload if tab.load == Load::Loading => {
                    (ChromeRole::Button, "Stop loading".to_owned())
                }
                Region::Reload => (ChromeRole::Button, "Reload".to_owned()),
                Region::Address => (
                    ChromeRole::TextField(if self.focus == Focus::Address {
                        self.address.text().to_owned()
                    } else {
                        address.clone()
                    }),
                    "Address and search".to_owned(),
                ),
                Region::Zoom if (tab.zoom - 1.0).abs() < 1e-9 => continue,
                Region::Zoom => (
                    ChromeRole::Button,
                    format!("Zoom {}%, reset", (tab.zoom * 100.0).round()),
                ),
                Region::FindField => (
                    ChromeRole::TextField(
                        tab.find
                            .as_ref()
                            .map(|f| f.field.text().to_owned())
                            .unwrap_or_default(),
                    ),
                    "Find in page".to_owned(),
                ),
                Region::FindPrevious => (ChromeRole::Button, "Previous match".to_owned()),
                Region::FindNext => (ChromeRole::Button, "Next match".to_owned()),
                Region::FindClose => (ChromeRole::Button, "Close find bar".to_owned()),
                Region::Block | Region::Allow => {
                    let Some(pending) = self.permissions.pending() else {
                        continue;
                    };
                    let verb = if region == Region::Allow {
                        "Allow"
                    } else {
                        "Block"
                    };
                    (
                        ChromeRole::Button,
                        format!(
                            "{verb}: {} wants to {}",
                            pending.origin(),
                            pending.permission().label()
                        ),
                    )
                }
                Region::DownloadClose => (ChromeRole::Button, "Close notice".to_owned()),
                Region::SiteInfo => (ChromeRole::Button, "Site information".to_owned()),
                Region::SiteReset(i) => {
                    let entry = self.site_view().and_then(|s| s.entries.get(i).copied());
                    match entry {
                        Some((permission, granted)) => (
                            ChromeRole::Button,
                            format!(
                                "Reset {}, now {}",
                                permission.title(),
                                if granted { "allowed" } else { "blocked" }
                            ),
                        ),
                        None => continue,
                    }
                }
                Region::Suggestion(i) => {
                    let label = if self.tab_search {
                        self.tab_matches
                            .get(i)
                            .and_then(|&t| self.tabs.get(t))
                            .map(|t| format!("Switch to {}", t.title()))
                    } else {
                        self.completion
                            .suggestions
                            .get(i)
                            .map(|s| format!("{} {}", s.title, s.url))
                    };
                    match label {
                        Some(label) => (ChromeRole::Button, label),
                        None => continue,
                    }
                }
                Region::Star => {
                    let on = self
                        .bookmark_url()
                        .is_some_and(|url| self.bookmarks.find(&url).is_some());
                    (ChromeRole::Switch(on), "Bookmark this page".to_owned())
                }
                Region::BarItem(i) => {
                    let title = self
                        .bookmarks
                        .children(rustic_harness::bookmarks::BAR)
                        .get(i)
                        .and_then(|&id| self.bookmarks.get(id))
                        .map(|n| n.title.clone());
                    match title {
                        Some(title) => (ChromeRole::Button, title),
                        None => continue,
                    }
                }
                Region::Downloads => (ChromeRole::Button, "Downloads".to_owned()),
                Region::AllDownloads => (ChromeRole::Button, "Show all downloads".to_owned()),
                Region::Shields => {
                    let count = self.shields_info.as_ref().map_or(0, |s| s.blocked);
                    (ChromeRole::Button, format!("Shields, {count} blocked"))
                }
                Region::ShieldsToggle => (
                    ChromeRole::Switch(self.shields_info.as_ref().is_some_and(|s| s.up)),
                    "Shields for this site".to_owned(),
                ),
                Region::ShieldsPage => (ChromeRole::Button, "Shields settings".to_owned()),
                Region::Extensions => (ChromeRole::Button, "Extensions".to_owned()),
                Region::ExtensionAction(i) => match self.extension_actions.get(i) {
                    Some((name, _)) => (ChromeRole::Button, name.clone()),
                    None => continue,
                },
                Region::ExtensionsPage => (ChromeRole::Button, "Manage extensions".to_owned()),
            };
            let focused = match region {
                Region::Address => self.focus == Focus::Address,
                Region::FindField => self.focus == Focus::Find,
                _ => false,
            };
            out.push(ChromeNode {
                role,
                label,
                bounds,
                focused,
            });
        }
        out
    }

    /// The text-entry caret area for the input method, in CSS pixels of
    /// the window, when a field has focus.
    pub fn text_entry(&self, strip_width: f64) -> Option<(f64, f64, f64, f64)> {
        let wanted = match self.focus {
            Focus::Page => return None,
            Focus::Address => Region::Address,
            Focus::Find => Region::FindField,
        };
        self.with_strip(|strip| {
            chrome::layout(strip, strip_width)
                .into_iter()
                .find(|(region, _)| *region == wanted)
                .map(|(_, rect)| rect)
        })
    }

    /// The browser's state on one line (scripted window tests): tabs,
    /// focus, the active tab's load state, history position, zoom,
    /// scroll, find result, the address shown, the field being edited and
    /// any notice. Text is escaped to printable ASCII.
    pub fn describe(&self) -> String {
        let tab = self.tab();
        let load = match &tab.load {
            Load::Idle => "idle".to_owned(),
            Load::Loading => "loading".to_owned(),
            Load::Stopped => "stopped".to_owned(),
            Load::Failed(_) => "failed".to_owned(),
        };
        let focus = match self.focus {
            Focus::Page => "page",
            Focus::Address => "address",
            Focus::Find => "find",
        };
        let find = tab.find.as_ref().map_or_else(
            || "-".to_owned(),
            |find| match find.result {
                Some((count, active, ..)) => format!("{active}/{count}"),
                None => "?".to_owned(),
            },
        );
        let address = tab
            .committed
            .as_ref()
            .map_or_else(|| tab.entry().target.label(), rustic_url::Url::serialize);
        let field = match self.focus {
            Focus::Address => self.address.text().to_owned(),
            Focus::Find => tab
                .find
                .as_ref()
                .map(|find| find.field.text().to_owned())
                .unwrap_or_default(),
            Focus::Page => String::new(),
        };
        let notice = self
            .download
            .clone()
            .or_else(|| self.entry_error.clone())
            .unwrap_or_default();
        let changed: Vec<String> = rustic_harness::settings::SCHEMA
            .iter()
            .filter(|def| self.settings.is_changed(def.key) || self.settings.is_locked(def.key))
            .map(|def| {
                let value = self
                    .settings
                    .get(def.key)
                    .map(|v| v.to_string())
                    .unwrap_or_default();
                let mark = if self.settings.is_locked(def.key) {
                    "!"
                } else {
                    ""
                };
                format!("{}{mark}={value}", def.key)
            })
            .collect();
        let changed = changed.join(",");
        let line = format!(
            "tabs={} active={} focus={focus} load={load} history={}/{} zoom={} scroll={},{} \
             find={find} address={address} field=[{field}] notice=[{notice}] settings=[{changed}] \
             downloads={} shields={} fullscreen={}",
            self.tabs.len(),
            self.active,
            tab.history.index() + 1,
            tab.history.entries().len(),
            tab.zoom,
            tab.entry().scroll.0,
            tab.entry().scroll.1,
            self.downloads.list().len(),
            self.shields_info.as_ref().map_or_else(
                || "-".to_owned(),
                |s| format!("{}{}", s.blocked, if s.up { "" } else { "-down" })
            ),
            u8::from(self.fullscreen),
        );
        line.chars()
            .map(|c| {
                if c.is_ascii_graphic() || c == ' ' {
                    c
                } else {
                    '?'
                }
            })
            .collect()
    }

    /// Apply a scroll input to the active tab; `page` is the page area's
    /// height in CSS pixels. Returns whether the position changed.
    pub fn scroll(&mut self, input: &ScrollInput, scale: f64, page: f64) -> bool {
        // The browser's own pages know their height.
        let limit = if self.on_settings() {
            let (_, total) = settings_page::layout(&self.settings, &self.page, 1000.0);
            Some((total - page).max(0.0))
        } else if self.on_history() {
            let (_, total) = crate::history_page::layout(&self.history, 1000.0);
            Some((total - page).max(0.0))
        } else if self.on_bookmarks() {
            let (_, total) = crate::bookmarks_page::layout(&self.bookmarks, 1000.0);
            Some((total - page).max(0.0))
        } else if self.on_downloads() {
            let (_, total) = crate::downloads_page::layout(&self.downloads, 1000.0);
            Some((total - page).max(0.0))
        } else {
            None
        };
        let entry = self.tab_mut().entry_mut();
        let mut next = rustic_shell::scrolled_by(input, entry.scroll, scale, page);
        if let Some(limit) = limit {
            next.1 = next.1.clamp(0.0, limit);
        }
        let changed = next != entry.scroll;
        entry.scroll = next;
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn browser() -> Browser {
        Browser::new(
            Target::Url("https://a.test/".into()),
            "Default".into(),
            PathBuf::from("."),
        )
    }

    fn key(c: char) -> Input {
        Input::Key(
            Key::Character(c),
            Modifiers {
                ctrl: !cfg!(target_os = "macos"),
                meta: cfg!(target_os = "macos"),
                ..Modifiers::default()
            },
        )
    }

    #[test]
    fn entries_become_targets_without_search() {
        let base = std::env::temp_dir();
        assert_eq!(
            Target::from_entry("https://a.test/x", &base),
            Ok(Target::Url("https://a.test/x".into()))
        );
        assert_eq!(
            Target::from_entry("example.org/path", &base),
            Ok(Target::Url("https://example.org/path".into()))
        );
        assert_eq!(Target::from_entry("  ", &base), Ok(Target::Blank));
        assert!(Target::from_entry("two words", &base).is_err());
        assert!(Target::from_entry("javascript:alert(1)", &base).is_err());
        assert!(Target::from_entry("localhost", &base).is_err());
        let file = base.join(format!("rustic-browser-{}.html", std::process::id()));
        std::fs::write(&file, "<p>x").unwrap();
        assert_eq!(
            Target::from_entry(file.file_name().unwrap().to_str().unwrap(), &base),
            Ok(Target::File(file.clone()))
        );
        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn history_goes_back_and_forward_and_new_navigations_drop_forward() {
        let mut b = browser();
        b.apply(Command::Navigate(Target::Url("https://b.test/".into())));
        b.tab_mut().entry_mut().scroll = (0.0, 300.0);
        b.apply(Command::Navigate(Target::Url("https://c.test/".into())));
        assert!(b.tab().can_back() && !b.tab().can_forward());
        b.apply(Command::Back);
        assert_eq!(
            b.tab().entry().target,
            Target::Url("https://b.test/".into())
        );
        // The entry's scroll position comes back with it.
        assert_eq!(b.tab().entry().scroll, (0.0, 300.0));
        assert_eq!(b.tab().load, Load::Loading);
        b.apply(Command::Back);
        assert!(!b.tab().can_back());
        assert_eq!(b.apply(Command::Back), Effect::default());
        b.apply(Command::Forward);
        b.apply(Command::Navigate(Target::Url("https://d.test/".into())));
        let (entries, index) = b.tab().history();
        assert_eq!(entries.len(), 3);
        assert_eq!(index, 2);
        assert!(!b.tab().can_forward());
        for n in 0..MAX_HISTORY + 5 {
            b.apply(Command::Navigate(Target::Url(format!(
                "https://e{n}.test/"
            ))));
        }
        assert_eq!(b.tab().history().0.len(), MAX_HISTORY);
    }

    #[test]
    fn thirty_tabs_restore_workspace_selection_and_order() {
        let mut b = browser();
        let mut ids = vec![];
        for ws in 0..3 {
            b.select_workspace(ws);
            for n in 0..10 {
                if n != 0 {
                    b.apply(Command::NewTab);
                }
                b.apply(Command::Navigate(Target::Url(format!(
                    "https://example.test/{ws}/{n}"
                ))));
            }
            let id = b.workspace_tabs().nth(8).unwrap().1.id;
            b.select_id(id);
            b.move_active(2);
            assert_eq!(b.workspace_row(), 2);
            assert_eq!(b.tab().id, id);
            b.apply(Command::PinTab);
            b.move_active(3);
            assert_eq!(b.workspace_row(), 0);
            ids.push(id);
        }
        b.collapsed = true;
        for (ws, &id) in ids.iter().enumerate() {
            b.select_workspace(ws);
            assert_eq!(b.tab().id, id);
            assert_eq!(b.workspace_tabs().count(), 10);
        }
        b.apply(Command::CloseTab(None));
        b.apply(Command::ReopenClosedTab);
        assert!(b.tab().pinned);
        let text = b.session().to_text();
        let mut restored = browser();
        restored.restore(SavedSession::from_text(&text), false);
        assert_eq!(restored.session().to_text(), text);
        for ws in 0..3 {
            restored.select_workspace(ws);
            assert_eq!(
                restored.tab().entry().target,
                Target::Url(format!("https://example.test/{ws}/8"))
            );
        }
    }

    #[test]
    fn tabs_open_switch_and_close() {
        let mut b = browser();
        let (response, _) = b.input(&key('t'), 800.0);
        assert!(response.handled && response.redraw);
        assert_eq!(b.tabs().len(), 2);
        assert_eq!(b.active(), 1);
        // A new tab edits its address.
        assert_eq!(b.focus(), Focus::Address);
        b.input(&Input::Text("b.test".into()), 800.0);
        b.input(&Input::Key(Key::Enter, Modifiers::default()), 800.0);
        assert_eq!(
            b.tab().entry().target,
            Target::Url("https://b.test/".into())
        );
        assert_eq!(b.focus(), Focus::Page);
        b.apply(Command::NextTab);
        assert_eq!(b.active(), 0);
        b.apply(Command::PreviousTab);
        assert_eq!(b.active(), 1);
        b.apply(Command::SelectTab(0));
        assert_eq!(b.active(), 0);
        b.apply(Command::SelectTab(8));
        assert_eq!(b.active(), 1);
        b.apply(Command::CloseTab(Some(0)));
        assert_eq!(b.tabs().len(), 1);
        assert_eq!(b.active(), 0);
        assert_eq!(
            b.tab().entry().target,
            Target::Url("https://b.test/".into())
        );
        // Closing the last tab closes the window.
        assert!(b.apply(Command::CloseTab(None)).close);
        for _ in 0..MAX_TABS + 3 {
            b.apply(Command::NewTab);
        }
        assert_eq!(b.tabs().len(), MAX_TABS);
    }

    #[test]
    fn reload_and_stop_change_the_generation_so_old_results_drop() {
        let mut b = browser();
        let first = b.tab().generation;
        assert_eq!(b.tab().load, Load::Loading);
        b.apply(Command::Stop);
        assert_eq!(b.tab().load, Load::Stopped);
        assert!(b.tab().generation > first);
        assert_eq!(b.apply(Command::Stop), Effect::default());
        let stopped = b.tab().generation;
        b.apply(Command::Reload);
        assert_eq!(b.tab().load, Load::Loading);
        assert!(b.tab().generation > stopped);
        // Escape on the page stops a load.
        b.input(&Input::Key(Key::Escape, Modifiers::default()), 800.0);
        assert_eq!(b.tab().load, Load::Stopped);
    }

    #[test]
    fn zoom_steps_through_the_levels_and_clamps() {
        let mut b = browser();
        b.apply(Command::ZoomIn);
        assert_eq!(b.tab().zoom, 1.1);
        b.apply(Command::ZoomReset);
        for _ in 0..30 {
            b.apply(Command::ZoomOut);
        }
        assert_eq!(b.tab().zoom, 0.25);
        for _ in 0..30 {
            b.apply(Command::ZoomIn);
        }
        assert_eq!(b.tab().zoom, 5.0);
        // Zoom is per tab.
        b.apply(Command::NewTab);
        assert_eq!(b.tab().zoom, 1.0);
    }

    #[test]
    fn the_address_field_edits_with_the_caret_and_ime() {
        let mut b = browser();
        b.apply(Command::FocusAddress);
        // Everything is selected; typing replaces it.
        b.input(&Input::Text("ac.test".into()), 800.0);
        for _ in 0..6 {
            b.input(&Input::Key(Key::Left, Modifiers::default()), 800.0);
        }
        b.input(&Input::Text("b".into()), 800.0);
        b.input(&Input::Key(Key::End, Modifiers::default()), 800.0);
        b.input(&Input::Key(Key::Backspace, Modifiers::default()), 800.0);
        b.input(&Input::Ime(Ime::Preedit("x".into(), None)), 800.0);
        b.input(&Input::Ime(Ime::Commit("t/日本".into())), 800.0);
        assert_eq!(b.address.text(), "abc.tes".to_owned() + "t/日本");
        // Space typed into the field does not scroll the page.
        let (response, _) = b.input(&Input::Key(Key::Space, Modifiers::default()), 800.0);
        assert!(response.handled);
        b.input(&Input::Key(Key::Enter, Modifiers::default()), 800.0);
        match &b.tab().entry().target {
            Target::Url(url) => assert!(url.starts_with("https://abc.test/")),
            other => panic!("{other:?}"),
        }
        // Plain search queries navigate via the configured search engine.
        b.apply(Command::FocusAddress);
        b.input(&Input::Text("not an address".into()), 800.0);
        b.input(&Input::Key(Key::Enter, Modifiers::default()), 800.0);
        match &b.tab().entry().target {
            Target::Url(url) => assert!(url.contains("not+an+address"), "{url}"),
            other => panic!("{other:?}"),
        }
        // A refused entry (e.g. javascript:) keeps the field and says why.
        b.apply(Command::FocusAddress);
        b.input(&Input::Text("javascript:alert(1)".into()), 800.0);
        b.input(&Input::Key(Key::Enter, Modifiers::default()), 800.0);
        assert_eq!(b.focus(), Focus::Address);
        assert!(b.entry_error.is_some());
        b.input(&Input::Key(Key::Escape, Modifiers::default()), 800.0);
        assert_eq!(b.focus(), Focus::Page);
        assert!(b.entry_error.is_none());
    }

    #[test]
    fn find_cycles_through_reported_matches() {
        let mut b = browser();
        b.input(&key('f'), 800.0);
        assert_eq!(b.focus(), Focus::Find);
        b.input(&Input::Text("word".into()), 800.0);
        assert_eq!(b.tab().find.as_ref().unwrap().field.text(), "word");
        // Nothing reported yet: next does nothing.
        b.input(&Input::Key(Key::Enter, Modifiers::default()), 800.0);
        assert_eq!(b.tab().find.as_ref().unwrap().index, 0);
        b.tab_mut().find.as_mut().unwrap().result = Some((3, 0, 10.0, 20.0));
        b.input(&Input::Key(Key::Enter, Modifiers::default()), 800.0);
        assert_eq!(b.tab().find.as_ref().unwrap().index, 1);
        let shift = Modifiers {
            shift: true,
            ..Modifiers::default()
        };
        b.input(&Input::Key(Key::Enter, shift), 800.0);
        b.input(&Input::Key(Key::Enter, shift), 800.0);
        assert_eq!(b.tab().find.as_ref().unwrap().index, 2);
        // Editing the query restarts at the first match.
        b.input(&Input::Text("s".into()), 800.0);
        assert_eq!(b.tab().find.as_ref().unwrap().index, 0);
        assert_eq!(b.tab().find.as_ref().unwrap().result, None);
        b.input(&Input::Key(Key::Escape, Modifiers::default()), 800.0);
        assert!(b.tab().find.is_none());
        assert_eq!(b.focus(), Focus::Page);
    }

    #[test]
    fn strip_clicks_reach_the_regions_they_draw() {
        let mut b = browser();
        b.apply(Command::NewTab);
        let regions = b.with_strip(|strip| chrome::layout(strip, 800.0));
        let center = |wanted: Region| {
            let (_, (x, y, w, h)) = *regions.iter().find(|(r, _)| *r == wanted).unwrap();
            Input::ChromeClick(x + w / 2.0, y + h / 2.0)
        };
        b.input(&center(Region::Tab(0)), 800.0);
        assert_eq!(b.active(), 0);
        b.input(&center(Region::Zoom), 800.0);
        assert_eq!(b.tab().zoom, 1.0);
        b.input(&center(Region::Address), 800.0);
        assert_eq!(b.focus(), Focus::Address);
        b.input(&center(Region::CloseTab(1)), 800.0);
        assert_eq!(b.tabs().len(), 1);
        // A click on the page takes focus from the address.
        b.input(&Input::PageClick(5.0, 5.0, Modifiers::default()), 800.0);
        assert_eq!(b.focus(), Focus::Page);
        let html = b.with_strip(|strip| chrome::document(strip, 800));
        assert!(html.is_ascii());
    }

    #[test]
    fn switching_tabs_dismisses_the_prompt() {
        let mut b = browser();
        b.apply(Command::NewTab);
        b.apply(Command::SelectTab(0));
        let origin = rustic_url::Url::parse("https://a.test/", None)
            .unwrap()
            .origin();
        b.permissions.request(
            &origin,
            chrome::Permission::Camera,
            true,
            std::time::Instant::now(),
        );
        assert!(b.permissions.pending().is_some());
        b.apply(Command::SelectTab(1));
        assert!(b.permissions.pending().is_none());
    }

    /// HAR-05: the prompt hangs from the origin plate, the site panel lists
    /// the page's decisions and resets them, and decisions survive a save.
    #[test]
    fn prompts_hang_from_the_plate_and_the_site_panel_resets_decisions() {
        let mut b = browser();
        let url = rustic_url::Url::parse("https://a.test/", None).unwrap();
        b.tab_mut().committed = Some(url.clone());
        let now = std::time::Instant::now();
        b.permissions
            .request(&url.origin(), chrome::Permission::Camera, true, now);
        let click = |b: &mut Browser, region: Region| {
            let rect = b.with_strip(|strip| {
                chrome::layout(strip, 800.0)
                    .into_iter()
                    .find(|(r, _)| *r == region)
                    .map(|(_, rect)| rect)
            });
            let (l, t, w, h) = rect.expect("on the strip");
            b.input(&Input::ChromeClick(l + w / 2.0, t + h / 2.0), 800.0)
        };
        // The prompt's buttons sit within the plate's span.
        let (plate, allow) = b.with_strip(|strip| {
            let regions = chrome::layout(strip, 800.0);
            let find = |wanted: Region| regions.iter().find(|(r, _)| *r == wanted).unwrap().1;
            (find(Region::Address), find(Region::Allow))
        });
        // The plate is the address field plus its site and star buttons.
        let (plate_left, plate_right) = (plate.0 - 28.0, plate.0 + plate.2 + 28.0);
        assert!(allow.0 >= plate_left && allow.0 + allow.2 <= plate_right);
        assert!(allow.1 >= plate.1 + plate.3);
        // An Allow after input protection keeps the decision.
        std::thread::sleep(chrome::INPUT_PROTECTION);
        click(&mut b, Region::Allow);
        assert!(b.permissions.pending().is_none());
        assert!(b.permissions.dirty);
        let saved = b.permissions.store.to_text();
        // The site panel shows it, and Reset forgets it.
        click(&mut b, Region::SiteInfo);
        let site = b.with_strip(|strip| strip.site.clone()).expect("open");
        assert_eq!(site.origin, "https://a.test");
        assert_eq!(site.entries, vec![(chrome::Permission::Camera, true)]);
        click(&mut b, Region::SiteReset(0));
        let site = b.with_strip(|strip| strip.site.clone()).expect("open");
        assert!(site.entries.is_empty());
        let html = b.with_strip(|strip| chrome::document(strip, 800));
        assert!(html.contains("has no permissions set"));
        b.input(&Input::Key(Key::Escape, Modifiers::default()), 800.0);
        assert!(b.with_strip(|strip| strip.site.is_none()));
        // The saved text brings the decision back.
        let (store, skipped) = rustic_harness::permissions::Permissions::from_text(&saved);
        assert_eq!(skipped, 0);
        assert_eq!(
            store.site("https://a.test"),
            vec![(chrome::Permission::Camera, true)]
        );
    }

    /// HAR-06: committed pages become history; typing in the address
    /// field suggests them, completes inline and Enter opens the
    /// completion or the highlighted suggestion.
    #[test]
    fn history_suggests_and_completes_in_the_address_field() {
        let mut b = browser();
        let generation = b.tab().generation;
        let id = b.tab().id;
        let url = rustic_url::Url::parse("https://docs.rustic.example/harness", None).unwrap();
        b.commit(id, generation, Some(url));
        assert_eq!(b.history.len(), 1);
        assert!(b.history_dirty);
        b.history.record(
            "https://news.example.com/",
            "News",
            false,
            chrome::epoch_seconds(),
        );
        b.apply(Command::FocusAddress);
        b.input(&Input::Text("doc".into()), 800.0);
        let (inline, suggestions) = b.with_strip(|strip| {
            let inline = match &strip.address {
                AddressView::Editing { inline, .. } => inline.clone(),
                AddressView::Committed(_) => String::new(),
            };
            (inline, strip.suggestions.clone())
        });
        assert_eq!(inline, "s.rustic.example");
        assert_eq!(suggestions.len(), 1);
        // The suggestions hang from the plate and grow the strip.
        assert_eq!(
            b.with_strip(chrome::strip_height),
            chrome::BASE + chrome::ROW
        );
        // Backspace removes the completion first.
        b.input(&Input::Key(Key::Backspace, Modifiers::default()), 800.0);
        assert_eq!(b.address.text(), "doc");
        assert!(b.with_strip(|strip| matches!(&strip.address,
            AddressView::Editing { inline, .. } if inline.is_empty())));
        // Enter opens what the completion makes of the text.
        b.input(&Input::Text("s".into()), 800.0);
        b.input(&Input::Key(Key::Enter, Modifiers::default()), 800.0);
        assert_eq!(
            b.tab().entry().target,
            Target::Url("https://docs.rustic.example/".into())
        );
        // A highlighted suggestion wins over the text.
        b.apply(Command::FocusAddress);
        b.input(&Input::Text("new".into()), 800.0);
        b.input(&Input::Key(Key::Down, Modifiers::default()), 800.0);
        b.input(&Input::Key(Key::Enter, Modifiers::default()), 800.0);
        assert_eq!(
            b.tab().entry().target,
            Target::Url("https://news.example.com/".into())
        );
    }

    /// HAR-07: the star (or its shortcut) bookmarks the page on the bar,
    /// the bar shows it when the setting is on, and a bar click opens it.
    #[test]
    fn the_star_bookmarks_onto_the_bar_and_the_bar_opens_it() {
        let mut b = browser();
        let id = b.tab().id;
        let generation = b.tab().generation;
        let url = rustic_url::Url::parse("https://a.test/page", None).unwrap();
        b.commit(id, generation, Some(url));
        assert!(!b.with_strip(|strip| strip.bookmarked));
        b.input(&key('d'), 800.0);
        assert!(b.with_strip(|strip| strip.bookmarked));
        assert!(b.bookmarks_dirty);
        // The bar is off by default, then shows the bookmark.
        assert!(b.with_strip(|strip| strip.bar.is_none()));
        b.settings.set("appearance.bookmarks_bar", "true").unwrap();
        let bar = b.with_strip(|strip| strip.bar.clone()).expect("shown");
        assert_eq!(bar, vec!["a.test".to_owned()]);
        assert_eq!(
            b.with_strip(chrome::strip_height),
            chrome::BASE + chrome::ROW
        );
        b.apply(Command::NewTab);
        let rect = b.with_strip(|strip| {
            chrome::layout(strip, 800.0)
                .into_iter()
                .find(|(r, _)| *r == Region::BarItem(0))
                .map(|(_, rect)| rect)
        });
        let (l, t, w, h) = rect.expect("a bar item");
        b.input(&Input::ChromeClick(l + w / 2.0, t + h / 2.0), 800.0);
        assert_eq!(
            b.tab().entry().target,
            Target::Url("https://a.test/page".into())
        );
        // The star again removes it.
        let generation = b.tab().generation;
        let id = b.tab().id;
        b.commit(
            id,
            generation,
            Some(rustic_url::Url::parse("https://a.test/page", None).unwrap()),
        );
        b.apply(Command::Bookmark);
        assert!(!b.with_strip(|strip| strip.bookmarked));
        assert!(b.bookmarks.is_empty());
    }

    /// HAR-09: closed tabs reopen with their history, pinned tabs go
    /// first, tab search switches tabs, and a session round-trips.
    #[test]
    fn sessions_pins_closed_tabs_and_tab_search() {
        let mut b = browser();
        b.apply(Command::Navigate(Target::Url("https://a.test/two".into())));
        b.apply(Command::NewTab);
        b.apply(Command::Navigate(Target::Url("https://news.test/".into())));
        b.apply(Command::NewTab);
        b.apply(Command::Navigate(Target::Url("https://mail.test/".into())));
        // Pin the third tab: it moves first and stays active.
        b.apply(Command::PinTab);
        assert_eq!(b.active(), 0);
        assert!(b.tabs()[0].pinned);
        assert!(b.with_strip(|strip| strip.tabs[0].pinned));
        // Close the first unpinned tab and reopen it with its history.
        b.apply(Command::CloseTab(Some(1)));
        assert_eq!(b.tabs().len(), 2);
        b.apply(Command::ReopenClosedTab);
        assert_eq!(b.tabs().len(), 3);
        let (entries, index) = b.tab().history();
        assert_eq!(entries.len(), 2);
        assert_eq!(index, 1);
        assert_eq!(entries[1].target, Target::Url("https://a.test/two".into()));
        // Tab search finds a tab by its address and switches to it.
        b.apply(Command::TabSearch);
        b.input(&Input::Text("news".into()), 800.0);
        assert_eq!(b.with_strip(|strip| strip.suggestions.len()), 1);
        b.input(&Input::Key(Key::Enter, Modifiers::default()), 800.0);
        assert_eq!(
            b.tab().entry().target,
            Target::Url("https://news.test/".into())
        );
        assert_eq!(b.focus(), Focus::Page);
        // The session restores the same tabs.
        let text = b.session().to_text();
        let mut fresh = browser();
        fresh.restore(SavedSession::from_text(&text), false);
        assert_eq!(fresh.tabs().len(), 3);
        assert!(fresh.tabs()[0].pinned);
        assert_eq!(fresh.session().to_text(), text);
        // A page named on the command line opens after them.
        let mut named = browser();
        named.restore(SavedSession::from_text(&text), true);
        assert_eq!(named.tabs().len(), 4);
        assert_eq!(named.active(), 3);
        // Browser pages open in their own tab, once.
        b.apply(Command::OpenPage(InternalPage::History));
        let tabs = b.tabs().len();
        b.apply(Command::SelectTab(0));
        b.apply(Command::OpenPage(InternalPage::History));
        assert_eq!(b.tabs().len(), tabs);
        assert_eq!(
            b.tab().entry().target,
            Target::Internal(InternalPage::History)
        );
    }

    /// HAR-14: every control of the strip has a role and a name for
    /// assistive technology, the focused field says so, and nothing in the
    /// strip is left unnamed.
    #[test]
    fn every_strip_control_is_named_for_assistive_technology() {
        let mut b = browser();
        let id = b.tab().id;
        let generation = b.tab().generation;
        b.commit(
            id,
            generation,
            Some(rustic_url::Url::parse("https://a.test/", None).unwrap()),
        );
        b.apply(Command::NewTab);
        b.apply(Command::Find);
        b.shields_info = Some(chrome::ShieldsView {
            host: "a.test".into(),
            blocked: 3,
            up: true,
            available: true,
        });
        let nodes = b.accessible_strip(800.0);
        let regions = b.with_strip(|strip| chrome::layout(strip, 800.0));
        assert_eq!(
            nodes.len(),
            regions.len() - usize::from(b.tab().zoom == 1.0)
        );
        assert!(
            nodes.iter().all(|n| !n.label.trim().is_empty()),
            "{nodes:#?}"
        );
        let names: Vec<&str> = nodes.iter().map(|n| n.label.as_str()).collect();
        for expected in [
            "Back",
            "Forward",
            "Reload",
            "Address and search",
            "New tab",
            "Downloads",
            "Find in page",
            "Shields, 3 blocked",
        ] {
            assert!(names.contains(&expected), "{expected}: {names:?}");
        }
        let focused: Vec<_> = nodes.iter().filter(|n| n.focused).collect();
        assert_eq!(focused.len(), 1);
        assert_eq!(focused[0].label, "Find in page");
        assert!(
            nodes
                .iter()
                .any(|n| n.role == rustic_shell::ChromeRole::Tab(true))
        );
    }

    /// A settings rule of "block" refuses without a prompt.
    #[test]
    fn a_blocking_setting_refuses_without_a_prompt() {
        let mut b = browser();
        b.settings.set("permissions.camera", "block").unwrap();
        let settings = b.settings.clone();
        b.permissions.follow(&settings);
        let origin = rustic_url::Url::parse("https://a.test/", None)
            .unwrap()
            .origin();
        let decision = b.permissions.request(
            &origin,
            chrome::Permission::Camera,
            true,
            std::time::Instant::now(),
        );
        assert_eq!(decision, chrome::Decision::Denied);
        assert!(b.permissions.pending().is_none());
    }

    #[test]
    fn clicking_retry_on_a_failed_page_reloads_the_tab() {
        let mut b = Browser::new(
            Target::Url("https://down.example/".to_owned()),
            "default".to_owned(),
            PathBuf::from("."),
        );
        let err = crate::error_pages::PageError::new(
            crate::error_pages::PageErrorKind::Network(
                crate::error_pages::NetworkErrorPageKind::DnsNotFound,
            ),
            "navigation failed: the host name did not resolve",
        );
        b.tab_mut().load = Load::Failed(err.summary());
        b.tab_mut().last_error = Some(err);
        let gen_before = b.tab().generation;

        // Clicking outside the Retry button leaves the failed error view up.
        b.input(&Input::PageClick(5.0, 5.0, Modifiers::default()), 800.0);
        assert_eq!(b.tab().generation, gen_before);
        assert!(matches!(b.tab().load, Load::Failed(_)));

        // Clicking inside the Retry button reloads the tab and clears last_error.
        let (l, t, w, h) = crate::error_pages::error_retry_rect(800.0);
        b.input(
            &Input::PageClick(l + w / 2.0, t + h / 2.0, Modifiers::default()),
            800.0,
        );
        assert_eq!(b.tab().generation, gen_before + 1);
        assert_eq!(b.tab().load, Load::Loading);
        assert!(b.tab().last_error.is_none());
    }
}
