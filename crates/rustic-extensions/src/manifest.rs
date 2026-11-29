//! The Rustic Manifest V2 schema (EXT-01).
//!
//! A manifest is `manifest.json` at the package root: `manifest_version: 2`
//! plus a required `rustic` section that names the API version and the
//! oldest host version the package runs on. Every supported field is
//! validated; fields Rustic knows but does not support are rejected by name
//! ([`ManifestError::UnsupportedField`]) instead of being silently ignored,
//! and unknown fields are reported as warnings so authors see typos.

use rustic_devtools::json::Value;

use crate::pattern::{Glob, MatchPattern};
use crate::permissions::{ApiPermission, PermissionSet};

/// The only manifest version.
pub const MANIFEST_VERSION: u64 = 2;
/// The `rustic.*` API version this host implements.
pub const API_VERSION: u64 = 1;
/// This host's version, compared with `rustic.min_host_version`.
pub const HOST_VERSION: Version = Version([0, 9, 0, 0]);
/// Largest `manifest.json` accepted, in bytes.
pub const MAX_MANIFEST_BYTES: usize = 1 << 20;
/// Most content-script entries.
pub const MAX_CONTENT_SCRIPTS: usize = 256;
/// Most entries in any one list (permissions, matches, files).
pub const MAX_LIST_ITEMS: usize = 1024;

/// Fields that other browsers define and Rustic deliberately does not
/// support: a manifest using one is refused, never half-loaded.
pub const UNSUPPORTED_FIELDS: &[&str] = &[
    "chrome_url_overrides",
    "chrome_settings_overrides",
    "devtools_page",
    "externally_connectable",
    "file_browser_handlers",
    "input_components",
    "key",
    "nacl_modules",
    "oauth2",
    "omnibox",
    "plugins",
    "sandbox",
    "storage",
    "tts_engine",
    "update_url",
];

/// Fields this schema reads.
const KNOWN_FIELDS: &[&str] = &[
    "manifest_version",
    "name",
    "short_name",
    "version",
    "version_name",
    "description",
    "author",
    "homepage_url",
    "icons",
    "rustic",
    "permissions",
    "optional_permissions",
    "background",
    "content_scripts",
    "browser_action",
    "page_action",
    "options_ui",
    "options_page",
    "web_accessible_resources",
    "content_security_policy",
    "incognito",
    "minimum_chrome_version",
];

/// A dotted version of one to four integers below 65536.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Version(pub [u16; 4]);

impl Version {
    /// Parse `1`, `1.2`, `1.2.3` or `1.2.3.4` (no leading zeros except `0`).
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = [0u16; 4];
        let mut count = 0;
        for (index, part) in text.split('.').enumerate() {
            if index == 4 || part.is_empty() || part.len() > 5 {
                return None;
            }
            if part.len() > 1 && part.starts_with('0') || !part.bytes().all(|b| b.is_ascii_digit())
            {
                return None;
            }
            parts[index] = part.parse().ok()?;
            count = index + 1;
        }
        if count == 0 {
            return None;
        }
        Some(Self(parts))
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let [a, b, c, d] = self.0;
        write!(formatter, "{a}.{b}.{c}.{d}")
    }
}

/// When a content script runs.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RunAt {
    /// Before any page script, once the document element exists.
    DocumentStart,
    /// After parsing, before subresources finish (`DOMContentLoaded`).
    DocumentEnd,
    /// After `document_end`, once the page is idle (the default).
    #[default]
    DocumentIdle,
}

/// A `content_scripts` entry.
#[derive(Clone, Debug)]
pub struct ContentScript {
    /// Pages the entry applies to.
    pub matches: Vec<MatchPattern>,
    /// Pages it never applies to.
    pub exclude_matches: Vec<MatchPattern>,
    /// Optional URL globs that must also match (any of them).
    pub include_globs: Vec<Glob>,
    /// URL globs that exclude a page.
    pub exclude_globs: Vec<Glob>,
    /// Scripts, run in order in the extension's isolated world.
    pub js: Vec<String>,
    /// Style sheets, inserted as user-origin sheets.
    pub css: Vec<String>,
    /// When to run.
    pub run_at: RunAt,
    /// Whether to run in every frame, not only the top frame.
    pub all_frames: bool,
    /// Whether to run in `about:blank` frames whose parent matches.
    pub match_about_blank: bool,
}

