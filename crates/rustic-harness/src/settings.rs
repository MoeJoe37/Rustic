//! The typed settings schema (HARNESS.md §5).
//!
//! Every setting the browser has is one [`Definition`] in [`SCHEMA`]: a
//! dotted key, its section on the settings page, its kind and bounds, its
//! default, and the words the settings page shows. Nothing else in the
//! browser declares a setting, so a setting cannot exist twice with two
//! defaults (the schema test checks keys are unique and every default is
//! valid for its kind).
//!
//! A [`Settings`] value is three layers: the defaults, the user's choices
//! and administrator policy. Policy wins and locks a key; the settings page
//! shows a locked key as managed and [`Settings::set`] refuses it. A user
//! choice equal to the default is not stored, so a later default change
//! reaches users who never changed the setting.
//!
//! The text form is a header line then `key = value` lines. Loading is
//! total: a damaged file yields the defaults for every damaged line plus a
//! [`Recovery`] entry naming what was dropped and why, never an error that
//! leaves the browser without settings. Callers persist the text through
//! `rustic-storage`'s checksummed atomic files.

use std::collections::BTreeMap;
use std::fmt;

/// The settings file's header line.
pub const HEADER: &str = "rustic-settings 1";

/// The policy file's header line.
pub const POLICY_HEADER: &str = "rustic-policy 1";

/// Where a setting appears on the settings page, in page order.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum Section {
    /// Theme, scale and toolbar.
    Appearance,
    /// What opens at start.
    Startup,
    /// The address field's search.
    Search,
    /// Cookies, fingerprinting, HTTPS.
    Privacy,
    /// Content blocking (the uBO port).
    Shields,
    /// Default site permissions.
    Permissions,
    /// Where files go.
    Downloads,
    /// Tab behaviour and memory.
    Tabs,
    /// Motion, focus, text size.
    Accessibility,
    /// Interface and content languages.
    Languages,
    /// Everything else.
    Advanced,
}

impl Section {
    /// The heading on the settings page.
    pub const fn title(self) -> &'static str {
        match self {
            Self::Appearance => "Appearance",
            Self::Startup => "On startup",
            Self::Search => "Search",
            Self::Privacy => "Privacy and security",
            Self::Shields => "Shields",
            Self::Permissions => "Site permissions",
            Self::Downloads => "Downloads",
            Self::Tabs => "Tabs",
            Self::Accessibility => "Accessibility",
            Self::Languages => "Languages",
            Self::Advanced => "Advanced",
        }
    }
}

/// What values a setting takes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    /// On or off.
    Bool,
    /// One of these words.
    Choice(&'static [&'static str]),
    /// A whole number in this inclusive range.
    Integer {
        /// The smallest value.
        min: i64,
        /// The largest value.
        max: i64,
    },
    /// Free text: at most this many characters, no control characters, no
    /// surrounding whitespace.
    Text {
        /// Most characters allowed.
        max_chars: usize,
    },
}

/// A setting's default.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Initial {
    /// For [`Kind::Bool`].
    Bool(bool),
    /// For [`Kind::Choice`] and [`Kind::Text`].
    Text(&'static str),
    /// For [`Kind::Integer`].
    Integer(i64),
}

/// A setting's value.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Value {
    /// On or off.
    Bool(bool),
    /// A choice or text.
    Text(String),
    /// A number.
    Integer(i64),
}

impl From<Initial> for Value {
    fn from(value: Initial) -> Self {
        match value {
            Initial::Bool(b) => Self::Bool(b),
            Initial::Text(t) => Self::Text(t.to_owned()),
            Initial::Integer(i) => Self::Integer(i),
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bool(b) => write!(f, "{b}"),
            Self::Text(t) => f.write_str(t),
            Self::Integer(i) => write!(f, "{i}"),
        }
    }
}

/// One setting.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Definition {
    /// The dotted key, `section.name`.
    pub key: &'static str,
    /// Where it appears.
    pub section: Section,
    /// The values it takes.
    pub kind: Kind,
    /// Its value until someone changes it.
    pub default: Initial,
    /// The settings page label, in sentence case.
    pub label: &'static str,
    /// One plain sentence saying what it does.
    pub help: &'static str,
}

