//! Browser commands and the keys bound to them (HARNESS.md §6).
//!
//! A [`Keymap`] maps [`Chord`]s to [`Command`]s. Defaults follow each
//! platform's conventions ([`Keymap::defaults`]): the *primary* modifier is
//! Command on macOS and Control elsewhere. Users may rebind commands, but
//! [`reserved`] chords (closing a tab or window, opening a window, quitting,
//! leaving fullscreen) always belong to the browser: a page never receives
//! them, even through Keyboard Lock, and they cannot be rebound to a
//! different command. This is what keeps a page from trapping the user.
//!
//! Chords have a text form (`Ctrl+Shift+T`, `Cmd+Alt+I`, `F5`) for the
//! settings page and persisted overrides; [`Chord::parse`] and the
//! `Display` impl round-trip it.

use std::collections::BTreeMap;
use std::fmt;

use crate::Platform;

/// A key, independent of the window library. Letters are lower case; the
/// shift state is in [`Mods`].
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum Key {
    /// A printable character (lower-cased letters, digits, punctuation).
    Char(char),
    /// A function key, F1–F24.
    F(u8),
    /// Enter or Return.
    Enter,
    /// Escape.
    Escape,
    /// Tab.
    Tab,
    /// Backspace.
    Backspace,
    /// Forward delete.
    Delete,
    /// Arrow left.
    Left,
    /// Arrow right.
    Right,
    /// Arrow up.
    Up,
    /// Arrow down.
    Down,
    /// Home.
    Home,
    /// End.
    End,
    /// Page up.
    PageUp,
    /// Page down.
    PageDown,
    /// The space bar.
    Space,
}

const NAMED: [(&str, Key); 14] = [
    ("Enter", Key::Enter),
    ("Escape", Key::Escape),
    ("Tab", Key::Tab),
    ("Backspace", Key::Backspace),
    ("Delete", Key::Delete),
    ("Left", Key::Left),
    ("Right", Key::Right),
    ("Up", Key::Up),
    ("Down", Key::Down),
    ("Home", Key::Home),
    ("End", Key::End),
    ("PageUp", Key::PageUp),
    ("PageDown", Key::PageDown),
    ("Space", Key::Space),
];

/// Characters whose text form is a word, because `+` separates parts.
const PUNCTUATION: [(&str, char); 2] = [("Plus", '+'), ("Comma", ',')];

/// Modifier keys held with a key.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct Mods {
    /// Control.
    pub ctrl: bool,
    /// Alt (Option on macOS).
    pub alt: bool,
    /// Shift.
    pub shift: bool,
    /// The logo key: Command on macOS, Windows/Super elsewhere.
    pub meta: bool,
}

impl Mods {
    /// No modifier.
    pub const NONE: Self = Self {
        ctrl: false,
        alt: false,
        shift: false,
        meta: false,
    };

    /// The platform's primary shortcut modifier alone.
    pub const fn primary(platform: Platform) -> Self {
        match platform {
            Platform::MacOs => Self {
                meta: true,
                ..Self::NONE
            },
            _ => Self {
                ctrl: true,
                ..Self::NONE
            },
        }
    }

    /// These modifiers plus Shift.
    pub const fn shift(self) -> Self {
        Self {
            shift: true,
            ..self
        }
    }

    /// These modifiers plus Alt.
    pub const fn alt(self) -> Self {
        Self { alt: true, ..self }
    }
}

/// A key with its modifiers.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct Chord {
    /// The key.
    pub key: Key,
    /// The modifiers held.
    pub mods: Mods,
}

impl Chord {
    /// A chord; letters are folded to lower case.
    pub fn new(key: Key, mods: Mods) -> Self {
        let key = match key {
            Key::Char(c) => Key::Char(c.to_ascii_lowercase()),
            other => other,
        };
        Self { key, mods }
    }

    /// A key with no modifiers.
    pub fn plain(key: Key) -> Self {
        Self::new(key, Mods::NONE)
    }

