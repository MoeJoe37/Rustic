//! Cosmetic filtering (BLK-03): which hiding rules, procedural selectors,
//! scriptlets, HTML filters and response-header removals apply to a page.
//!
//! Specific filters are indexed by the hostname (or `name.*` entity) they
//! name; generic filters apply everywhere their exclusions allow.
//! Exceptions (`#@#`) cancel the same selector for the hosts they name, or
//! everywhere when they name none, and the document options `elemhide`,
//! `generichide` and `specifichide` turn whole classes off.

use std::collections::{BTreeSet, HashMap};

use rustic_net::site::PublicSuffixList;

use crate::filter::{CosmeticFilter, Domains, Filter, ScriptletFilter, host_matches};
use crate::network::DocumentState;
use crate::procedural::ProceduralSelector;

/// Response headers a `##^responseheader()` filter may remove (the ones
/// uBlock Origin allows that the broker does not protect).
pub const REMOVABLE_RESPONSE_HEADERS: &[&str] = &["location", "refresh", "report-to"];

#[derive(Clone, Debug)]
struct Entry {
    filter: CosmeticFilter,
    plan: ProceduralSelector,
}

/// Every cosmetic filter of the active lists, indexed.
#[derive(Clone, Debug, Default)]
pub struct CosmeticIndex {
    entries: Vec<Entry>,
    generic: Vec<usize>,
    specific: HashMap<String, Vec<usize>>,
    exceptions: Vec<CosmeticFilter>,
    scriptlets: Vec<ScriptletFilter>,
    html: Vec<Entry>,
    html_exceptions: Vec<CosmeticFilter>,
    headers: Vec<(Domains, String, bool)>,
}

/// What the cosmetic engine applies to one document.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CosmeticPlan {
    /// A style sheet of hiding and `:style()` rules.
    pub css: String,
    /// Procedural selectors for the content-world evaluator (raw filter,
    /// plan).
    pub procedural: Vec<(String, ProceduralSelector)>,
    /// Scriptlets for the page world (name, arguments).
    pub scriptlets: Vec<(String, Vec<String>)>,
    /// HTML filters (applied as early as the document allows).
    pub html: Vec<(String, ProceduralSelector)>,
}

impl CosmeticPlan {
    /// Whether there is nothing to apply.
    pub fn is_empty(&self) -> bool {
        self.css.is_empty()
            && self.procedural.is_empty()
            && self.scriptlets.is_empty()
            && self.html.is_empty()
    }
}

/// The index keys for `host`: each parent host down to the registrable
/// domain and its public suffix, and the same names as `name.*` entities.
pub fn host_keys(psl: &PublicSuffixList, host: &str) -> Vec<String> {
    let mut keys = Vec::new();
    let suffix = psl.public_suffix(host).unwrap_or("");
    let mut rest = host;
    loop {
        keys.push(rest.to_owned());
        if !suffix.is_empty() && rest.len() > suffix.len() {
            if let Some(entity) = rest.strip_suffix(suffix) {
                keys.push(format!("{entity}*"));
            }
        }
        match rest.find('.') {
            Some(dot) => rest = &rest[dot + 1..],
            None => break,
        }
    }
    keys
}

impl CosmeticIndex {
    /// Index the cosmetic, scriptlet, HTML and header filters among
    /// `filters`; returns the ones refused (a procedural selector that does
    /// not parse, a header that may not be removed).
    pub fn new(filters: &[Filter]) -> (Self, Vec<String>) {
        let mut index = Self::default();
        let mut refused = Vec::new();
        for filter in filters {
            match filter {
                Filter::Cosmetic(cosmetic) if cosmetic.exception => {
                    index.exceptions.push(cosmetic.clone());
                }
                Filter::Cosmetic(cosmetic) => match ProceduralSelector::parse(&cosmetic.selector) {
                    Ok(plan) => {
                        let position = index.entries.len();
                        if cosmetic.domains.include.is_empty() {
                            index.generic.push(position);
                        } else {
                            for entry in &cosmetic.domains.include {
                                index
                                    .specific
                                    .entry(entry.clone())
                                    .or_default()
                                    .push(position);
                            }
                        }
                        index.entries.push(Entry {
                            filter: cosmetic.clone(),
                            plan,
                        });
                    }
                    Err(_) => refused.push(cosmetic.raw.clone()),
                },
                Filter::Scriptlet(scriptlet) => index.scriptlets.push(scriptlet.clone()),
                Filter::Html(html) if html.exception => index.html_exceptions.push(html.clone()),
                Filter::Html(html) => match ProceduralSelector::parse(&html.selector) {
                    Ok(plan) if !html.domains.include.is_empty() => index.html.push(Entry {
                        filter: html.clone(),
                        plan,
                    }),
                    _ => refused.push(html.raw.clone()),
                },
                Filter::ResponseHeader {
                    domains,
                    header,
                    exception,
                } => {
                    if REMOVABLE_RESPONSE_HEADERS.contains(&header.as_str()) {
                        index
                            .headers
                            .push((domains.clone(), header.clone(), *exception));
                    } else {
                        refused.push(format!("##^responseheader({header})"));
                    }
                }
                Filter::Network(_) => {}
            }
        }
        (index, refused)
    }