impl Definition {
    /// Parses and validates a value in its text form.
    pub fn parse(&self, text: &str) -> Result<Value, Invalid> {
        match self.kind {
            Kind::Bool => match text {
                "true" => Ok(Value::Bool(true)),
                "false" => Ok(Value::Bool(false)),
                _ => Err(Invalid::NotBool),
            },
            Kind::Choice(choices) => choices
                .iter()
                .find(|c| **c == text)
                .map(|c| Value::Text((*c).to_owned()))
                .ok_or(Invalid::NotAChoice(choices)),
            Kind::Integer { min, max } => {
                let n: i64 = text.parse().map_err(|_| Invalid::NotInteger)?;
                if (min..=max).contains(&n) {
                    Ok(Value::Integer(n))
                } else {
                    Err(Invalid::OutOfRange { min, max })
                }
            }
            Kind::Text { max_chars } => {
                if text.chars().count() > max_chars {
                    Err(Invalid::TooLong { max_chars })
                } else if text.chars().any(char::is_control) {
                    Err(Invalid::ControlCharacter)
                } else if text.trim() != text {
                    Err(Invalid::SurroundingSpace)
                } else {
                    Ok(Value::Text(text.to_owned()))
                }
            }
        }
    }

    fn default_value(&self) -> Value {
        self.default.into()
    }
}

/// Why a value was refused, in words the settings page shows.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Invalid {
    /// A switch got something other than `true` or `false`.
    NotBool,
    /// Not one of the choices.
    NotAChoice(&'static [&'static str]),
    /// Not a whole number.
    NotInteger,
    /// Outside the range.
    OutOfRange {
        /// Smallest allowed.
        min: i64,
        /// Largest allowed.
        max: i64,
    },
    /// Longer than allowed.
    TooLong {
        /// Most characters allowed.
        max_chars: usize,
    },
    /// Contains a line break or other control character.
    ControlCharacter,
    /// Starts or ends with whitespace.
    SurroundingSpace,
}

impl fmt::Display for Invalid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotBool => f.write_str("use true or false"),
            Self::NotAChoice(choices) => write!(f, "choose one of: {}", choices.join(", ")),
            Self::NotInteger => f.write_str("enter a whole number"),
            Self::OutOfRange { min, max } => write!(f, "enter a number from {min} to {max}"),
            Self::TooLong { max_chars } => write!(f, "use at most {max_chars} characters"),
            Self::ControlCharacter => f.write_str("remove line breaks and tabs"),
            Self::SurroundingSpace => f.write_str("remove the spaces at the start or end"),
        }
    }
}

/// Why [`Settings::set`] refused a change.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SetError {
    /// No such setting.
    Unknown(String),
    /// Administrator policy sets this key.
    Locked(&'static str),
    /// The value is not valid for the setting.
    Invalid(&'static str, Invalid),
}

impl fmt::Display for SetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown(key) => write!(f, "there is no setting called {key}"),
            Self::Locked(key) => write!(f, "{key} is managed by your administrator"),
            Self::Invalid(key, why) => write!(f, "{key}: {why}"),
        }
    }
}