impl ContentScript {
    /// Whether the entry applies to a document at `url`.
    pub fn applies_to(&self, url: &rustic_url::Url, top_frame: bool) -> bool {
        if !top_frame && !self.all_frames {
            return false;
        }
        let text = url.serialize_without_fragment();
        self.matches.iter().any(|pattern| pattern.matches(url))
            && !self
                .exclude_matches
                .iter()
                .any(|pattern| pattern.matches(url))
            && (self.include_globs.is_empty()
                || self.include_globs.iter().any(|glob| glob.matches(&text)))
            && !self.exclude_globs.iter().any(|glob| glob.matches(&text))
    }
}

/// The `background` section.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Background {
    /// Scripts the host wraps in a generated background page.
    Scripts {
        /// The scripts, in order.
        scripts: Vec<String>,
        /// Whether the page stays loaded (`true`) or is an event page.
        persistent: bool,
    },
    /// An HTML background page in the package.
    Page {
        /// The page's package path.
        page: String,
        /// Whether the page stays loaded (`true`) or is an event page.
        persistent: bool,
    },
}

impl Background {
    /// Whether the page is persistent rather than an event page.
    pub fn persistent(&self) -> bool {
        match self {
            Self::Scripts { persistent, .. } | Self::Page { persistent, .. } => *persistent,
        }
    }
}

/// Which of `browser_action` and `page_action`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ActionKind {
    /// Shown in the toolbar for every tab.
    Browser,
    /// Shown for tabs where the extension enables it.
    Page,
}

/// A `browser_action` or `page_action` section.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Action {
    /// Which kind.
    pub kind: ActionKind,
    /// The default tooltip.
    pub default_title: Option<String>,
    /// The default popup page.
    pub default_popup: Option<String>,
    /// The default icon path.
    pub default_icon: Option<String>,
}

/// The `options_ui`/`options_page` section.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OptionsPage {
    /// The page's package path.
    pub page: String,
    /// Whether it opens in a tab rather than embedded in the extension manager.
    pub open_in_tab: bool,
}

/// How an extension behaves in private sessions.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Incognito {
    /// One background shared by normal and private sessions (events are
    /// labelled private).
    #[default]
    Spanning,
    /// A separate background for private sessions.
    Split,
    /// Never runs in private sessions.
    NotAllowed,
}

/// A validated manifest.
#[derive(Clone, Debug)]
pub struct Manifest {
    /// Display name.
    pub name: String,
    /// Short name, if given.
    pub short_name: Option<String>,
    /// The package version.
    pub version: Version,
    /// The description.
    pub description: Option<String>,
    /// The declared extension ID (`rustic.id`), checked against the key.
    pub declared_id: Option<String>,
    /// The API version the package was written for.
    pub api_version: u64,
    /// The oldest host version the package runs on.
    pub min_host_version: Version,
    /// Required permissions (granted at install).
    pub permissions: PermissionSet,
    /// Optional permissions (requested at run time).
    pub optional_permissions: PermissionSet,
    /// The background page, if any.
    pub background: Option<Background>,
    /// Content scripts.
    pub content_scripts: Vec<ContentScript>,
    /// The toolbar action.
    pub action: Option<Action>,
    /// The options page.
    pub options: Option<OptionsPage>,
    /// Package paths pages may load (`*` globs).
    pub web_accessible_resources: Vec<Glob>,
    /// The extension pages' Content-Security-Policy.
    pub content_security_policy: String,
    /// Private-session behavior.
    pub incognito: Incognito,
    /// Unknown fields (warnings, not errors).
    pub warnings: Vec<String>,
}

/// The default extension-page policy: no remote script, no `eval`, no
/// plugins.
pub const DEFAULT_CSP: &str = "script-src 'self'; object-src 'self'";

