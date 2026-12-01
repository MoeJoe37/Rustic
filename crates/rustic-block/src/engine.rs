//! The content blocker in the network broker (BLK-04): static filters,
//! dynamic rules and switches, consulted on every hop of every fetch.
//!
//! The engine's indexes are immutable once built; [`BlockEngine::publish`]
//! builds new ones and swaps them in one step, so a fetch sees one
//! consistent filter generation per hop, and a failed list update never
//! leaves a half-applied set. Decisions never grant authority: a block is a
//! cancel, a redirect resource is delivered through the fetcher's ordinary
//! CORS and resource-policy checks, and header changes cannot touch the
//! broker's protected fields.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use rustic_net::Headers;
use rustic_net::ResponseHead;
use rustic_net::fetch::Destination;
use rustic_net::intercept::{
    BeforeRequest, Completion, HeadersReceived, InterceptRequest, RequestInterceptor,
};
use rustic_net::site::PublicSuffixList;
use rustic_url::Url;

use crate::cosmetic::{CosmeticIndex, CosmeticPlan};
use crate::dynamic::{Action, DynamicRules, Switch};
use crate::filter::{Filter, TypeMask, types};
use crate::logger::{Logger, Outcome};
use crate::network::{DocumentState, IndexedMatcher, Matcher, Verdict, header_block};
use crate::request::{BlockRequest, domain_of, host_text};
use crate::resources::redirect_resource;

/// Media responses larger than this are blocked where `no-large-media` is
/// on (uBlock Origin's default, 50 KiB).
pub const DEFAULT_LARGE_MEDIA_BYTES: u64 = 50 * 1024;

/// The policy `no-scripting` adds to documents.
pub const NO_SCRIPTING_CSP: &str = "script-src 'none'";
/// The policy an `inline-script block` rule adds to documents.
pub const NO_INLINE_SCRIPT_CSP: &str = "script-src * blob: data: 'unsafe-eval'";

/// One published filter generation.
#[derive(Debug, Default)]
struct Generation {
    number: u64,
    network: Arc<IndexedMatcher>,
    cosmetic: Arc<CosmeticIndex>,
    rules: DynamicRules,
}

/// What publishing a filter set did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PublishReport {
    /// The new generation's number.
    pub generation: u64,
    /// Network filters indexed (after `badfilter` and duplicates).
    pub network_filters: usize,
    /// Cosmetic filters indexed.
    pub cosmetic_filters: usize,
    /// Filters refused at indexing (raw lines, at most 100).
    pub refused: Vec<String>,
}

/// Settings that are not filters.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EngineSettings {
    /// The power switch: off disables everything.
    pub enabled: bool,
    /// The `no-large-media` threshold.
    pub large_media_bytes: u64,
}

impl Default for EngineSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            large_media_bytes: DEFAULT_LARGE_MEDIA_BYTES,
        }
    }
}

/// The content blocker for one profile.
#[derive(Debug)]
pub struct BlockEngine {
    psl: PublicSuffixList,
    private: bool,
    generation: RwLock<Arc<Generation>>,
    settings: RwLock<EngineSettings>,
    logger: Mutex<Logger>,
    blocked_by_host: Mutex<HashMap<String, u64>>,
}