    /// Parses the text form: modifiers (`Ctrl`, `Alt`/`Option`, `Shift`,
    /// `Cmd`/`Meta`/`Super`) then one key, joined by `+`. Case-insensitive.
    pub fn parse(text: &str) -> Result<Self, ChordError> {
        if text.trim().is_empty() {
            return Err(ChordError::Empty);
        }
        let parts: Vec<&str> = text.split('+').map(str::trim).collect();
        let Some((last, modifiers)) = parts.split_last() else {
            return Err(ChordError::Empty);
        };
        let mut mods = Mods::NONE;
        for part in modifiers {
            let flag = match part.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => &mut mods.ctrl,
                "alt" | "option" => &mut mods.alt,
                "shift" => &mut mods.shift,
                "cmd" | "command" | "meta" | "super" => &mut mods.meta,
                _ => return Err(ChordError::UnknownModifier((*part).to_owned())),
            };
            if *flag {
                return Err(ChordError::RepeatedModifier((*part).to_owned()));
            }
            *flag = true;
        }
        let key = parse_key(last).ok_or_else(|| ChordError::UnknownKey((*last).to_owned()))?;
        Ok(Self::new(key, mods))
    }

    /// The text form, with macOS names (`Cmd`, `Option`) on macOS.
    pub fn label(&self, platform: Platform) -> String {
        let mac = platform == Platform::MacOs;
        let mut out = String::new();
        let names = [
            (self.mods.ctrl, "Ctrl"),
            (self.mods.alt, if mac { "Option" } else { "Alt" }),
            (self.mods.shift, "Shift"),
            (self.mods.meta, if mac { "Cmd" } else { "Super" }),
        ];
        for (held, name) in names {
            if held {
                out.push_str(name);
                out.push('+');
            }
        }
        out.push_str(&key_name(self.key));
        out
    }
}

impl fmt::Display for Chord {
    /// The platform-neutral text form (`Meta` for the logo key).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names = [
            (self.mods.ctrl, "Ctrl"),
            (self.mods.alt, "Alt"),
            (self.mods.shift, "Shift"),
            (self.mods.meta, "Meta"),
        ];
        for (held, name) in names {
            if held {
                write!(f, "{name}+")?;
            }
        }
        f.write_str(&key_name(self.key))
    }
}

fn parse_key(text: &str) -> Option<Key> {
    if let Some((_, key)) = NAMED
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(text))
    {
        return Some(*key);
    }
    if let Some((_, c)) = PUNCTUATION
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(text))
    {
        return Some(Key::Char(*c));
    }
    let function = text
        .strip_prefix(['F', 'f'])
        .and_then(|number| number.parse::<u8>().ok())
        .filter(|n| (1..=24).contains(n));
    if let Some(n) = function {
        return Some(Key::F(n));
    }
    let mut chars = text.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if !c.is_control() && !c.is_whitespace() && c != '+' => {
            Some(Key::Char(c.to_ascii_lowercase()))
        }
        _ => None,
    }
}

fn key_name(key: Key) -> String {
    match key {
        Key::Char(c) => PUNCTUATION.iter().find(|(_, p)| *p == c).map_or_else(
            || c.to_ascii_uppercase().to_string(),
            |(n, _)| (*n).to_owned(),
        ),
        Key::F(n) => format!("F{n}"),
        named => NAMED
            .iter()
            .find(|(_, k)| *k == named)
            .map_or_else(String::new, |(n, _)| (*n).to_owned()),
    }
}

/// Why a chord's text form was refused.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ChordError {
    /// Nothing was given.
    Empty,
    /// A modifier name that is not one of the four.
    UnknownModifier(String),
    /// The same modifier twice.
    RepeatedModifier(String),
    /// The key is not a single character, a named key or F1–F24.
    UnknownKey(String),
}

