//! Dynamic filtering (BLK-05): the advanced user's host and URL rules,
//! per-site switches and trusted sites, in uBlock Origin's "my rules"
//! text format.
//!
//! Precedence: a trusted site turns filtering off; URL rules override host
//! rules; host rules override static filters. Within host rules the most
//! specific source wins, a rule for a specific destination wins over a
//! type rule, and `noop` stops dynamic evaluation so static filters
//! decide.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::filter::types;
use crate::request::BlockRequest;

/// What a rule does.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Action {
    /// Block, whatever static filters say.
    Block,
    /// Allow, whatever static filters say.
    Allow,
    /// Leave it to static filters.
    Noop,
}

impl Action {
    fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "block" => Self::Block,
            "allow" => Self::Allow,
            "noop" => Self::Noop,
            _ => return None,
        })
    }

    fn name(self) -> &'static str {
        match self {
            Self::Block => "block",
            Self::Allow => "allow",
            Self::Noop => "noop",
        }
    }
}

/// The type column of a host rule.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum RuleType {
    /// Every type.
    Any,
    /// Images.
    Image,
    /// Third-party requests.
    ThirdParty,
    /// Inline scripts of the source's documents.
    InlineScript,
    /// First-party scripts.
    FirstPartyScript,
    /// Third-party scripts.
    ThirdPartyScript,
    /// Third-party frames.
    ThirdPartyFrame,
}

impl RuleType {
    fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "*" => Self::Any,
            "image" => Self::Image,
            "3p" => Self::ThirdParty,
            "inline-script" => Self::InlineScript,
            "1p-script" => Self::FirstPartyScript,
            "3p-script" => Self::ThirdPartyScript,
            "3p-frame" => Self::ThirdPartyFrame,
            _ => return None,
        })
    }

    fn name(self) -> &'static str {
        match self {
            Self::Any => "*",
            Self::Image => "image",
            Self::ThirdParty => "3p",
            Self::InlineScript => "inline-script",
            Self::FirstPartyScript => "1p-script",
            Self::ThirdPartyScript => "3p-script",
            Self::ThirdPartyFrame => "3p-frame",
        }
    }
}

/// A per-site switch.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Switch {
    /// Block popups.
    NoPopups,
    /// Block large media elements.
    NoLargeMedia,
    /// No cosmetic filtering or scriptlets.
    NoCosmeticFiltering,
    /// Block remote fonts.
    NoRemoteFonts,
    /// Disable JavaScript.
    NoScripting,
    /// Block CSP reports.
    NoCspReports,
}

/// Every switch, in display order.
pub const SWITCHES: [Switch; 6] = [
    Switch::NoPopups,
    Switch::NoLargeMedia,
    Switch::NoCosmeticFiltering,
    Switch::NoRemoteFonts,
    Switch::NoScripting,
    Switch::NoCspReports,
];

impl Switch {
    /// Its name in the rules text.
    pub fn name(self) -> &'static str {
        match self {
            Self::NoPopups => "no-popups",
            Self::NoLargeMedia => "no-large-media",
            Self::NoCosmeticFiltering => "no-cosmetic-filtering",
            Self::NoRemoteFonts => "no-remote-fonts",
            Self::NoScripting => "no-scripting",
            Self::NoCspReports => "no-csp-reports",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        SWITCHES.into_iter().find(|switch| switch.name() == text)
    }
}

/// A rules-text line that could not be read.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RuleError {
    /// The line number (from 1).
    pub line: usize,
    /// The line.
    pub text: String,
}

impl fmt::Display for RuleError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "line {}: invalid rule {:?}",
            self.line, self.text
        )
    }
}

/// Most rules of each kind.
pub const MAX_RULES: usize = 100_000;

/// The dynamic rules, switches and trusted sites.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DynamicRules {
    hosts: BTreeMap<(String, String, RuleType), Action>,
    urls: BTreeMap<(String, String), Action>,
    switches: BTreeMap<(Switch, String), bool>,
    trusted: BTreeSet<String>,
}