/// A line of a settings or policy file that was not applied.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Recovery {
    /// The first line was not the expected header; nothing was read.
    Header(String),
    /// A line without ` = `.
    Malformed(usize),
    /// A key the schema does not have (removed, or from a newer version).
    UnknownKey(usize, String),
    /// A value the setting does not accept.
    InvalidValue(usize, &'static str, Invalid),
    /// The key appeared before; the first value was kept.
    Duplicate(usize, &'static str),
}

const THEMES: &[&str] = &["system", "light", "dark", "high-contrast"];
const ENGINES: &[&str] = &[
    "duckduckgo",
    "brave",
    "startpage",
    "mojeek",
    "ecosia",
    "google",
    "bing",
];
const ASK_BLOCK: &[&str] = &["ask", "block"];

/// Every setting, grouped by section in page order.
pub const SCHEMA: &[Definition] = &[
    Definition {
        key: "appearance.theme",
        section: Section::Appearance,
        kind: Kind::Choice(THEMES),
        default: Initial::Text("system"),
        label: "Theme",
        help: "Follow the system, or always use light, dark or high contrast.",
    },
    Definition {
        key: "appearance.ui_scale",
        section: Section::Appearance,
        kind: Kind::Integer { min: 50, max: 300 },
        default: Initial::Integer(100),
        label: "Interface size",
        help: "Scales tabs, toolbar and menus, in percent. Page zoom is separate.",
    },
    Definition {
        key: "appearance.bookmarks_bar",
        section: Section::Appearance,
        kind: Kind::Bool,
        default: Initial::Bool(false),
        label: "Show bookmarks bar",
        help: "Shows your bookmarks bar under the toolbar.",
    },
    Definition {
        key: "appearance.home_button",
        section: Section::Appearance,
        kind: Kind::Bool,
        default: Initial::Bool(false),
        label: "Show home button",
        help: "Adds a button that opens your home page.",
    },
    Definition {
        key: "startup.open",
        section: Section::Startup,
        kind: Kind::Choice(&["restore", "new-tab", "home"]),
        default: Initial::Text("restore"),
        label: "When Rustic starts",
        help: "Reopen the tabs from last time, open a new tab, or open your home page.",
    },
    Definition {
        key: "startup.home_page",
        section: Section::Startup,
        kind: Kind::Text { max_chars: 2048 },
        default: Initial::Text("rustic://newtab"),
        label: "Home page",
        help: "The page the home button and start-up option open.",
    },
    Definition {
        key: "search.engine",
        section: Section::Search,
        kind: Kind::Choice(ENGINES),
        default: Initial::Text("duckduckgo"),
        label: "Search engine",
        help: "Searches typed in the address bar go here. You choose it on first run.",
    },
    Definition {
        key: "search.remote_suggestions",
        section: Section::Search,
        kind: Kind::Bool,
        default: Initial::Bool(false),
        label: "Suggestions from your search engine",
        help: "Sends what you type to your search engine as you type it.",
    },
    Definition {
        key: "search.local_suggestions",
        section: Section::Search,
        kind: Kind::Bool,
        default: Initial::Bool(true),
        label: "Suggestions from this device",
        help: "Suggests open tabs, bookmarks and history. Nothing leaves your device.",
    },
    Definition {
        key: "privacy.https_only",
        section: Section::Privacy,
        kind: Kind::Bool,
        default: Initial::Bool(true),
        label: "Always use secure connections",
        help: "Upgrades sites to HTTPS and asks before loading a site that has none.",
    },
    Definition {
        key: "privacy.third_party_cookies",
        section: Section::Privacy,
        kind: Kind::Choice(&["block", "partition"]),
        default: Initial::Text("block"),
        label: "Third-party cookies",
        help: "Block them, or keep them separate for each site you visit.",
    },
    Definition {
        key: "privacy.fingerprinting",
        section: Section::Privacy,
        kind: Kind::Choice(&["strict", "standard"]),
        default: Initial::Text("standard"),
        label: "Fingerprinting protection",
        help: "Makes your browser harder to tell apart. Strict can break some sites.",
    },
    Definition {
        key: "privacy.global_privacy_control",
        section: Section::Privacy,
        kind: Kind::Bool,
        default: Initial::Bool(true),
        label: "Send Global Privacy Control",
        help: "Tells sites not to sell or share your data.",
    },
    Definition {
        key: "privacy.clear_on_exit",
        section: Section::Privacy,
        kind: Kind::Bool,
        default: Initial::Bool(false),
        label: "Clear browsing data on exit",
        help: "Deletes history, cookies and site data every time you quit.",
    },
    Definition {
        key: "shields.blocking",
        section: Section::Shields,
        kind: Kind::Choice(&["aggressive", "standard", "off"]),
        default: Initial::Text("standard"),
        label: "Block ads and trackers",
        help: "How much content blocking applies to sites without their own setting.",
    },
    Definition {
        key: "shields.block_scripts",
        section: Section::Shields,
        kind: Kind::Bool,
        default: Initial::Bool(false),
        label: "Block scripts",
        help: "Stops all scripts on sites without their own setting. Many sites break.",
    },
    Definition {
        key: "permissions.camera",
        section: Section::Permissions,
        kind: Kind::Choice(ASK_BLOCK),
        default: Initial::Text("ask"),
        label: "Camera",
        help: "Whether sites can ask to use your camera.",
    },
    Definition {
        key: "permissions.microphone",
        section: Section::Permissions,
        kind: Kind::Choice(ASK_BLOCK),
        default: Initial::Text("ask"),
        label: "Microphone",
        help: "Whether sites can ask to use your microphone.",
    },
    Definition {
        key: "permissions.location",
        section: Section::Permissions,
        kind: Kind::Choice(ASK_BLOCK),
        default: Initial::Text("ask"),
        label: "Location",
        help: "Whether sites can ask for your location.",
    },
    Definition {
        key: "permissions.notifications",
        section: Section::Permissions,
        kind: Kind::Choice(&["ask", "quiet", "block"]),
        default: Initial::Text("quiet"),
        label: "Notifications",
        help: "Quiet shows requests in the address bar instead of a prompt.",
    },
    Definition {
        key: "permissions.auto_revoke_days",
        section: Section::Permissions,
        kind: Kind::Integer { min: 0, max: 365 },
        default: Initial::Integer(90),
        label: "Remove permissions from unused sites",
        help: "Days without a visit before a site's permissions are removed. 0 keeps them.",
    },
    Definition {
        key: "downloads.ask_where",
        section: Section::Downloads,
        kind: Kind::Bool,
        default: Initial::Bool(false),
        label: "Ask where to save each file",
        help: "Shows a save dialog for every download.",
    },
    Definition {
        key: "downloads.directory",
        section: Section::Downloads,
        kind: Kind::Text { max_chars: 4096 },
        default: Initial::Text(""),
        label: "Download folder",
        help: "Leave empty to use your system's Downloads folder.",
    },
    Definition {
        key: "tabs.live_pages",
        section: Section::Tabs,
        kind: Kind::Integer { min: 1, max: 64 },
        default: Initial::Integer(6),
        label: "Tabs kept running",
        help: "Background tabs beyond this many are paused and reload when you return.",
    },
    Definition {
        key: "tabs.close_window_with_last_tab",
        section: Section::Tabs,
        kind: Kind::Bool,
        default: Initial::Bool(true),
        label: "Close the window with its last tab",
        help: "Closing the last tab closes the window instead of opening a new tab.",
    },
    Definition {
        key: "accessibility.reduced_motion",
        section: Section::Accessibility,
        kind: Kind::Choice(&["system", "reduce", "allow"]),
        default: Initial::Text("system"),
        label: "Reduce motion",
        help: "Turns off animation in the browser interface.",
    },
    Definition {
        key: "accessibility.always_show_focus",
        section: Section::Accessibility,
        kind: Kind::Bool,
        default: Initial::Bool(false),
        label: "Always show focus rings",
        help: "Shows the focus ring after mouse clicks too, not only for the keyboard.",
    },
    Definition {
        key: "accessibility.minimum_font_size",
        section: Section::Accessibility,
        kind: Kind::Integer { min: 0, max: 72 },
        default: Initial::Integer(0),
        label: "Minimum font size",
        help: "No page text is drawn smaller than this, in pixels. 0 means no minimum.",
    },
    Definition {
        key: "accessibility.caret_browsing",
        section: Section::Accessibility,
        kind: Kind::Bool,
        default: Initial::Bool(false),
        label: "Navigate pages with a text cursor",
        help: "Move through page text with the arrow keys. F7 turns it on and off.",
    },
    Definition {
        key: "languages.interface",
        section: Section::Languages,
        kind: Kind::Text { max_chars: 35 },
        default: Initial::Text("system"),
        label: "Interface language",
        help: "A language tag such as en-GB, or system to follow your device.",
    },
    Definition {
        key: "languages.content",
        section: Section::Languages,
        kind: Kind::Text { max_chars: 256 },
        default: Initial::Text("system"),
        label: "Preferred page languages",
        help: "Comma-separated language tags sent to sites, most preferred first.",
    },
    Definition {
        key: "advanced.gpu",
        section: Section::Advanced,
        kind: Kind::Bool,
        default: Initial::Bool(true),
        label: "Use the graphics processor",
        help: "Draws pages with the GPU when one works; turn off if pages flicker.",
    },
    Definition {
        key: "advanced.devtools",
        section: Section::Advanced,
        kind: Kind::Bool,
        default: Initial::Bool(true),
        label: "Developer tools",
        help: "Allows opening developer tools. Remote debugging stays off.",
    },
];

/// The definition for a key.
pub fn definition(key: &str) -> Option<&'static Definition> {
    SCHEMA.iter().find(|d| d.key == key)
}