impl fmt::Display for ChordError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("enter a shortcut, like Ctrl+Shift+T"),
            Self::UnknownModifier(m) => {
                write!(f, "\"{m}\" is not a modifier; use Ctrl, Alt, Shift or Cmd")
            }
            Self::RepeatedModifier(m) => write!(f, "\"{m}\" appears twice"),
            Self::UnknownKey(k) => write!(f, "\"{k}\" is not a key name"),
        }
    }
}

/// Something the user can ask the browser to do from the keyboard, a menu
/// or the strip.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum Command {
    /// Open a new tab.
    NewTab,
    /// Close the active tab.
    CloseTab,
    /// Reopen the most recently closed tab.
    ReopenClosedTab,
    /// Activate the next tab, wrapping.
    NextTab,
    /// Activate the previous tab, wrapping.
    PreviousTab,
    /// Activate the tab at this index; 8 means the last tab.
    SelectTab(u8),
    /// Search open tabs, history and bookmarks.
    TabSearch,
    /// Open a new window.
    NewWindow,
    /// Open a new private window.
    NewPrivateWindow,
    /// Close the window.
    CloseWindow,
    /// Quit the browser.
    Quit,
    /// Go back.
    Back,
    /// Go forward.
    Forward,
    /// Reload.
    Reload,
    /// Reload bypassing the cache.
    HardReload,
    /// Put the caret in the address field with its text selected.
    FocusAddress,
    /// Open the find bar.
    Find,
    /// Next match.
    FindNext,
    /// Previous match.
    FindPrevious,
    /// Zoom in a step.
    ZoomIn,
    /// Zoom out a step.
    ZoomOut,
    /// Zoom to 100%.
    ZoomReset,
    /// Bookmark the page.
    Bookmark,
    /// Open the bookmarks manager.
    ShowBookmarks,
    /// Open history.
    ShowHistory,
    /// Open downloads.
    ShowDownloads,
    /// Open settings.
    OpenSettings,
    /// Toggle developer tools.
    DevTools,
    /// Show the page's source.
    ViewSource,
    /// Toggle fullscreen.
    Fullscreen,
    /// Print the page.
    Print,
    /// Save the page.
    SavePage,
    /// Pin or unpin the active tab.
    PinTab,
    /// Show the page in reader mode, or leave it.
    ReaderMode,
}

impl Command {
    /// The stable identifier used in persisted overrides.
    pub fn id(self) -> String {
        let name = match self {
            Self::SelectTab(n) => return format!("select-tab-{}", u16::from(n) + 1),
            Self::NewTab => "new-tab",
            Self::CloseTab => "close-tab",
            Self::ReopenClosedTab => "reopen-closed-tab",
            Self::NextTab => "next-tab",
            Self::PreviousTab => "previous-tab",
            Self::TabSearch => "tab-search",
            Self::NewWindow => "new-window",
            Self::NewPrivateWindow => "new-private-window",
            Self::CloseWindow => "close-window",
            Self::Quit => "quit",
            Self::Back => "back",
            Self::Forward => "forward",
            Self::Reload => "reload",
            Self::HardReload => "hard-reload",
            Self::FocusAddress => "focus-address",
            Self::Find => "find",
            Self::FindNext => "find-next",
            Self::FindPrevious => "find-previous",
            Self::ZoomIn => "zoom-in",
            Self::ZoomOut => "zoom-out",
            Self::ZoomReset => "zoom-reset",
            Self::Bookmark => "bookmark",
            Self::ShowBookmarks => "show-bookmarks",
            Self::ShowHistory => "show-history",
            Self::ShowDownloads => "show-downloads",
            Self::OpenSettings => "open-settings",
            Self::DevTools => "devtools",
            Self::ViewSource => "view-source",
            Self::Fullscreen => "fullscreen",
            Self::Print => "print",
            Self::SavePage => "save-page",
            Self::PinTab => "pin-tab",
            Self::ReaderMode => "reader-mode",
        };
        name.to_owned()
    }