/// Why a manifest is refused.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ManifestError {
    /// Not JSON, nested too deeply or too large.
    Json(String),
    /// The top level is not an object.
    NotAnObject,
    /// `manifest_version` is missing or not 2.
    ManifestVersion,
    /// The `rustic` section is missing or invalid.
    RusticSection(&'static str),
    /// The package needs a newer API or host.
    NeedsNewerHost,
    /// A required field is missing.
    Missing(&'static str),
    /// A field has the wrong type or an invalid value.
    Invalid(String),
    /// A field Rustic deliberately does not support.
    UnsupportedField(String),
    /// A permission Rustic does not grant to extensions.
    UnsupportedPermission(String),
    /// A list is longer than its limit.
    TooMany(&'static str),
    /// An extension page policy allows remote code, inline script or `eval`.
    UnsafePolicy(String),
}

impl std::fmt::Display for ManifestError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Json(error) => write!(formatter, "manifest is not valid JSON: {error}"),
            Self::NotAnObject => formatter.write_str("manifest is not a JSON object"),
            Self::ManifestVersion => formatter.write_str("manifest_version must be 2"),
            Self::RusticSection(why) => write!(formatter, "invalid rustic section: {why}"),
            Self::NeedsNewerHost => formatter.write_str("package needs a newer Rustic"),
            Self::Missing(field) => write!(formatter, "missing required field {field}"),
            Self::Invalid(field) => write!(formatter, "invalid value for {field}"),
            Self::UnsupportedField(field) => write!(formatter, "unsupported field {field}"),
            Self::UnsupportedPermission(name) => {
                write!(formatter, "unsupported permission {name}")
            }
            Self::TooMany(field) => write!(formatter, "too many entries in {field}"),
            Self::UnsafePolicy(why) => write!(formatter, "unsafe content_security_policy: {why}"),
        }
    }
}

impl std::error::Error for ManifestError {}

impl Manifest {
    /// Parse and validate `manifest.json` bytes.
    pub fn parse(bytes: &[u8]) -> Result<Self, ManifestError> {
        if bytes.len() > MAX_MANIFEST_BYTES {
            return Err(ManifestError::Json("manifest is too large".to_owned()));
        }
        let text =
            std::str::from_utf8(bytes).map_err(|_| ManifestError::Json("not UTF-8".to_owned()))?;
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let root = Value::parse(text).map_err(|error| ManifestError::Json(error.to_string()))?;
        let Value::Object(members) = &root else {
            return Err(ManifestError::NotAnObject);
        };
        let mut warnings = Vec::new();
        for (key, _) in members {
            if UNSUPPORTED_FIELDS.contains(&key.as_str()) {
                return Err(ManifestError::UnsupportedField(key.clone()));
            }
            if !KNOWN_FIELDS.contains(&key.as_str()) {
                warnings.push(format!("unknown field {key}"));
            }
        }
        if root.get("manifest_version").and_then(Value::as_u64) != Some(MANIFEST_VERSION) {
            return Err(ManifestError::ManifestVersion);
        }
        let name = required_string(&root, "name", 75)?;
        let version = Version::parse(&required_string(&root, "version", 23)?)
            .ok_or_else(|| ManifestError::Invalid("version".to_owned()))?;
        let rustic = root
            .get("rustic")
            .ok_or(ManifestError::RusticSection("missing"))?;
        if !matches!(rustic, Value::Object(_)) {
            return Err(ManifestError::RusticSection("not an object"));
        }
        let api_version = rustic.get("api_version").and_then(Value::as_u64).ok_or(
            ManifestError::RusticSection("api_version must be an integer"),
        )?;
        if api_version == 0 {
            return Err(ManifestError::RusticSection(
                "api_version must be at least 1",
            ));
        }
        let min_host_version = rustic
            .get("min_host_version")
            .and_then(Value::as_str)
            .and_then(Version::parse)
            .ok_or(ManifestError::RusticSection(
                "min_host_version must be a version",
            ))?;
        if api_version > API_VERSION || min_host_version > HOST_VERSION {
            return Err(ManifestError::NeedsNewerHost);
        }
        let declared_id = match rustic.get("id") {
            None => None,
            Some(Value::String(id)) if crate::package::ExtensionId::parse(id).is_some() => {
                Some(id.clone())
            }
            Some(_) => return Err(ManifestError::RusticSection("id must be an extension ID")),
        };
        let permissions = permission_list(&root, "permissions")?;
        let optional_permissions = permission_list(&root, "optional_permissions")?;
        if optional_permissions
            .apis()
            .any(|api| matches!(api, ApiPermission::WebRequestBlocking))
        {
            return Err(ManifestError::Invalid(
                "optional_permissions: webRequestBlocking must be required".to_owned(),
            ));
        }
        let background = background(&root)?;
        let content_scripts = content_scripts(&root)?;
        let action = action(&root)?;
        let options = options(&root)?;
        let web_accessible_resources = string_list(&root, "web_accessible_resources")?
            .iter()
            .map(|path| {
                check_package_path(path, "web_accessible_resources")?;
                Ok(Glob::new(path.trim_start_matches('/')))
            })
            .collect::<Result<_, ManifestError>>()?;
        let content_security_policy = match root.get("content_security_policy") {
            None => DEFAULT_CSP.to_owned(),
            Some(Value::String(policy)) => {
                check_policy(policy)?;
                policy.clone()
            }
            Some(_) => return Err(ManifestError::Invalid("content_security_policy".to_owned())),
        };
        let incognito = match root.get("incognito").map(Value::as_str) {
            None | Some(Some("spanning")) => Incognito::Spanning,
            Some(Some("split")) => Incognito::Split,
            Some(Some("not_allowed")) => Incognito::NotAllowed,
            Some(_) => return Err(ManifestError::Invalid("incognito".to_owned())),
        };
        if permissions
            .apis()
            .any(|api| matches!(api, ApiPermission::WebRequestBlocking))
            && !permissions
                .apis()
                .any(|api| matches!(api, ApiPermission::WebRequest))
        {
            return Err(ManifestError::Invalid(
                "permissions: webRequestBlocking needs webRequest".to_owned(),
            ));
        }
        if permissions
            .apis()
            .any(|api| matches!(api, ApiPermission::WebRequestBlocking))
            && !background.as_ref().is_some_and(Background::persistent)
        {
            // Blocking callbacks must be answerable at once: an event page
            // that is not loaded cannot answer in time.
            return Err(ManifestError::Invalid(
                "webRequestBlocking needs a persistent background page".to_owned(),
            ));
        }
        Ok(Self {
            name,
            short_name: optional_string(&root, "short_name", 12)?,
            version,
            description: optional_string(&root, "description", 132)?,
            declared_id,
            api_version,
            min_host_version,
            permissions,
            optional_permissions,
            background,
            content_scripts,
            action,
            options,
            web_accessible_resources,
            content_security_policy,
            incognito,
            warnings,
        })
    }