/// Settings whose key, label or help contains every word of the query,
/// ignoring case, in schema order (the settings page's search box).
pub fn search(query: &str) -> Vec<&'static Definition> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    SCHEMA
        .iter()
        .filter(|d| {
            let haystack =
                format!("{} {} {} {}", d.key, d.section.title(), d.label, d.help).to_lowercase();
            words.iter().all(|w| haystack.contains(w.as_str()))
        })
        .collect()
}

/// Defaults, user choices and policy.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Settings {
    user: BTreeMap<&'static str, Value>,
    policy: BTreeMap<&'static str, Value>,
}

impl Settings {
    /// Every setting at its default.
    pub fn new() -> Self {
        Self::default()
    }

    /// The effective value: policy, else the user's, else the default.
    /// `None` only for a key the schema does not have.
    pub fn get(&self, key: &str) -> Option<Value> {
        let def = definition(key)?;
        Some(
            self.policy
                .get(def.key)
                .or_else(|| self.user.get(def.key))
                .cloned()
                .unwrap_or_else(|| def.default_value()),
        )
    }

    /// A switch's effective value.
    pub fn bool(&self, key: &str) -> Option<bool> {
        match self.get(key)? {
            Value::Bool(b) => Some(b),
            _ => None,
        }
    }

    /// A choice's or text setting's effective value.
    pub fn text(&self, key: &str) -> Option<String> {
        match self.get(key)? {
            Value::Text(t) => Some(t),
            _ => None,
        }
    }