    /// The command for an identifier from [`Command::id`].
    pub fn from_id(id: &str) -> Option<Self> {
        if let Some(n) = id.strip_prefix("select-tab-") {
            let n: u8 = n.parse().ok()?;
            return (1..=9).contains(&n).then(|| Self::SelectTab(n - 1));
        }
        Self::SIMPLE.into_iter().find(|c| c.id() == id)
    }

    /// Every command without a parameter.
    pub const SIMPLE: [Self; 33] = [
        Self::NewTab,
        Self::CloseTab,
        Self::ReopenClosedTab,
        Self::NextTab,
        Self::PreviousTab,
        Self::TabSearch,
        Self::NewWindow,
        Self::NewPrivateWindow,
        Self::CloseWindow,
        Self::Quit,
        Self::Back,
        Self::Forward,
        Self::Reload,
        Self::HardReload,
        Self::FocusAddress,
        Self::Find,
        Self::FindNext,
        Self::FindPrevious,
        Self::ZoomIn,
        Self::ZoomOut,
        Self::ZoomReset,
        Self::Bookmark,
        Self::ShowBookmarks,
        Self::ShowHistory,
        Self::ShowDownloads,
        Self::OpenSettings,
        Self::DevTools,
        Self::ViewSource,
        Self::Fullscreen,
        Self::Print,
        Self::SavePage,
        Self::PinTab,
        Self::ReaderMode,
    ];
}

/// Chords that always belong to the browser on this platform: a page never
/// receives them and they stay bound to their default command.
pub fn reserved(platform: Platform) -> Vec<(Chord, Command)> {
    let p = Mods::primary(platform);
    let c = |ch: char, mods: Mods| Chord::new(Key::Char(ch), mods);
    let mut list = vec![
        (c('w', p), Command::CloseTab),
        (c('t', p), Command::NewTab),
        (c('n', p), Command::NewWindow),
        (c('n', p.shift()), Command::NewPrivateWindow),
        (c('w', p.shift()), Command::CloseWindow),
    ];
    match platform {
        Platform::MacOs => list.push((c('q', p), Command::Quit)),
        Platform::Windows | Platform::Linux => {
            list.push((
                Chord::new(Key::F(4), Mods::NONE.alt()),
                Command::CloseWindow,
            ));
            list.push((c('q', p.shift()), Command::Quit));
        }
    }
    list
}

/// Whether a page may receive this chord (as a key event, or through
/// Keyboard Lock). Reserved chords and Escape never reach a page while the
/// browser shows something modal; Escape is decided by the caller, since it
/// depends on fullscreen and prompt state.
pub fn page_may_take(platform: Platform, chord: Chord) -> bool {
    !reserved(platform).iter().any(|(r, _)| *r == chord)
}

/// Why a binding was refused.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BindError {
    /// The chord is reserved for another command.
    Reserved {
        /// The chord.
        chord: Chord,
        /// The command it always runs.
        command: Command,
    },
    /// The chord has no modifier and is a printable character or Space, so
    /// binding it would stop typing in pages and fields.
    Typing(Chord),
}

impl fmt::Display for BindError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Reserved { chord, command } => write!(
                f,
                "{chord} always runs \"{}\"; choose another shortcut",
                command.id()
            ),
            Self::Typing(chord) => write!(
                f,
                "{chord} types text; add Ctrl, Alt or Cmd to the shortcut"
            ),
        }
    }
}

/// The active key bindings.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Keymap {
    platform: Platform,
    bindings: BTreeMap<Chord, Command>,
}