    /// Every package path the manifest refers to (which must exist).
    pub fn referenced_paths(&self) -> Vec<&str> {
        let mut paths = Vec::new();
        match &self.background {
            Some(Background::Scripts { scripts, .. }) => {
                paths.extend(scripts.iter().map(String::as_str));
            }
            Some(Background::Page { page, .. }) => paths.push(page.as_str()),
            None => {}
        }
        for script in &self.content_scripts {
            paths.extend(script.js.iter().map(String::as_str));
            paths.extend(script.css.iter().map(String::as_str));
        }
        if let Some(action) = &self.action {
            paths.extend(action.default_popup.as_deref());
            paths.extend(action.default_icon.as_deref());
        }
        if let Some(options) = &self.options {
            paths.push(options.page.as_str());
        }
        paths
    }

    /// Whether `path` (a package path) is web accessible.
    pub fn is_web_accessible(&self, path: &str) -> bool {
        let path = path.trim_start_matches('/');
        self.web_accessible_resources
            .iter()
            .any(|glob| glob.matches(path))
    }
}

fn required_string(root: &Value, field: &'static str, max: usize) -> Result<String, ManifestError> {
    optional_string(root, field, max)?.ok_or(ManifestError::Missing(field))
}

fn optional_string(
    root: &Value,
    field: &'static str,
    max: usize,
) -> Result<Option<String>, ManifestError> {
    match root.get(field) {
        None => Ok(None),
        Some(Value::String(text)) if !text.trim().is_empty() && text.chars().count() <= max => {
            Ok(Some(text.clone()))
        }
        Some(_) => Err(ManifestError::Invalid(field.to_owned())),
    }
}

fn string_list(root: &Value, field: &'static str) -> Result<Vec<String>, ManifestError> {
    match root.get(field) {
        None => Ok(Vec::new()),
        Some(value) => strings(value, field),
    }
}

fn strings(value: &Value, field: &str) -> Result<Vec<String>, ManifestError> {
    let items = value
        .as_array()
        .ok_or_else(|| ManifestError::Invalid(field.to_owned()))?;
    if items.len() > MAX_LIST_ITEMS {
        return Err(ManifestError::TooMany("list"));
    }
    items
        .iter()
        .map(|item| {
            item.as_str()
                .map(str::to_owned)
                .ok_or_else(|| ManifestError::Invalid(field.to_owned()))
        })
        .collect()
}

