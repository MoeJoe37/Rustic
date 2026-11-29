//! The port's user interface models (BLK-05): the popup, the dashboard
//! (lists, my filters, my rules, trusted sites, settings), backup and
//! restore, the element picker and zapper, and a trusted HTML rendering.
//!
//! These are browser state shown by trusted UI; pages and extensions
//! cannot reach them. A restore is validated completely before anything
//! changes.

use rustic_devtools::json::Value;
use rustic_url::Url;

use crate::dynamic::{DynamicRules, SWITCHES};
use crate::engine::{BlockEngine, PublishReport};
use crate::filter::{Filter, parse_line};
use crate::lists::{ListAuth, ListLimits, ListManager, compile};
use crate::matrix::UPSTREAM;
use crate::procedural::{Action, ProceduralSelector, Step};
use crate::request::host_text;

/// Backup format name.
pub const BACKUP_FORMAT: &str = "rustic-block-backup";
/// Backup format version.
pub const BACKUP_VERSION: u64 = 1;
/// Largest backup accepted.
pub const MAX_BACKUP_BYTES: usize = 8 * 1024 * 1024;

/// User settings.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UserSettings {
    /// Show the advanced (dynamic filtering) controls.
    pub advanced_user: bool,
    /// Keep a detailed log.
    pub logger: bool,
    /// The `no-large-media` threshold in KiB.
    pub large_media_kib: u32,
}

impl Default for UserSettings {
    fn default() -> Self {
        Self {
            advanced_user: false,
            logger: false,
            large_media_kib: 50,
        }
    }
}

/// Everything the user configures.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Dashboard {
    /// "My filters" text.
    pub user_filters: String,
    /// "My rules", switches and trusted sites.
    pub rules: DynamicRules,
    /// Settings.
    pub settings: UserSettings,
}

/// A list entry in a backup.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BackupList {
    /// Identifier.
    pub id: String,
    /// Name.
    pub name: String,
    /// Update URL.
    pub url: String,
    /// Whether it is enabled.
    pub enabled: bool,
}

/// A validated backup.
#[derive(Clone, Debug, PartialEq)]
pub struct Backup {
    /// The configuration.
    pub dashboard: Dashboard,
    /// The subscribed lists (their keys and contents are not in backups:
    /// they are fetched and authenticated again).
    pub lists: Vec<BackupList>,
}

/// Why a backup was refused.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RestoreError {
    /// Too large.
    TooLarge,
    /// Not JSON or not a Rustic Block backup of a known version.
    Format,
    /// A field is missing or has the wrong type (which).
    Field(&'static str),
    /// The rules text has invalid lines (count).
    Rules(usize),
}

impl std::fmt::Display for RestoreError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLarge => formatter.write_str("the backup is too large"),
            Self::Format => formatter.write_str("not a Rustic Block backup"),
            Self::Field(field) => write!(formatter, "the backup's {field} is invalid"),
            Self::Rules(count) => write!(formatter, "the backup has {count} invalid rules"),
        }
    }
}

impl std::error::Error for RestoreError {}

impl Dashboard {
    /// The configuration and subscriptions as a backup file.
    pub fn backup(&self, lists: &ListManager) -> String {
        let lists = lists
            .iter()
            .map(|(id, list)| {
                Value::object([
                    ("id", Value::string(id)),
                    ("name", Value::string(list.name.as_str())),
                    ("url", Value::string(list.url.as_str())),
                    ("enabled", Value::Bool(list.enabled)),
                ])
            })
            .collect();
        Value::object([
            ("format", Value::string(BACKUP_FORMAT)),
            ("version", Value::int(BACKUP_VERSION as i64)),
            ("upstream", Value::string(UPSTREAM.tag)),
            ("userFilters", Value::string(self.user_filters.as_str())),
            ("rules", Value::string(self.rules.to_text())),
            (
                "settings",
                Value::object([
                    ("advancedUser", Value::Bool(self.settings.advanced_user)),
                    ("logger", Value::Bool(self.settings.logger)),
                    ("largeMediaKib", Value::int(self.settings.large_media_kib)),
                ]),
            ),
            ("lists", Value::Array(lists)),
        ])
        .to_json()
    }