    /// A number's effective value.
    pub fn integer(&self, key: &str) -> Option<i64> {
        match self.get(key)? {
            Value::Integer(i) => Some(i),
            _ => None,
        }
    }

    /// Whether policy sets this key.
    pub fn is_locked(&self, key: &str) -> bool {
        self.policy.contains_key(key)
    }

    /// Whether the user changed this key from its default.
    pub fn is_changed(&self, key: &str) -> bool {
        self.user.contains_key(key)
    }

    /// Sets the user's value from its text form. Nothing changes unless it
    /// is valid; setting the default value clears the user's choice.
    pub fn set(&mut self, key: &str, text: &str) -> Result<(), SetError> {
        let def = definition(key).ok_or_else(|| SetError::Unknown(key.to_owned()))?;
        if self.is_locked(def.key) {
            return Err(SetError::Locked(def.key));
        }
        let value = def.parse(text).map_err(|e| SetError::Invalid(def.key, e))?;
        if value == def.default_value() {
            self.user.remove(def.key);
        } else {
            self.user.insert(def.key, value);
        }
        Ok(())
    }

    /// Returns the user's choice for a key to the default.
    pub fn reset(&mut self, key: &str) -> Result<(), SetError> {
        let def = definition(key).ok_or_else(|| SetError::Unknown(key.to_owned()))?;
        if self.is_locked(def.key) {
            return Err(SetError::Locked(def.key));
        }
        self.user.remove(def.key);
        Ok(())
    }

    /// The user's choices as text (policy is never written back).
    pub fn to_text(&self) -> String {
        let mut out = String::from(HEADER);
        out.push('\n');
        for def in SCHEMA {
            if let Some(value) = self.user.get(def.key) {
                out.push_str(&format!("{} = {value}\n", def.key));
            }
        }
        out
    }

    /// Reads the user's choices; see the module docs for recovery.
    pub fn from_text(text: &str) -> (Self, Vec<Recovery>) {
        let (user, recovered) = read_layer(text, HEADER);
        (
            Self {
                user,
                policy: BTreeMap::new(),
            },
            recovered,
        )
    }

    /// Replaces the policy layer from a policy file. User choices for keys
    /// that policy now sets are kept underneath and return if the policy is
    /// lifted.
    pub fn apply_policy(&mut self, text: &str) -> Vec<Recovery> {
        let (policy, recovered) = read_layer(text, POLICY_HEADER);
        self.policy = policy;
        recovered
    }
}