fn permission_list(root: &Value, field: &'static str) -> Result<PermissionSet, ManifestError> {
    let mut set = PermissionSet::default();
    for entry in string_list(root, field)? {
        set.insert_entry(&entry)?;
    }
    Ok(set)
}

/// Package paths in a manifest: relative, no `..`, no scheme.
fn check_package_path(path: &str, field: &str) -> Result<(), ManifestError> {
    let trimmed = path.trim_start_matches('/');
    if trimmed.is_empty()
        || trimmed.contains("://")
        || trimmed.contains('\\')
        || trimmed.split('/').any(|segment| segment == "..")
    {
        return Err(ManifestError::Invalid(field.to_owned()));
    }
    Ok(())
}

fn path_list(value: Option<&Value>, field: &str) -> Result<Vec<String>, ManifestError> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let list = strings(value, field)?;
    for path in &list {
        check_package_path(path, field)?;
    }
    Ok(list
        .into_iter()
        .map(|path| path.trim_start_matches('/').to_owned())
        .collect())
}

fn pattern_list(value: Option<&Value>, field: &str) -> Result<Vec<MatchPattern>, ManifestError> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    strings(value, field)?
        .iter()
        .map(|text| MatchPattern::parse(text).map_err(|_| ManifestError::Invalid(field.to_owned())))
        .collect()
}

fn background(root: &Value) -> Result<Option<Background>, ManifestError> {
    let Some(section) = root.get("background") else {
        return Ok(None);
    };
    if !matches!(section, Value::Object(_)) {
        return Err(ManifestError::Invalid("background".to_owned()));
    }
    let persistent = match section.get("persistent") {
        None => true,
        Some(Value::Bool(value)) => *value,
        Some(_) => return Err(ManifestError::Invalid("background.persistent".to_owned())),
    };
    match (section.get("scripts"), section.get("page")) {
        (Some(scripts), None) => {
            let scripts = path_list(Some(scripts), "background.scripts")?;
            if scripts.is_empty() {
                return Err(ManifestError::Invalid("background.scripts".to_owned()));
            }
            Ok(Some(Background::Scripts {
                scripts,
                persistent,
            }))
        }
        (None, Some(Value::String(page))) => {
            check_package_path(page, "background.page")?;
            Ok(Some(Background::Page {
                page: page.trim_start_matches('/').to_owned(),
                persistent,
            }))
        }
        _ => Err(ManifestError::Invalid(
            "background: exactly one of scripts and page".to_owned(),
        )),
    }
}

fn content_scripts(root: &Value) -> Result<Vec<ContentScript>, ManifestError> {
    let Some(value) = root.get("content_scripts") else {
        return Ok(Vec::new());
    };
    let entries = value
        .as_array()
        .ok_or_else(|| ManifestError::Invalid("content_scripts".to_owned()))?;
    if entries.len() > MAX_CONTENT_SCRIPTS {
        return Err(ManifestError::TooMany("content_scripts"));
    }
    entries
        .iter()
        .map(|entry| {
            if !matches!(entry, Value::Object(_)) {
                return Err(ManifestError::Invalid("content_scripts".to_owned()));
            }
            let matches = pattern_list(entry.get("matches"), "content_scripts.matches")?;
            if matches.is_empty() {
                return Err(ManifestError::Missing("content_scripts.matches"));
            }
            let js = path_list(entry.get("js"), "content_scripts.js")?;
            let css = path_list(entry.get("css"), "content_scripts.css")?;
            if js.is_empty() && css.is_empty() {
                return Err(ManifestError::Invalid(
                    "content_scripts: js or css required".to_owned(),
                ));
            }
            let globs = |field: &str| -> Result<Vec<Glob>, ManifestError> {
                Ok(match entry.get(field) {
                    None => Vec::new(),
                    Some(value) => strings(value, field)?
                        .iter()
                        .map(|glob| Glob::content_script(glob))
                        .collect(),
                })
            };
            let flag = |field: &str| match entry.get(field) {
                None => Ok(false),
                Some(Value::Bool(value)) => Ok(*value),
                Some(_) => Err(ManifestError::Invalid(field.to_owned())),
            };
            Ok(ContentScript {
                exclude_matches: pattern_list(
                    entry.get("exclude_matches"),
                    "content_scripts.exclude_matches",
                )?,
                include_globs: globs("include_globs")?,
                exclude_globs: globs("exclude_globs")?,
                run_at: match entry.get("run_at").map(Value::as_str) {
                    None | Some(Some("document_idle")) => RunAt::DocumentIdle,
                    Some(Some("document_start")) => RunAt::DocumentStart,
                    Some(Some("document_end")) => RunAt::DocumentEnd,
                    Some(_) => return Err(ManifestError::Invalid("run_at".to_owned())),
                },
                all_frames: flag("all_frames")?,
                match_about_blank: flag("match_about_blank")?,
                matches,
                js,
                css,
            })
        })
        .collect()
}