    /// Validate a backup file completely.
    pub fn parse_backup(text: &str) -> Result<Backup, RestoreError> {
        if text.len() > MAX_BACKUP_BYTES {
            return Err(RestoreError::TooLarge);
        }
        let value = Value::parse(text.trim()).map_err(|_| RestoreError::Format)?;
        if value.get("format").and_then(Value::as_str) != Some(BACKUP_FORMAT)
            || value.get("version").and_then(Value::as_u64) != Some(BACKUP_VERSION)
        {
            return Err(RestoreError::Format);
        }
        let string = |key: &'static str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or(RestoreError::Field(key))
        };
        let user_filters = string("userFilters")?;
        let (rules, errors) = DynamicRules::parse(&string("rules")?);
        if !errors.is_empty() {
            return Err(RestoreError::Rules(errors.len()));
        }
        let settings = value
            .get("settings")
            .ok_or(RestoreError::Field("settings"))?;
        let flag = |key: &'static str| {
            settings
                .get(key)
                .and_then(Value::as_bool)
                .ok_or(RestoreError::Field("settings"))
        };
        let large_media_kib = settings
            .get("largeMediaKib")
            .and_then(Value::as_u64)
            .and_then(|kib| u32::try_from(kib).ok())
            .filter(|kib| (1..=1024 * 1024).contains(kib))
            .ok_or(RestoreError::Field("settings"))?;
        let mut lists = Vec::new();
        for entry in value
            .get("lists")
            .and_then(Value::as_array)
            .ok_or(RestoreError::Field("lists"))?
        {
            let field = |key: &str| entry.get(key).and_then(Value::as_str).map(str::to_owned);
            let (Some(id), Some(name), Some(url), Some(enabled)) = (
                field("id"),
                field("name"),
                field("url"),
                entry.get("enabled").and_then(Value::as_bool),
            ) else {
                return Err(RestoreError::Field("lists"));
            };
            let parsed = Url::parse(&url, None).map_err(|_| RestoreError::Field("lists"))?;
            if parsed.scheme() != "https" || id.is_empty() || id.len() > 128 {
                return Err(RestoreError::Field("lists"));
            }
            lists.push(BackupList {
                id,
                name: name.chars().take(200).collect(),
                url,
                enabled,
            });
        }
        Ok(Backup {
            dashboard: Dashboard {
                user_filters,
                rules,
                settings: UserSettings {
                    advanced_user: flag("advancedUser")?,
                    logger: flag("logger")?,
                    large_media_kib,
                },
            },
            lists,
        })
    }

    /// Restore a validated backup: the configuration is replaced and the
    /// lists are subscribed again with `auth` (looked up by list id; a list
    /// with no known authentication is skipped and returned).
    pub fn restore(
        &mut self,
        backup: Backup,
        lists: &mut ListManager,
        auth: impl Fn(&str) -> Option<ListAuth>,
    ) -> Vec<String> {
        *self = backup.dashboard;
        let mut skipped = Vec::new();
        for list in backup.lists {
            match auth(&list.id) {
                Some(found) => {
                    lists.subscribe(&list.id, &list.name, &list.url, found);
                    let _ = lists.set_enabled(&list.id, list.enabled);
                }
                None => skipped.push(list.id),
            }
        }
        skipped
    }

    /// The user's filters, compiled (they are trusted input but still
    /// bounded).
    pub fn user_filter_set(&self) -> Vec<Filter> {
        compile(&self.user_filters, &ListLimits::default(), &mut |_| None)
            .map(|list| list.filters)
            .unwrap_or_default()
    }

    /// Publish the enabled lists, the user's filters and rules to `engine`.
    pub fn publish(&self, engine: &BlockEngine, lists: &ListManager) -> PublishReport {
        let mut filters = lists.active_filters();
        filters.extend(self.user_filter_set());
        let mut settings = engine.settings();
        settings.large_media_bytes = u64::from(self.settings.large_media_kib) * 1024;
        engine.set_settings(settings);
        engine.with_logger(|logger| logger.set_enabled(self.settings.logger));
        engine.publish(filters, self.rules.clone())
    }

    /// Add a filter line from the picker or the logger to "my filters";
    /// false if it does not parse.
    pub fn add_user_filter(&mut self, line: &str) -> bool {
        if !matches!(parse_line(line), Ok(Some(_))) {
            return false;
        }
        if !self.user_filters.is_empty() && !self.user_filters.ends_with('\n') {
            self.user_filters.push('\n');
        }
        self.user_filters.push_str(line.trim());
        self.user_filters.push('\n');
        true
    }
}

/// The popup panel for the active tab.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PopupModel {
    /// The page's host.
    pub host: String,
    /// Requests blocked on pages at this host.
    pub blocked: u64,
    /// Requests blocked overall.
    pub blocked_total: u64,
    /// Whether filtering is on here (the big power button).
    pub filtering: bool,
    /// The per-site switches and their state.
    pub switches: Vec<(&'static str, bool)>,
    /// The firewall rules whose source is this host (advanced users).
    pub firewall: Vec<String>,
}

impl PopupModel {
    /// The popup for the page at `page`.
    pub fn new(engine: &BlockEngine, page: &Url, advanced: bool) -> Self {
        let host = host_text(page);
        let rules = engine.rules();
        Self {
            blocked: engine.blocked_on(&host),
            blocked_total: engine.with_logger(|logger| logger.blocked_total()),
            filtering: engine.settings().enabled && !rules.is_trusted(&host),
            switches: SWITCHES
                .iter()
                .map(|switch| (switch.name(), rules.switch(*switch, &host)))
                .collect(),
            firewall: if advanced {
                rules.rules_for_source(&host)
            } else {
                Vec::new()
            },
            host,
        }
    }
}