impl Keymap {
    /// The default bindings for a platform.
    pub fn defaults(platform: Platform) -> Self {
        let p = Mods::primary(platform);
        let ctrl = Mods {
            ctrl: true,
            ..Mods::NONE
        };
        let alt = Mods::NONE.alt();
        let c = |ch: char, mods: Mods| Chord::new(Key::Char(ch), mods);
        let mac = platform == Platform::MacOs;
        let mut b: Vec<(Chord, Command)> = reserved(platform);
        b.extend([
            (Chord::new(Key::F(4), ctrl), Command::CloseTab),
            (c('t', p.shift()), Command::ReopenClosedTab),
            (Chord::new(Key::Tab, ctrl), Command::NextTab),
            (Chord::new(Key::Tab, ctrl.shift()), Command::PreviousTab),
            (Chord::new(Key::PageDown, ctrl), Command::NextTab),
            (Chord::new(Key::PageUp, ctrl), Command::PreviousTab),
            (c('a', p.shift()), Command::TabSearch),
            (c('[', p), Command::Back),
            (c(']', p), Command::Forward),
            (Chord::plain(Key::F(5)), Command::Reload),
            (c('r', p), Command::Reload),
            (c('r', p.shift()), Command::HardReload),
            (
                Chord::new(Key::F(5), Mods::NONE.shift()),
                Command::HardReload,
            ),
            (Chord::new(Key::F(5), ctrl), Command::HardReload),
            (c('l', p), Command::FocusAddress),
            (Chord::plain(Key::F(6)), Command::FocusAddress),
            (c('f', p), Command::Find),
            (c('g', p), Command::FindNext),
            (c('g', p.shift()), Command::FindPrevious),
            (Chord::plain(Key::F(3)), Command::FindNext),
            (
                Chord::new(Key::F(3), Mods::NONE.shift()),
                Command::FindPrevious,
            ),
            (c('=', p), Command::ZoomIn),
            (c('+', p), Command::ZoomIn),
            (c('-', p), Command::ZoomOut),
            (c('0', p), Command::ZoomReset),
            (c('d', p), Command::Bookmark),
            (c('p', p), Command::Print),
            (c('s', p), Command::SavePage),
            (c('p', p.alt()), Command::PinTab),
            (c('r', p.alt()), Command::ReaderMode),
        ]);
        for n in 0..9u8 {
            let digit = char::from(b'1' + n);
            b.push((c(digit, p), Command::SelectTab(n)));
            if platform == Platform::Linux {
                b.push((c(digit, alt), Command::SelectTab(n)));
            }
        }
        if mac {
            b.extend([
                (c('b', p.alt()), Command::ShowBookmarks),
                (c('y', p), Command::ShowHistory),
                (c('j', p.shift()), Command::ShowDownloads),
                (c(',', p), Command::OpenSettings),
                (c('i', p.alt()), Command::DevTools),
                (c('u', p.alt()), Command::ViewSource),
                (
                    c(
                        'f',
                        Mods {
                            ctrl: true,
                            meta: true,
                            ..Mods::NONE
                        },
                    ),
                    Command::Fullscreen,
                ),
            ]);
        } else {
            b.extend([
                (Chord::new(Key::Left, alt), Command::Back),
                (Chord::new(Key::Right, alt), Command::Forward),
                (c('d', alt), Command::FocusAddress),
                (c('o', p.shift()), Command::ShowBookmarks),
                (c('h', p), Command::ShowHistory),
                (c('j', p), Command::ShowDownloads),
                (Chord::plain(Key::F(12)), Command::DevTools),
                (c('i', p.shift()), Command::DevTools),
                (c('u', p), Command::ViewSource),
                (c(',', p), Command::OpenSettings),
                (Chord::plain(Key::F(11)), Command::Fullscreen),
            ]);
        }
        Self {
            platform,
            bindings: b.into_iter().collect(),
        }
    }

    /// The platform these bindings are for.
    pub fn platform(&self) -> Platform {
        self.platform
    }