fn action(root: &Value) -> Result<Option<Action>, ManifestError> {
    let (kind, section) = match (root.get("browser_action"), root.get("page_action")) {
        (Some(_), Some(_)) => {
            return Err(ManifestError::Invalid(
                "browser_action and page_action are exclusive".to_owned(),
            ));
        }
        (Some(section), None) => (ActionKind::Browser, section),
        (None, Some(section)) => (ActionKind::Page, section),
        (None, None) => return Ok(None),
    };
    if !matches!(section, Value::Object(_)) {
        return Err(ManifestError::Invalid("action".to_owned()));
    }
    let path = |field: &'static str| -> Result<Option<String>, ManifestError> {
        match optional_string(section, field, 512)? {
            Some(path) => {
                check_package_path(&path, field)?;
                Ok(Some(path.trim_start_matches('/').to_owned()))
            }
            None => Ok(None),
        }
    };
    Ok(Some(Action {
        kind,
        default_title: optional_string(section, "default_title", 256)?,
        default_popup: path("default_popup")?,
        default_icon: path("default_icon")?,
    }))
}

fn options(root: &Value) -> Result<Option<OptionsPage>, ManifestError> {
    match (root.get("options_ui"), root.get("options_page")) {
        (Some(section), _) => {
            let page = required_string(section, "page", 512)
                .map_err(|_| ManifestError::Invalid("options_ui.page".to_owned()))?;
            check_package_path(&page, "options_ui.page")?;
            let open_in_tab = match section.get("open_in_tab") {
                None => false,
                Some(Value::Bool(value)) => *value,
                Some(_) => return Err(ManifestError::Invalid("options_ui.open_in_tab".to_owned())),
            };
            Ok(Some(OptionsPage {
                page: page.trim_start_matches('/').to_owned(),
                open_in_tab,
            }))
        }
        (None, Some(Value::String(page))) => {
            check_package_path(page, "options_page")?;
            Ok(Some(OptionsPage {
                page: page.trim_start_matches('/').to_owned(),
                open_in_tab: true,
            }))
        }
        (None, Some(_)) => Err(ManifestError::Invalid("options_page".to_owned())),
        (None, None) => Ok(None),
    }
}

/// Extension pages may only run their own packaged script: `script-src`
/// and `object-src` must be present and list only `'self'`, `'none'`,
/// hashes or `'wasm-unsafe-eval'`. Remote hosts, `'unsafe-inline'`,
/// `'unsafe-eval'`, wildcards and `data:`/`blob:` are refused.
fn check_policy(policy: &str) -> Result<(), ManifestError> {
    let mut script = false;
    let mut object = false;
    for directive in policy.split(';') {
        let mut tokens = directive.split_ascii_whitespace();
        let Some(name) = tokens.next() else {
            continue;
        };
        let name = name.to_ascii_lowercase();
        let checked = matches!(name.as_str(), "script-src" | "object-src" | "default-src");
        script |= name == "script-src";
        object |= name == "object-src";
        if !checked {
            continue;
        }
        for token in tokens {
            let lower = token.to_ascii_lowercase();
            let ok = matches!(lower.as_str(), "'self'" | "'none'" | "'wasm-unsafe-eval'")
                || lower.starts_with("'sha256-")
                || lower.starts_with("'sha384-")
                || lower.starts_with("'sha512-");
            if !ok {
                return Err(ManifestError::UnsafePolicy(format!("{name} {token}")));
            }
        }
    }
    if !script || !object {
        return Err(ManifestError::UnsafePolicy(
            "script-src and object-src are required".to_owned(),
        ));
    }
    Ok(())
}