/// One element on the picker's path, from the browser's hit test.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PickedElement {
    /// Local name.
    pub tag: String,
    /// `id` attribute.
    pub id: Option<String>,
    /// Classes.
    pub classes: Vec<String>,
    /// Position among siblings of the same tag, from 1.
    pub nth_of_type: u32,
}

fn css_identifier(text: &str) -> Option<String> {
    let valid = !text.is_empty()
        && !text.starts_with(|c: char| c.is_ascii_digit())
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    valid.then(|| text.to_owned())
}

fn element_selector(element: &PickedElement, with_position: bool) -> Option<String> {
    let tag = css_identifier(&element.tag.to_ascii_lowercase())?;
    if let Some(id) = element.id.as_deref().and_then(css_identifier) {
        return Some(format!("{tag}#{id}"));
    }
    let classes: Vec<String> = element
        .classes
        .iter()
        .filter_map(|class| css_identifier(class))
        .collect();
    let mut selector = tag;
    for class in &classes {
        selector.push('.');
        selector.push_str(class);
    }
    if with_position || classes.is_empty() {
        selector.push_str(&format!(":nth-of-type({})", element.nth_of_type.max(1)));
    }
    Some(selector)
}

/// Candidate filters for a picked element (`path`: the element first, then
/// its ancestors up to `body`), most specific first; every candidate
/// parses as a cosmetic filter for `host`.
pub fn picker_candidates(host: &str, path: &[PickedElement]) -> Vec<String> {
    let mut candidates = Vec::new();
    let Some(target) = path.first() else {
        return candidates;
    };
    let mut chain: Vec<String> = Vec::new();
    for element in path.iter().take(8) {
        let Some(selector) = element_selector(element, true) else {
            break;
        };
        chain.insert(0, selector);
        if element.id.is_some() {
            break;
        }
    }
    if chain.len() > 1 {
        candidates.push(format!("{host}##{}", chain.join(" > ")));
    }
    if let Some(selector) = element_selector(target, false) {
        candidates.push(format!("{host}##{selector}"));
    }
    if let Some(id) = target.id.as_deref().and_then(css_identifier) {
        candidates.push(format!("{host}###{id}"));
    }
    for class in target
        .classes
        .iter()
        .filter_map(|class| css_identifier(class))
    {
        candidates.push(format!("{host}##.{class}"));
    }
    candidates.dedup();
    candidates.retain(|candidate| matches!(parse_line(candidate), Ok(Some(Filter::Cosmetic(_)))));
    candidates
}

/// The zapper: remove the element matching `selector` from this page view
/// only (nothing is saved).
pub fn zap_plan(selector: &str) -> Option<crate::cosmetic::CosmeticPlan> {
    let mut parsed = ProceduralSelector::parse(selector).ok()?;
    if !matches!(parsed.steps.as_slice(), [Step::Css(_)]) {
        return None;
    }
    parsed.action = Action::Remove;
    Some(crate::cosmetic::CosmeticPlan {
        procedural: vec![(format!("zap {selector}"), parsed)],
        ..Default::default()
    })
}

/// Escape text for HTML.
pub fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// The dashboard as a trusted browser page.
pub fn render_dashboard(
    dashboard: &Dashboard,
    lists: &ListManager,
    engine: &BlockEngine,
) -> String {
    let mut html = String::from(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>Rustic Block</title></head><body>",
    );
    html.push_str(&format!(
        "<h1>Rustic Block</h1><p>Filtering model of {} {} ({}). Not endorsed by the upstream project.</p>",
        escape_html(UPSTREAM.project),
        escape_html(UPSTREAM.tag),
        escape_html(UPSTREAM.license)
    ));
    html.push_str("<h2>Filter lists</h2><ul>");
    for (id, list) in lists.iter() {
        let count = list
            .current
            .as_ref()
            .map_or(0, |current| current.filters.len());
        let notice = list
            .current
            .as_ref()
            .and_then(|current| current.metadata.license.clone())
            .unwrap_or_default();
        let error = list
            .last_error
            .as_ref()
            .map(|error| format!(" — update failed: {error}"))
            .unwrap_or_default();
        html.push_str(&format!(
            "<li data-list=\"{}\"><input type=\"checkbox\"{}> {} ({count} filters) {}{}</li>",
            escape_html(id),
            if list.enabled { " checked" } else { "" },
            escape_html(&list.name),
            escape_html(&notice),
            escape_html(&error)
        ));
    }
    html.push_str("</ul><h2>My filters</h2><textarea id=\"filters\">");
    html.push_str(&escape_html(&dashboard.user_filters));
    html.push_str("</textarea><h2>My rules</h2><textarea id=\"rules\">");
    html.push_str(&escape_html(&dashboard.rules.to_text()));
    html.push_str("</textarea><h2>Trusted sites</h2><ul>");
    for host in dashboard.rules.trusted() {
        html.push_str(&format!("<li>{}</li>", escape_html(host)));
    }
    html.push_str("</ul>");
    html.push_str(&format!(
        "<p>Requests blocked since start: {}</p></body></html>",
        engine.with_logger(|logger| logger.blocked_total())
    ));
    html
}