    /// The command for a chord. A punctuation key typed with Shift (`+` is
    /// Shift+`=` on many layouts) also matches its binding without Shift.
    pub fn lookup(&self, chord: Chord) -> Option<Command> {
        let chord = Chord::new(chord.key, chord.mods);
        if let Some(command) = self.bindings.get(&chord) {
            return Some(*command);
        }
        match chord.key {
            Key::Char(c) if chord.mods.shift && !c.is_alphanumeric() => {
                let mods = Mods {
                    shift: false,
                    ..chord.mods
                };
                self.bindings.get(&Chord::new(chord.key, mods)).copied()
            }
            _ => None,
        }
    }

    /// Every chord bound to a command, in a stable order (for menus and
    /// tooltips, which show the first).
    pub fn chords_for(&self, command: Command) -> Vec<Chord> {
        self.bindings
            .iter()
            .filter(|(_, c)| **c == command)
            .map(|(chord, _)| *chord)
            .collect()
    }

    /// Binds a chord, returning the command it ran before, if any.
    pub fn bind(&mut self, chord: Chord, command: Command) -> Result<Option<Command>, BindError> {
        let chord = Chord::new(chord.key, chord.mods);
        let owner = reserved(self.platform)
            .into_iter()
            .find(|(r, _)| *r == chord)
            .map(|(_, owner)| owner);
        if let Some(owner) = owner.filter(|owner| *owner != command) {
            return Err(BindError::Reserved {
                chord,
                command: owner,
            });
        }
        let typing = !chord.mods.ctrl && !chord.mods.alt && !chord.mods.meta;
        if typing && matches!(chord.key, Key::Char(_) | Key::Space) {
            return Err(BindError::Typing(chord));
        }
        Ok(self.bindings.insert(chord, command))
    }

    /// Removes a binding. Reserved chords cannot be unbound.
    pub fn unbind(&mut self, chord: Chord) -> Result<Option<Command>, BindError> {
        let chord = Chord::new(chord.key, chord.mods);
        if let Some((_, command)) = reserved(self.platform)
            .into_iter()
            .find(|(r, _)| *r == chord)
        {
            return Err(BindError::Reserved { chord, command });
        }
        Ok(self.bindings.remove(&chord))
    }

    /// The bindings that differ from the platform defaults, as
    /// `chord = command-id` lines (`chord = none` for a removed default).
    pub fn overrides_text(&self) -> String {
        let defaults = Self::defaults(self.platform);
        let mut out = String::new();
        for (chord, command) in &defaults.bindings {
            if !self.bindings.contains_key(chord) {
                out.push_str(&format!("{chord} = none\n"));
            } else if self.bindings.get(chord) != Some(command) {
                out.push_str(&format!("{chord} = {}\n", self.bindings[chord].id()));
            }
        }
        for (chord, command) in &self.bindings {
            if !defaults.bindings.contains_key(chord) {
                out.push_str(&format!("{chord} = {}\n", command.id()));
            }
        }
        out
    }

    /// Applies override lines from [`Keymap::overrides_text`] to the
    /// defaults. Lines that do not parse or bind are skipped and returned
    /// with the reason, never applied halfway.
    pub fn with_overrides(platform: Platform, text: &str) -> (Self, Vec<(String, String)>) {
        let mut map = Self::defaults(platform);
        let mut rejected = Vec::new();
        for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
            let result = line
                .split_once(" = ")
                .ok_or_else(|| "expected \"chord = command\"".to_owned())
                .and_then(|(chord, command)| {
                    let chord = Chord::parse(chord).map_err(|e| e.to_string())?;
                    if command == "none" {
                        return map.unbind(chord).map(|_| ()).map_err(|e| e.to_string());
                    }
                    let command = Command::from_id(command)
                        .ok_or_else(|| format!("\"{command}\" is not a command"))?;
                    map.bind(chord, command)
                        .map(|_| ())
                        .map_err(|e| e.to_string())
                });
            if let Err(reason) = result {
                rejected.push((line.to_owned(), reason));
            }
        }
        (map, rejected)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chord(text: &str) -> Chord {
        Chord::parse(text).unwrap()
    }