    /// How many hiding filters are indexed.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether no hiding filter is indexed.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn excepted_selectors(&self, host: &str, domain: &str) -> BTreeSet<&str> {
        self.exceptions
            .iter()
            .filter(|exception| {
                exception.domains.include.is_empty() && exception.domains.matches(host, domain)
                    || exception.domains.includes(host, domain)
                        && !exception
                            .domains
                            .exclude
                            .iter()
                            .any(|entry| host_matches(entry, host, domain))
            })
            .map(|exception| exception.selector.as_str())
            .collect()
    }

    /// The plan for a document at `host` (registrable domain `domain`).
    pub fn plan(
        &self,
        psl: &PublicSuffixList,
        host: &str,
        domain: &str,
        document: &DocumentState,
    ) -> CosmeticPlan {
        let mut plan = CosmeticPlan::default();
        if document.allowed_by.is_some() {
            return plan;
        }
        let keys = host_keys(psl, host);
        if !document.elemhide {
            let excepted = self.excepted_selectors(host, domain);
            let mut chosen: BTreeSet<usize> = BTreeSet::new();
            if !document.generichide {
                chosen.extend(
                    self.generic
                        .iter()
                        .copied()
                        .filter(|&i| self.entries[i].filter.domains.matches(host, domain)),
                );
            }
            if !document.specifichide {
                for key in &keys {
                    if let Some(bucket) = self.specific.get(key) {
                        chosen.extend(
                            bucket
                                .iter()
                                .copied()
                                .filter(|&i| self.entries[i].filter.domains.matches(host, domain)),
                        );
                    }
                }
            }
            let mut seen: BTreeSet<&str> = BTreeSet::new();
            for index in chosen {
                let entry = &self.entries[index];
                if excepted.contains(entry.filter.selector.as_str())
                    || !seen.insert(entry.filter.selector.as_str())
                {
                    continue;
                }
                match entry.plan.as_css() {
                    Some(rule) => {
                        plan.css.push_str(&rule);
                        plan.css.push('\n');
                    }
                    None => plan
                        .procedural
                        .push((entry.filter.raw.clone(), entry.plan.clone())),
                }
            }
        }
        plan.scriptlets = self.scriptlets_for(host, domain);
        let html_excepted: BTreeSet<&str> = self
            .html_exceptions
            .iter()
            .filter(|e| e.domains.include.is_empty() || e.domains.includes(host, domain))
            .map(|e| e.selector.as_str())
            .collect();
        plan.html = self
            .html
            .iter()
            .filter(|entry| entry.filter.domains.matches(host, domain))
            .filter(|entry| !html_excepted.contains(entry.filter.selector.as_str()))
            .map(|entry| (entry.filter.raw.clone(), entry.plan.clone()))
            .collect();
        plan
    }

    fn scriptlets_for(&self, host: &str, domain: &str) -> Vec<(String, Vec<String>)> {
        let applies = |filter: &ScriptletFilter| {
            if filter.exception && filter.domains.include.is_empty() {
                return filter.domains.matches(host, domain);
            }
            filter.domains.matches(host, domain) && filter.domains.includes(host, domain)
        };
        let exceptions: Vec<&ScriptletFilter> = self
            .scriptlets
            .iter()
            .filter(|f| f.exception && applies(f))
            .collect();
        if exceptions.iter().any(|f| f.name.is_empty()) {
            return Vec::new();
        }
        let mut out: Vec<(String, Vec<String>)> = Vec::new();
        for filter in self
            .scriptlets
            .iter()
            .filter(|f| !f.exception && applies(f))
        {
            let call = (filter.name.clone(), filter.args.clone());
            let excepted = exceptions
                .iter()
                .any(|e| e.name == call.0 && (e.args.is_empty() || e.args == call.1));
            if !excepted && !out.contains(&call) {
                out.push(call);
            }
        }
        out
    }

    /// The response headers to remove from a document at `host`.
    pub fn removed_headers(&self, host: &str, domain: &str) -> Vec<String> {
        let excepted: Vec<&str> = self
            .headers
            .iter()
            .filter(|(domains, _, exception)| {
                *exception && (domains.include.is_empty() || domains.includes(host, domain))
            })
            .map(|(_, header, _)| header.as_str())
            .collect();
        let mut out: Vec<String> = Vec::new();
        for (domains, header, exception) in &self.headers {
            if !exception
                && domains.matches(host, domain)
                && !excepted.contains(&header.as_str())
                && !out.contains(header)
            {
                out.push(header.clone());
            }
        }
        out
    }
}