fn read_layer(text: &str, header: &str) -> (BTreeMap<&'static str, Value>, Vec<Recovery>) {
    let mut values = BTreeMap::new();
    let mut recovered = Vec::new();
    let mut lines = text.lines().enumerate();
    match lines.next() {
        Some((_, first)) if first.trim_end() == header => {}
        Some((_, first)) => {
            recovered.push(Recovery::Header(first.chars().take(64).collect()));
            return (values, recovered);
        }
        None => return (values, recovered),
    }
    for (index, line) in lines {
        let number = index + 1;
        if line.trim().is_empty() {
            continue;
        }
        let Some((key, value)) = line.split_once(" = ") else {
            recovered.push(Recovery::Malformed(number));
            continue;
        };
        let Some(def) = definition(key) else {
            recovered.push(Recovery::UnknownKey(number, key.chars().take(64).collect()));
            continue;
        };
        if values.contains_key(def.key) {
            recovered.push(Recovery::Duplicate(number, def.key));
            continue;
        }
        match def.parse(value) {
            Ok(value) => {
                values.insert(def.key, value);
            }
            Err(why) => recovered.push(Recovery::InvalidValue(number, def.key, why)),
        }
    }
    (values, recovered)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_schema_is_consistent() {
        let mut keys = std::collections::BTreeSet::new();
        let mut last_section = Section::Appearance;
        for def in SCHEMA {
            assert!(keys.insert(def.key), "duplicate {}", def.key);
            assert!(
                def.section >= last_section,
                "{} out of section order",
                def.key
            );
            last_section = def.section;
            let prefix = def.key.split('.').next().unwrap();
            assert_eq!(
                prefix,
                format!("{:?}", def.section).to_lowercase(),
                "{} is not under its section",
                def.key
            );
            assert_eq!(
                def.parse(&def.default_value().to_string()),
                Ok(def.default_value()),
                "{} default is invalid",
                def.key
            );
            if let Kind::Choice(choices) = def.kind {
                let unique: std::collections::BTreeSet<_> = choices.iter().collect();
                assert_eq!(unique.len(), choices.len(), "{}", def.key);
            }
            assert!(
                !def.label.is_empty() && def.help.ends_with('.'),
                "{}",
                def.key
            );
            assert!(!def.label.contains("..."), "{}", def.key);
        }
    }

    #[test]
    fn values_are_validated_before_anything_changes() {
        let mut s = Settings::new();
        assert_eq!(s.text("appearance.theme").as_deref(), Some("system"));
        s.set("appearance.theme", "dark").unwrap();
        assert_eq!(s.text("appearance.theme").as_deref(), Some("dark"));
        assert!(matches!(
            s.set("appearance.theme", "purple"),
            Err(SetError::Invalid(_, Invalid::NotAChoice(_)))
        ));
        assert_eq!(s.text("appearance.theme").as_deref(), Some("dark"));
        assert_eq!(
            s.set("appearance.ui_scale", "301"),
            Err(SetError::Invalid(
                "appearance.ui_scale",
                Invalid::OutOfRange { min: 50, max: 300 }
            ))
        );
        assert_eq!(
            s.set("appearance.ui_scale", "1e3"),
            Err(SetError::Invalid(
                "appearance.ui_scale",
                Invalid::NotInteger
            ))
        );
        assert_eq!(
            s.set("startup.home_page", "a\nb"),
            Err(SetError::Invalid(
                "startup.home_page",
                Invalid::ControlCharacter
            ))
        );
        assert_eq!(
            s.set("startup.home_page", " x"),
            Err(SetError::Invalid(
                "startup.home_page",
                Invalid::SurroundingSpace
            ))
        );
        let long = "é".repeat(36);
        assert_eq!(
            s.set("languages.interface", &long),
            Err(SetError::Invalid(
                "languages.interface",
                Invalid::TooLong { max_chars: 35 }
            ))
        );
        assert_eq!(s.set("languages.interface", &long[..70]), Ok(()));
        assert_eq!(s.set("nope", "1"), Err(SetError::Unknown("nope".into())));
        assert_eq!(s.get("nope"), None);
    }

    #[test]
    fn choosing_the_default_clears_the_override() {
        let mut s = Settings::new();
        s.set("privacy.https_only", "false").unwrap();
        assert!(s.is_changed("privacy.https_only"));
        s.set("privacy.https_only", "true").unwrap();
        assert!(!s.is_changed("privacy.https_only"));
        assert_eq!(s.to_text(), format!("{HEADER}\n"));
    }

    #[test]
    fn text_round_trips() {
        let mut s = Settings::new();
        s.set("appearance.theme", "high-contrast").unwrap();
        s.set("tabs.live_pages", "12").unwrap();
        s.set("downloads.directory", "/home/a b/Downloads").unwrap();
        s.set("search.remote_suggestions", "true").unwrap();
        let (back, recovered) = Settings::from_text(&s.to_text());
        assert_eq!(recovered, Vec::new());
        assert_eq!(back, s);
    }

    #[test]
    fn damaged_files_recover_line_by_line() {
        let text = format!(
            "{HEADER}\nappearance.theme = dark\nbroken line\nold.key = 1\n\
             tabs.live_pages = 900\nappearance.theme = light\n"
        );
        let (s, recovered) = Settings::from_text(&text);
        assert_eq!(s.text("appearance.theme").as_deref(), Some("dark"));
        assert_eq!(s.integer("tabs.live_pages"), Some(6));
        assert_eq!(
            recovered,
            vec![
                Recovery::Malformed(3),
                Recovery::UnknownKey(4, "old.key".into()),
                Recovery::InvalidValue(
                    5,
                    "tabs.live_pages",
                    Invalid::OutOfRange { min: 1, max: 64 }
                ),
                Recovery::Duplicate(6, "appearance.theme"),
            ]
        );
        let (s, recovered) = Settings::from_text("garbage\nappearance.theme = dark\n");
        assert_eq!(s, Settings::new());
        assert_eq!(recovered, vec![Recovery::Header("garbage".into())]);
        assert_eq!(Settings::from_text(""), (Settings::new(), Vec::new()));
    }

    #[test]
    fn policy_wins_locks_and_lifts() {
        let mut s = Settings::new();
        s.set("privacy.https_only", "false").unwrap();
        let recovered = s.apply_policy(&format!(
            "{POLICY_HEADER}\nprivacy.https_only = true\nadvanced.devtools = false\n"
        ));
        assert_eq!(recovered, Vec::new());
        assert_eq!(s.bool("privacy.https_only"), Some(true));
        assert!(s.is_locked("advanced.devtools"));
        assert_eq!(
            s.set("advanced.devtools", "true"),
            Err(SetError::Locked("advanced.devtools"))
        );
        assert_eq!(
            s.reset("privacy.https_only"),
            Err(SetError::Locked("privacy.https_only"))
        );
        // Policy is never written into the user's file.
        assert_eq!(
            s.to_text(),
            format!("{HEADER}\nprivacy.https_only = false\n")
        );
        s.apply_policy(&format!("{POLICY_HEADER}\n"));
        assert_eq!(s.bool("privacy.https_only"), Some(false));
        // A user file is not a policy file.
        let recovered = s.apply_policy(&format!("{HEADER}\nadvanced.devtools = false\n"));
        assert_eq!(recovered.len(), 1);
        assert!(!s.is_locked("advanced.devtools"));
    }

    #[test]
    fn privacy_defaults_send_nothing_extra() {
        let s = Settings::new();
        assert_eq!(s.bool("search.remote_suggestions"), Some(false));
        assert_eq!(s.bool("privacy.https_only"), Some(true));
        assert_eq!(
            s.text("privacy.third_party_cookies").as_deref(),
            Some("block")
        );
        assert_eq!(s.bool("privacy.global_privacy_control"), Some(true));
        assert_eq!(s.text("shields.blocking").as_deref(), Some("standard"));
    }

    #[test]
    fn search_matches_every_word() {
        let keys: Vec<_> = search("cookies").iter().map(|d| d.key).collect();
        assert_eq!(
            keys,
            ["privacy.third_party_cookies", "privacy.clear_on_exit"]
        );
        let keys: Vec<_> = search("CAMERA ask").iter().map(|d| d.key).collect();
        assert_eq!(keys, ["permissions.camera"]);
        assert_eq!(search("").len(), SCHEMA.len());
        assert!(search("zzz").is_empty());
    }
}