fn valid_host(text: &str) -> bool {
    text == "*"
        || !text.is_empty()
            && text.len() <= 253
            && text.bytes().all(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b':' | b'[' | b']')
            })
}

/// `host`, then each parent, then `*`.
fn chain(host: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = host;
    while !rest.is_empty() {
        out.push(rest);
        match rest.find('.') {
            Some(dot) => rest = &rest[dot + 1..],
            None => break,
        }
    }
    out.push("*");
    out
}

impl DynamicRules {
    /// Parse rules text; bad lines are skipped and reported.
    pub fn parse(text: &str) -> (Self, Vec<RuleError>) {
        let mut rules = Self::default();
        let mut errors = Vec::new();
        for (number, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with('!') {
                continue;
            }
            if !rules.add_line(line) {
                errors.push(RuleError {
                    line: number + 1,
                    text: line.chars().take(200).collect(),
                });
            }
        }
        (rules, errors)
    }

    /// Add one rule line; false if it is not valid.
    pub fn add_line(&mut self, line: &str) -> bool {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if let Some(name) = fields.first().and_then(|f| f.strip_suffix(':')) {
            if name == "trusted-site" {
                return fields.len() == 2 && self.trust(fields[1]);
            }
            let (Some(switch), [_, host, value]) = (Switch::parse(name), fields.as_slice()) else {
                return false;
            };
            let value = match *value {
                "true" => true,
                "false" => false,
                _ => return false,
            };
            if !valid_host(host) || self.switches.len() >= MAX_RULES {
                return false;
            }
            self.switches.insert((switch, (*host).to_owned()), value);
            return true;
        }
        match fields.as_slice() {
            [source, url, kind, action] if url.contains("://") => {
                let (Some(action), true, true) =
                    (Action::parse(action), valid_host(source), *kind == "*")
                else {
                    return false;
                };
                if self.urls.len() >= MAX_RULES || url.len() > 2048 {
                    return false;
                }
                self.urls
                    .insert(((*source).to_owned(), url.to_ascii_lowercase()), action);
                true
            }
            [source, destination, kind, action] => {
                let (Some(action), Some(kind)) = (Action::parse(action), RuleType::parse(kind))
                else {
                    return false;
                };
                // Type rules only with a `*` destination.
                if !valid_host(source)
                    || !valid_host(destination)
                    || kind != RuleType::Any && *destination != "*"
                    || self.hosts.len() >= MAX_RULES
                {
                    return false;
                }
                self.hosts.insert(
                    (
                        (*source).to_ascii_lowercase(),
                        (*destination).to_ascii_lowercase(),
                        kind,
                    ),
                    action,
                );
                true
            }
            _ => false,
        }
    }

    /// Set a host rule (`None` removes it).
    pub fn set_host_rule(
        &mut self,
        source: &str,
        destination: &str,
        kind: RuleType,
        action: Option<Action>,
    ) {
        let key = (source.to_owned(), destination.to_owned(), kind);
        match action {
            Some(action) => {
                self.hosts.insert(key, action);
            }
            None => {
                self.hosts.remove(&key);
            }
        }
    }

    /// Set a switch for `host` (`*` for every site); `None` removes it.
    pub fn set_switch(&mut self, switch: Switch, host: &str, value: Option<bool>) {
        let key = (switch, host.to_owned());
        match value {
            Some(value) => {
                self.switches.insert(key, value);
            }
            None => {
                self.switches.remove(&key);
            }
        }
    }

    /// Trust a site (filtering off there); false if the name is invalid.
    pub fn trust(&mut self, host: &str) -> bool {
        let host = host.to_ascii_lowercase();
        if host == "*" || !valid_host(&host) || self.trusted.len() >= MAX_RULES {
            return false;
        }
        self.trusted.insert(host);
        true
    }

    /// Stop trusting a site.
    pub fn untrust(&mut self, host: &str) {
        self.trusted.remove(&host.to_ascii_lowercase());
    }