    #[test]
    fn defaults_keep_the_m8_browser_shortcuts() {
        // The shortcuts rustic-cli's browser.rs answers today must mean the
        // same here, so HAR-02 can move the broker onto this keymap.
        let linux = Keymap::defaults(Platform::Linux);
        for (text, command) in [
            ("Ctrl+T", Command::NewTab),
            ("Ctrl+W", Command::CloseTab),
            ("Ctrl+F4", Command::CloseTab),
            ("Ctrl+Tab", Command::NextTab),
            ("Ctrl+Shift+Tab", Command::PreviousTab),
            ("Ctrl+PageDown", Command::NextTab),
            ("Ctrl+PageUp", Command::PreviousTab),
            ("Ctrl+1", Command::SelectTab(0)),
            ("Alt+9", Command::SelectTab(8)),
            ("Alt+Left", Command::Back),
            ("Alt+Right", Command::Forward),
            ("Ctrl+[", Command::Back),
            ("Ctrl+]", Command::Forward),
            ("F5", Command::Reload),
            ("Ctrl+R", Command::Reload),
            ("Ctrl+=", Command::ZoomIn),
            ("Ctrl+Plus", Command::ZoomIn),
            ("Ctrl+-", Command::ZoomOut),
            ("Ctrl+0", Command::ZoomReset),
            ("Ctrl+L", Command::FocusAddress),
            ("Alt+D", Command::FocusAddress),
            ("F6", Command::FocusAddress),
            ("Ctrl+F", Command::Find),
            ("F3", Command::FindNext),
            ("Shift+F3", Command::FindPrevious),
            ("Ctrl+G", Command::FindNext),
            ("Ctrl+Shift+G", Command::FindPrevious),
        ] {
            assert_eq!(linux.lookup(chord(text)), Some(command), "{text}");
        }
        let mac = Keymap::defaults(Platform::MacOs);
        assert_eq!(mac.lookup(chord("Cmd+T")), Some(Command::NewTab));
        assert_eq!(mac.lookup(chord("Ctrl+T")), None);
        assert_eq!(mac.lookup(chord("Alt+1")), None);
        assert_eq!(
            Keymap::defaults(Platform::Windows).lookup(chord("Alt+1")),
            None
        );
    }

    #[test]
    fn shifted_punctuation_matches_its_unshifted_binding() {
        let map = Keymap::defaults(Platform::Windows);
        assert_eq!(map.lookup(chord("Ctrl+Shift+=")), Some(Command::ZoomIn));
        assert_eq!(map.lookup(chord("Ctrl+Shift+Plus")), Some(Command::ZoomIn));
        // Letters keep their shifted meaning.
        assert_eq!(
            map.lookup(chord("Ctrl+Shift+T")),
            Some(Command::ReopenClosedTab)
        );
    }

    #[test]
    fn chord_text_round_trips_and_refuses_nonsense() {
        for text in [
            "Ctrl+Shift+T",
            "Alt+F4",
            "Alt+Meta+I",
            "F12",
            "Ctrl+Plus",
            "Ctrl+Comma",
        ] {
            assert_eq!(chord(text).to_string(), text);
        }
        assert_eq!(chord("cmd+option+i"), chord("Alt+Meta+I"));
        assert_eq!(chord("Ctrl+t"), chord("Ctrl+T"));
        assert_eq!(chord("Cmd+Option+I").label(Platform::MacOs), "Option+Cmd+I");
        assert_eq!(chord("Meta+L").label(Platform::Linux), "Super+L");
        assert_eq!(Chord::parse(" "), Err(ChordError::Empty));
        assert!(matches!(
            Chord::parse("Ctrl+"),
            Err(ChordError::UnknownKey(_))
        ));
        assert!(matches!(
            Chord::parse("Hyper+X"),
            Err(ChordError::UnknownModifier(_))
        ));
        assert!(matches!(
            Chord::parse("Ctrl+Ctrl+X"),
            Err(ChordError::RepeatedModifier(_))
        ));
        assert!(matches!(
            Chord::parse("Ctrl+F25"),
            Err(ChordError::UnknownKey(_))
        ));
        assert!(matches!(
            Chord::parse("Ctrl+ab"),
            Err(ChordError::UnknownKey(_))
        ));
    }