fn kind_of(destination: Destination, navigation: bool) -> TypeMask {
    match destination {
        Destination::Document if navigation => types::DOCUMENT,
        Destination::Document | Destination::Iframe => types::SUBDOCUMENT,
        Destination::Style => types::STYLESHEET,
        Destination::Script
        | Destination::Worker
        | Destination::SharedWorker
        | Destination::ServiceWorker => types::SCRIPT,
        Destination::Image => types::IMAGE,
        Destination::Font => types::FONT,
        Destination::Audio | Destination::Video | Destination::Track => types::MEDIA,
        Destination::Ping => types::PING,
        Destination::Empty => types::XHR,
        Destination::WebSocket => types::WEBSOCKET,
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl BlockEngine {
    /// An engine with no filters (`private`: a private profile, whose log
    /// is never exported).
    pub fn new(psl: PublicSuffixList, private: bool) -> Self {
        Self {
            psl,
            private,
            generation: RwLock::new(Arc::new(Generation::default())),
            settings: RwLock::new(EngineSettings::default()),
            logger: Mutex::new(Logger::default()),
            blocked_by_host: Mutex::new(HashMap::new()),
        }
    }

    fn current(&self) -> Arc<Generation> {
        Arc::clone(
            &self
                .generation
                .read()
                .unwrap_or_else(PoisonError::into_inner),
        )
    }

    /// Build indexes for `filters` and `rules` and make them current.
    pub fn publish(&self, filters: Vec<Filter>, rules: DynamicRules) -> PublishReport {
        let (cosmetic, mut refused) = CosmeticIndex::new(&filters);
        let network_filters: Vec<_> = filters
            .into_iter()
            .filter_map(|filter| match filter {
                Filter::Network(network) => Some(*network),
                _ => None,
            })
            .collect();
        let offered = network_filters.len();
        let network = IndexedMatcher::new(network_filters);
        let indexed = network.filters().len();
        if indexed < offered {
            refused.push(format!(
                "{} network filters cancelled or duplicated",
                offered - indexed
            ));
        }
        refused.truncate(100);
        let mut slot = self
            .generation
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        let number = slot.number + 1;
        let report = PublishReport {
            generation: number,
            network_filters: indexed,
            cosmetic_filters: cosmetic.len(),
            refused,
        };
        *slot = Arc::new(Generation {
            number,
            network: Arc::new(network),
            cosmetic: Arc::new(cosmetic),
            rules,
        });
        report
    }

    /// Replace only the dynamic rules (switches, trusted sites, firewall).
    pub fn set_rules(&self, rules: DynamicRules) {
        let mut slot = self
            .generation
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        let old = Arc::clone(&slot);
        *slot = Arc::new(Generation {
            number: old.number + 1,
            network: Arc::clone(&old.network),
            cosmetic: Arc::clone(&old.cosmetic),
            rules,
        });
    }

    /// The current dynamic rules.
    pub fn rules(&self) -> DynamicRules {
        self.current().rules.clone()
    }

    /// The current generation number.
    pub fn generation(&self) -> u64 {
        self.current().number
    }

    /// The settings.
    pub fn settings(&self) -> EngineSettings {
        *self.settings.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// Change the settings.
    pub fn set_settings(&self, settings: EngineSettings) {
        *self
            .settings
            .write()
            .unwrap_or_else(PoisonError::into_inner) = settings;
    }

    /// Run `with` on the logger.
    pub fn with_logger<T>(&self, with: impl FnOnce(&mut Logger) -> T) -> T {
        with(&mut lock(&self.logger))
    }

    /// Requests blocked on pages at `host` since start (the popup's count).
    pub fn blocked_on(&self, host: &str) -> u64 {
        lock(&self.blocked_by_host).get(host).copied().unwrap_or(0)
    }

    fn document_url(request: &InterceptRequest<'_>) -> Option<Url> {
        if request.navigation && request.destination == Destination::Document {
            return None;
        }
        let origin = request.initiator.serialize();
        Url::parse(&format!("{origin}/"), None).ok()
    }

    fn document_state(&self, generation: &Generation, request: &BlockRequest) -> DocumentState {
        let Ok(url) = Url::parse(&request.document_url, None) else {
            return DocumentState::default();
        };
        let document = BlockRequest::new(&self.psl, &url, None, types::DOCUMENT, "GET");
        generation.network.document_state(&document)
    }

    /// The decision for a request to `url` of `kind` from the document at
    /// `document` (`None`: a top-level navigation). Logged.
    pub fn decide(
        &self,
        url: &Url,
        document: Option<&Url>,
        kind: TypeMask,
        method: &str,
    ) -> (Verdict, Option<String>) {
        let request = BlockRequest::new(&self.psl, url, document, kind, method);
        let (verdict, filter) = self.decide_request(&request);
        let outcome = match verdict {
            Verdict::Allow => Outcome::Allowed,
            Verdict::Block => Outcome::Blocked,
            Verdict::Redirect(_) | Verdict::RemoveParam(_) => Outcome::Redirected,
        };
        self.log(&request, outcome, filter.as_deref());
        (verdict, filter)
    }

    fn log(&self, request: &BlockRequest, outcome: Outcome, filter: Option<&str>) {
        if matches!(outcome, Outcome::Blocked | Outcome::Redirected) {
            *lock(&self.blocked_by_host)
                .entry(request.document_host.clone())
                .or_default() += 1;
        }
        lock(&self.logger).record(
            &request.document_host,
            &request.url,
            request.kind,
            outcome,
            filter,
            self.private,
        );
    }

    fn decide_request(&self, request: &BlockRequest) -> (Verdict, Option<String>) {
        if !self.settings().enabled {
            return (Verdict::Allow, None);
        }
        let generation = self.current();
        let rules = &generation.rules;
        if rules.is_trusted(&request.document_host) {
            return (Verdict::Allow, Some("trusted site".to_owned()));
        }
        let switch = |switch: Switch| rules.switch(switch, &request.document_host);
        if request.kind == types::SCRIPT && switch(Switch::NoScripting) {
            return (Verdict::Block, Some("no-scripting".to_owned()));
        }
        if request.kind == types::FONT
            && request.host != request.document_host
            && switch(Switch::NoRemoteFonts)
        {
            return (Verdict::Block, Some("no-remote-fonts".to_owned()));
        }
        if request.kind == types::CSP_REPORT && switch(Switch::NoCspReports) {
            return (Verdict::Block, Some("no-csp-reports".to_owned()));
        }
        if request.kind == types::POPUP && switch(Switch::NoPopups) {
            return (Verdict::Block, Some("no-popups".to_owned()));
        }
        match rules.evaluate(request) {
            Some((Action::Block, rule)) => return (Verdict::Block, Some(rule)),
            Some((Action::Allow, rule)) => return (Verdict::Allow, Some(rule)),
            Some((Action::Noop, _)) | None => {}
        }
        let document = self.document_state(&generation, request);
        let decision = generation.network.decide(request, &document);
        let filter = decision.filter.or(decision.exception);
        (decision.verdict, filter)
    }

    /// Whether a popup from the page at `opener` to `target` may open.
    pub fn allow_popup(&self, opener: &Url, target: &Url) -> bool {
        let (verdict, _) = self.decide(target, Some(opener), types::POPUP, "GET");
        verdict == Verdict::Allow
    }

    /// The cosmetic filters, scriptlets and HTML filters for a document.
    pub fn cosmetic_plan(&self, document: &Url) -> CosmeticPlan {
        if !self.settings().enabled {
            return CosmeticPlan::default();
        }
        let generation = self.current();
        let host = host_text(document);
        let domain = domain_of(&self.psl, &host);
        if generation.rules.is_trusted(&host)
            || generation.rules.switch(Switch::NoCosmeticFiltering, &host)
        {
            return CosmeticPlan::default();
        }
        let request = BlockRequest::new(&self.psl, document, None, types::DOCUMENT, "GET");
        let state = generation.network.document_state(&request);
        generation.cosmetic.plan(&self.psl, &host, &domain, &state)
    }

    /// The header changes for a response to `request` (`None`: none), or
    /// `Err` with the reason when the response must be blocked.
    fn response_changes(
        &self,
        request: &BlockRequest,
        head: &ResponseHead,
    ) -> Result<Option<Headers>, String> {
        let generation = self.current();
        let rules = &generation.rules;
        if rules.is_trusted(&request.document_host) {
            return Ok(None);
        }
        let fields: Vec<(String, String)> = head
            .headers()
            .iter()
            .map(|(name, value)| (name.to_owned(), String::from_utf8_lossy(value).into_owned()))
            .collect();
        let matched = generation.network.matching(request);
        if let Some(filter) = header_block(generation.network.filters(), &matched, &fields) {
            return Err(filter.to_owned());
        }
        if request.kind == types::MEDIA
            || head.headers().get("content-type").is_some_and(|t| {
                let t = String::from_utf8_lossy(t).to_ascii_lowercase();
                t.starts_with("video/") || t.starts_with("audio/")
            })
        {
            let length: Option<u64> = head
                .headers()
                .get("content-length")
                .and_then(|v| std::str::from_utf8(v).ok())
                .and_then(|v| v.trim().parse().ok());
            if rules.switch(Switch::NoLargeMedia, &request.document_host)
                && length.is_some_and(|length| length > self.settings().large_media_bytes)
            {
                return Err("no-large-media".to_owned());
            }
        }
        if request.kind & (types::DOCUMENT | types::SUBDOCUMENT) == 0 {
            return Ok(None);
        }
        let document_state = generation.network.document_state(request);
        let mut policies = if document_state.allowed_by.is_some() {
            Vec::new()
        } else {
            crate::network::decide(
                generation.network.filters(),
                &matched,
                request,
                &document_state,
            )
            .csp
        };
        // Policies for the document being loaded follow its own host.
        if rules.switch(Switch::NoScripting, &request.host) {
            policies.push(NO_SCRIPTING_CSP.to_owned());
        }
        if rules.blocks_inline_scripts(&request.host) {
            policies.push(NO_INLINE_SCRIPT_CSP.to_owned());
        }
        let removed = generation
            .cosmetic
            .removed_headers(&request.host, &request.domain);
        let removed: Vec<&String> = removed
            .iter()
            .filter(|name| head.headers().get(name).is_some())
            .collect();
        if policies.is_empty() && removed.is_empty() {
            return Ok(None);
        }
        let mut headers = Headers::new();
        for (name, value) in head.headers().iter() {
            if !removed
                .iter()
                .any(|removed| removed.eq_ignore_ascii_case(name))
            {
                let _ = headers.append(name, value);
            }
        }
        for policy in policies {
            let _ = headers.append("Content-Security-Policy", policy.as_bytes());
        }
        Ok(Some(headers))
    }

    fn request_facts(&self, request: &InterceptRequest<'_>) -> BlockRequest {
        let document = Self::document_url(request);
        let kind = kind_of(request.destination, request.navigation);
        let mut facts = BlockRequest::new(
            &self.psl,
            request.url,
            document.as_ref(),
            kind,
            request.method,
        );
        if document.is_none() {
            // A navigation's own policies follow its URL.
            facts.document_url = request.url.serialize();
        }
        facts
    }
}

impl RequestInterceptor for BlockEngine {
    fn before_request(&self, request: &InterceptRequest<'_>) -> BeforeRequest {
        let facts = self.request_facts(request);
        let (verdict, filter) = self.decide_request(&facts);
        let (outcome, answer) = match verdict {
            Verdict::Allow => (Outcome::Allowed, BeforeRequest::Continue),
            Verdict::Block => (Outcome::Blocked, BeforeRequest::Cancel),
            Verdict::Redirect(resource) => match redirect_resource(&resource) {
                Some(resource) => (
                    Outcome::Redirected,
                    BeforeRequest::Substitute {
                        content_type: resource.content_type.to_owned(),
                        body: resource.body.to_vec(),
                    },
                ),
                // An unknown resource is a plain block.
                None => (Outcome::Blocked, BeforeRequest::Cancel),
            },
            Verdict::RemoveParam(url) => match Url::parse(&url, None) {
                Ok(url) if url.serialize() != facts.url => {
                    (Outcome::Redirected, BeforeRequest::Redirect(url))
                }
                _ => (Outcome::Allowed, BeforeRequest::Continue),
            },
        };
        if outcome != Outcome::Allowed || filter.is_some() {
            self.log(&facts, outcome, filter.as_deref());
        }
        answer
    }

    fn headers_received(
        &self,
        request: &InterceptRequest<'_>,
        head: &ResponseHead,
    ) -> HeadersReceived {
        if !self.settings().enabled {
            return HeadersReceived::Continue;
        }
        let facts = self.request_facts(request);
        match self.response_changes(&facts, head) {
            Ok(None) => HeadersReceived::Continue,
            Ok(Some(headers)) => {
                self.log(&facts, Outcome::Modified, Some("response headers"));
                HeadersReceived::SetHeaders(headers)
            }
            Err(filter) => {
                self.log(&facts, Outcome::Blocked, Some(&filter));
                HeadersReceived::Cancel
            }
        }
    }

    fn completed(&self, _request: &InterceptRequest<'_>, _outcome: Completion) {}
}