    /// The trusted sites.
    pub fn trusted(&self) -> impl Iterator<Item = &str> {
        self.trusted.iter().map(String::as_str)
    }

    /// Whether filtering is off for documents at `host`.
    pub fn is_trusted(&self, host: &str) -> bool {
        chain(host).iter().any(|name| self.trusted.contains(*name))
    }

    /// Whether `switch` is on for documents at `host`.
    pub fn switch(&self, switch: Switch, host: &str) -> bool {
        chain(host)
            .iter()
            .find_map(|name| self.switches.get(&(switch, (*name).to_owned())))
            .copied()
            .unwrap_or(false)
    }

    /// The dynamic decision for `request`, with the rule that made it.
    pub fn evaluate(&self, request: &BlockRequest) -> Option<(Action, String)> {
        let sources = chain(&request.document_host);
        // URL rules: most specific source, then longest matching prefix.
        for source in &sources {
            let best = self
                .urls
                .iter()
                .filter(|((rule_source, url), _)| {
                    rule_source == source && request.url_lower.starts_with(url.as_str())
                })
                .max_by_key(|((_, url), _)| url.len());
            if let Some(((rule_source, url), action)) = best {
                return Some((*action, format!("{rule_source} {url} * {}", action.name())));
            }
        }
        let destinations = chain(&request.host);
        let rule = |source: &str, destination: &str, kind: RuleType| {
            self.hosts
                .get(&(source.to_owned(), destination.to_owned(), kind))
                .map(|action| {
                    (
                        *action,
                        format!("{source} {destination} {} {}", kind.name(), action.name()),
                    )
                })
        };
        for source in &sources {
            for destination in destinations.iter().filter(|d| **d != "*") {
                if let Some(found) = rule(source, destination, RuleType::Any) {
                    return Some(found);
                }
            }
        }
        let mut kinds = Vec::new();
        let third = request.third_party;
        if request.kind == types::SCRIPT {
            kinds.push(if third {
                RuleType::ThirdPartyScript
            } else {
                RuleType::FirstPartyScript
            });
        }
        if request.kind == types::SUBDOCUMENT && third {
            kinds.push(RuleType::ThirdPartyFrame);
        }
        if request.kind == types::IMAGE {
            kinds.push(RuleType::Image);
        }
        if third {
            kinds.push(RuleType::ThirdParty);
        }
        if request.kind != types::DOCUMENT {
            kinds.push(RuleType::Any);
        }
        for source in &sources {
            for kind in &kinds {
                if let Some(found) = rule(source, "*", *kind) {
                    return Some(found);
                }
            }
        }
        None
    }

    /// Whether inline scripts are blocked for documents at `host`.
    pub fn blocks_inline_scripts(&self, host: &str) -> bool {
        chain(host)
            .iter()
            .find_map(|source| {
                self.hosts
                    .get(&((*source).to_owned(), "*".to_owned(), RuleType::InlineScript))
            })
            .is_some_and(|action| *action == Action::Block)
    }

    /// The rules as text, one per line, in a stable order.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        for (switch, host) in self.switches.keys() {
            let value = self.switches[&(*switch, host.clone())];
            out.push_str(&format!("{}: {host} {value}\n", switch.name()));
        }
        for ((source, destination, kind), action) in &self.hosts {
            out.push_str(&format!(
                "{source} {destination} {} {}\n",
                kind.name(),
                action.name()
            ));
        }
        for ((source, url), action) in &self.urls {
            out.push_str(&format!("{source} {url} * {}\n", action.name()));
        }
        for host in &self.trusted {
            out.push_str(&format!("trusted-site: {host}\n"));
        }
        out
    }

    /// The host rules whose source is `host` (for the popup's firewall).
    pub fn rules_for_source(&self, host: &str) -> Vec<String> {
        self.hosts
            .iter()
            .filter(|((source, _, _), _)| source == host)
            .map(|((source, destination, kind), action)| {
                format!("{source} {destination} {} {}", kind.name(), action.name())
            })
            .collect()
    }
}