    #[test]
    fn reserved_chords_cannot_be_taken_by_pages_or_rebound() {
        for platform in Platform::ALL {
            let mut map = Keymap::defaults(platform);
            for (chord, command) in reserved(platform) {
                assert_eq!(map.lookup(chord), Some(command), "{platform:?} {chord}");
                assert!(!page_may_take(platform, chord));
                assert!(matches!(
                    map.bind(chord, Command::Print),
                    Err(BindError::Reserved { .. })
                ));
                assert!(map.unbind(chord).is_err());
                assert_eq!(map.bind(chord, command), Ok(Some(command)));
            }
            assert!(page_may_take(platform, chord("Ctrl+B")));
        }
        assert!(!page_may_take(Platform::Windows, chord("Alt+F4")));
        assert!(page_may_take(Platform::MacOs, chord("Alt+F4")));
    }

    #[test]
    fn bindings_that_would_stop_typing_are_refused() {
        let mut map = Keymap::defaults(Platform::Linux);
        assert!(matches!(
            map.bind(chord("K"), Command::Print),
            Err(BindError::Typing(_))
        ));
        assert!(matches!(
            map.bind(chord("Shift+K"), Command::Print),
            Err(BindError::Typing(_))
        ));
        assert!(matches!(
            map.bind(chord("Space"), Command::Print),
            Err(BindError::Typing(_))
        ));
        assert_eq!(map.bind(chord("F9"), Command::Print), Ok(None));
    }

    #[test]
    fn overrides_round_trip_through_text() {
        let mut map = Keymap::defaults(Platform::Linux);
        map.bind(chord("Ctrl+Shift+K"), Command::DevTools).unwrap();
        map.unbind(chord("Ctrl+P")).unwrap();
        map.bind(chord("Ctrl+H"), Command::ShowDownloads).unwrap();
        let text = map.overrides_text();
        let (back, rejected) = Keymap::with_overrides(Platform::Linux, &text);
        assert_eq!(rejected, Vec::new());
        assert_eq!(back, map);
        assert_eq!(Keymap::defaults(Platform::Linux).overrides_text(), "");
    }

    #[test]
    fn bad_override_lines_are_reported_and_skipped() {
        let text = "Ctrl+W = print\nnonsense\nCtrl+K = launch-rockets\nCtrl+K = devtools\n";
        let (map, rejected) = Keymap::with_overrides(Platform::Linux, text);
        assert_eq!(rejected.len(), 3);
        assert_eq!(map.lookup(chord("Ctrl+W")), Some(Command::CloseTab));
        assert_eq!(map.lookup(chord("Ctrl+K")), Some(Command::DevTools));
    }

    #[test]
    fn command_ids_are_unique_and_round_trip() {
        let mut seen = std::collections::BTreeSet::new();
        let all = Command::SIMPLE
            .into_iter()
            .chain((0..9).map(Command::SelectTab));
        for command in all {
            assert!(seen.insert(command.id()), "{command:?}");
            assert_eq!(Command::from_id(&command.id()), Some(command));
        }
        assert_eq!(Command::from_id("select-tab-0"), None);
        assert_eq!(Command::from_id("select-tab-10"), None);
    }

    #[test]
    fn every_command_has_a_default_chord_on_every_platform() {
        // Print, save and quit included: a command reachable only by mouse
        // fails keyboard access (WCAG 2.1.1).
        for platform in Platform::ALL {
            let map = Keymap::defaults(platform);
            for command in Command::SIMPLE {
                assert!(
                    !map.chords_for(command).is_empty(),
                    "{platform:?} {command:?}"
                );
            }
        }
    }
}
