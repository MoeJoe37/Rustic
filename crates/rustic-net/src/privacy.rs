//! Default tracking, bounce-tracking, Global Privacy Control, and referrer
//! privacy defenses (M10 `security.privacy`).
//!
//! Rustic enables privacy protections by default:
//! - Query-parameter tracking stripping ([`strip_tracking_parameters`]) removes
//!   well-known cross-site click/campaign identifiers while preserving
//!   non-tracking parameters, parameter order, and URL validity.
//! - Bounce-tracking mitigation ([`BounceTracker`], PrivacyCG Bounce Tracking
//!   Mitigations) tracks redirect chains and schedules ephemeral state/cookie
//!   clearance for intermediate origins that write state without user
//!   interaction, while exempting origins with recorded user interaction.
//! - Global Privacy Control ([`apply_default_privacy_headers`], W3C Global
//!   Privacy Control §3) emits `Sec-GPC: 1` by default.
//! - Cross-site referrer trimming ([`trim_cross_site_referrer`], W3C Referrer
//!   Policy §3) enforces `strict-origin-when-cross-origin` (origin-only
//!   cross-origin, stripped on HTTPS -> HTTP downgrade).

use std::collections::HashMap;
use std::time::{Duration, Instant};

use rustic_url::Url;

use crate::Headers;
use crate::referrer::{ReferrerPolicy, determine_referrer};

/// Default grace period before a suspected bounce tracker's state is due for
/// clearance (1 hour, matching PrivacyCG Bounce Tracking Mitigations).
pub const DEFAULT_BOUNCE_GRACE_PERIOD: Duration = Duration::from_secs(60 * 60);

/// Maximum number of origins tracked in [`BounceTracker`] maps (bounded memory).
pub const MAX_TRACKED_ORIGINS: usize = 4096;

/// Maximum number of hops retained for one active redirect chain.
pub const MAX_REDIRECT_CHAIN_HOPS: usize = 64;

/// Well-known cross-site tracking query parameters stripped by default.
pub const TRACKING_PARAMETERS: &[&str] = &[
    "fbclid",
    "gclid",
    "dclid",
    "msclkid",
    "mc_eid",
    "yclid",
    "igshid",
    "mkt_tok",
    "_hsenc",
    "_hsmi",
    "vero_id",
    "oly_enc_id",
    "oly_anon_id",
    "rb_clickid",
    "s_cid",
    "wickedid",
    "twclid",
    "ttclid",
    "gbraid",
    "wbraid",
];

/// Default privacy defense toggles for Rustic sessions.
///
/// [`PrivacyPolicy::default`] enables every defense by default.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PrivacyPolicy {
    /// Strip well-known cross-site tracking query parameters from URLs.
    pub strip_tracking_params: bool,
    /// Mitigate bounce tracking by scheduling clearance for stateful
    /// non-interactive redirect intermediaries.
    pub bounce_tracking_mitigation: bool,
    /// Emit `Sec-GPC: 1` on outgoing HTTP(S) requests.
    pub global_privacy_control: bool,
    /// Trim cross-site referrers using `strict-origin-when-cross-origin`.
    pub cross_site_referrer_trimming: bool,
    /// Enable deterministic per-session-per-site fingerprinting farbling.
    pub farbling_enabled: bool,
}

impl Default for PrivacyPolicy {
    fn default() -> Self {
        Self {
            strip_tracking_params: true,
            bounce_tracking_mitigation: true,
            global_privacy_control: true,
            cross_site_referrer_trimming: true,
            farbling_enabled: true,
        }
    }
}

impl PrivacyPolicy {
    /// A policy with every optional privacy defense disabled (e.g. for
    /// diagnostic or compatibility comparisons).
    pub const fn disabled() -> Self {
        Self {
            strip_tracking_params: false,
            bounce_tracking_mitigation: false,
            global_privacy_control: false,
            cross_site_referrer_trimming: false,
            farbling_enabled: false,
        }
    }
}

/// Whether `name` matches one of [`TRACKING_PARAMETERS`] (ASCII
/// case-insensitive).
pub fn is_tracking_parameter(name: &str) -> bool {
    TRACKING_PARAMETERS
        .iter()
        .any(|&param| name.eq_ignore_ascii_case(param))
}

/// Strip well-known cross-site tracking query parameters from `url`, preserving
/// all non-tracking query parameters, their order, and URL validity.
///
/// Non-HTTP(S) URLs and URLs with no tracking parameters are returned
/// unchanged.
pub fn strip_tracking_parameters(url: &Url) -> Url {
    if !matches!(url.scheme(), "http" | "https") {
        return url.clone();
    }
    let Some(query) = url.query() else {
        return url.clone();
    };
    if query.is_empty() {
        return url.clone();
    }

    let mut kept = Vec::new();
    let mut removed_any = false;
    for segment in query.split('&') {
        let name = segment.split_once('=').map_or(segment, |(k, _)| k);
        if is_tracking_parameter(name) {
            removed_any = true;
        } else {
            kept.push(segment);
        }
    }

    if !removed_any {
        return url.clone();
    }

    let without_fragment = url.serialize_without_fragment();
    let base = match without_fragment.find('?') {
        Some(idx) => &without_fragment[..idx],
        None => without_fragment.as_str(),
    };

    let mut rebuilt = String::with_capacity(without_fragment.len());
    rebuilt.push_str(base);
    if !kept.is_empty() {
        rebuilt.push('?');
        for (i, segment) in kept.iter().enumerate() {
            if i > 0 {
                rebuilt.push('&');
            }
            rebuilt.push_str(segment);
        }
    }
    if let Some(fragment) = url.fragment() {
        rebuilt.push('#');
        rebuilt.push_str(fragment);
    }

    Url::parse(&rebuilt, None).unwrap_or_else(|_| url.clone())
}

/// Strip tracking query parameters from `url` when `policy.strip_tracking_params`
/// is enabled.
pub fn strip_tracking_parameters_with_policy(url: &Url, policy: &PrivacyPolicy) -> Url {
    if policy.strip_tracking_params {
        strip_tracking_parameters(url)
    } else {
        url.clone()
    }
}

/// Apply default privacy request headers (currently `Sec-GPC: 1` when
/// [`PrivacyPolicy::global_privacy_control`] is enabled).
pub fn apply_default_privacy_headers(headers: &mut Headers, policy: &PrivacyPolicy) {
    if policy.global_privacy_control {
        headers.remove("Sec-GPC");
        let _ = headers.append("Sec-GPC", b"1");
    }
}

/// Enforce `strict-origin-when-cross-origin` referrer trimming for a request
/// from `referrer` to `target`:
/// - Same-origin: full referrer (without credentials or fragment).
/// - Cross-origin HTTPS -> HTTPS (or HTTP -> HTTP / HTTP -> HTTPS): origin
///   only (`scheme://host[:port]/`).
/// - HTTPS -> HTTP downgrade: `None` (stripped).
/// - Non-HTTP(S) referrer: `None`.
pub fn trim_cross_site_referrer(referrer: &Url, target: &Url) -> Option<String> {
    determine_referrer(
        referrer,
        target,
        ReferrerPolicy::StrictOriginWhenCrossOrigin,
    )
}

/// One hop in an active navigation redirect chain.
#[derive(Clone, Debug, Eq, PartialEq)]
struct RedirectHop {
    origin: String,
    wrote_state: bool,
}

/// Bounce-tracking detector and clearance scheduler (PrivacyCG Bounce Tracking
/// Mitigations).
///
/// Tracks navigation redirect chains and records intermediate origins that
/// write cookies or storage without prior user interaction on that origin.
/// Origins with recorded user interaction are exempt from bounce-tracker
/// clearance.
#[derive(Clone, Debug)]
pub struct BounceTracker {
    grace_period: Duration,
    /// Origins with recorded user interaction (`origin -> last interaction`).
    user_interactions: HashMap<String, Instant>,
    /// Suspected bounce trackers awaiting clearance (`origin -> detected_at`).
    suspected: HashMap<String, Instant>,
    /// Active navigation redirect chain (origin + whether it wrote state).
    active_chain: Vec<RedirectHop>,
}

impl Default for BounceTracker {
    fn default() -> Self {
        Self::new(DEFAULT_BOUNCE_GRACE_PERIOD)
    }
}

impl BounceTracker {
    /// Create a bounce tracker with the given clearance grace period.
    pub fn new(grace_period: Duration) -> Self {
        Self {
            grace_period,
            user_interactions: HashMap::new(),
            suspected: HashMap::new(),
            active_chain: Vec::new(),
        }
    }

    /// Configured grace period before a suspected bounce tracker becomes due
    /// for storage/cookie clearance.
    pub fn grace_period(&self) -> Duration {
        self.grace_period
    }

    /// Record a trusted user interaction on `origin`, exempting it from
    /// bounce-tracker clearance and removing any pending bounce flag.
    pub fn record_user_interaction(&mut self, origin: &str, now: Instant) {
        let Some(key) = normalize_origin_key(origin) else {
            return;
        };
        self.suspected.remove(&key);
        if self.user_interactions.len() >= MAX_TRACKED_ORIGINS
            && !self.user_interactions.contains_key(&key)
        {
            if let Some(oldest) = self
                .user_interactions
                .iter()
                .min_by_key(|(_, ts)| *ts)
                .map(|(k, _)| k.clone())
            {
                self.user_interactions.remove(&oldest);
            }
        }
        self.user_interactions.insert(key, now);
    }

    /// Whether `origin` has recorded user interaction and is therefore exempt
    /// from bounce-tracker clearance.
    pub fn has_user_interaction(&self, origin: &str) -> bool {
        normalize_origin_key(origin).is_some_and(|key| self.user_interactions.contains_key(&key))
    }

    /// Begin tracking a navigation redirect chain starting from
    /// `initial_origin`.
    pub fn begin_navigation(&mut self, initial_origin: &str) {
        self.active_chain.clear();
        if let Some(key) = normalize_origin_key(initial_origin) {
            self.active_chain.push(RedirectHop {
                origin: key,
                wrote_state: false,
            });
        }
    }

    /// Record an intermediate redirect hop on `origin` and whether it wrote
    /// cookies or storage (`wrote_state`).
    pub fn note_redirect_hop(&mut self, origin: &str, wrote_state: bool) {
        if self.active_chain.len() >= MAX_REDIRECT_CHAIN_HOPS {
            return;
        }
        if let Some(key) = normalize_origin_key(origin) {
            self.active_chain.push(RedirectHop {
                origin: key,
                wrote_state,
            });
        }
    }

    /// Commit the active redirect chain at `final_origin` and flag any
    /// stateful intermediate origin that lacks user interaction.
    pub fn commit_navigation(&mut self, final_origin: &str, now: Instant) {
        let Some(final_key) = normalize_origin_key(final_origin) else {
            self.active_chain.clear();
            return;
        };
        let initial_key = self.active_chain.first().map(|h| h.origin.clone());
        let hops = std::mem::take(&mut self.active_chain);
        for hop in hops.into_iter().skip(1) {
            if !hop.wrote_state {
                continue;
            }
            if hop.origin == final_key || initial_key.as_deref() == Some(hop.origin.as_str()) {
                continue;
            }
            self.flag_bounce_origin(hop.origin, now);
        }
    }

    /// Record a complete redirect chain `(origin, wrote_state)` in one call.
    ///
    /// A chain with fewer than 3 hops has no intermediate redirect hop and
    /// flags nothing. Intermediate hops (strictly between the first and last
    /// hop) that wrote cookies/storage and differ from both the initial and
    /// final origins are flagged unless they have recorded user interaction.
    pub fn record_redirect_chain(&mut self, hops: &[(&str, bool)], now: Instant) {
        if hops.len() < 3 {
            return;
        }
        let initial_key = normalize_origin_key(hops[0].0);
        let final_key = normalize_origin_key(hops[hops.len() - 1].0);
        for &(origin, wrote_state) in &hops[1..hops.len() - 1] {
            if !wrote_state {
                continue;
            }
            let Some(key) = normalize_origin_key(origin) else {
                continue;
            };
            if initial_key.as_deref() == Some(key.as_str())
                || final_key.as_deref() == Some(key.as_str())
            {
                continue;
            }
            self.flag_bounce_origin(key, now);
        }
    }

    fn flag_bounce_origin(&mut self, origin: String, now: Instant) {
        if self.user_interactions.contains_key(&origin) {
            return;
        }
        if self.suspected.len() >= MAX_TRACKED_ORIGINS && !self.suspected.contains_key(&origin) {
            if let Some(oldest) = self
                .suspected
                .iter()
                .min_by_key(|(_, ts)| *ts)
                .map(|(k, _)| k.clone())
            {
                self.suspected.remove(&oldest);
            }
        }
        self.suspected.entry(origin).or_insert(now);
    }

    /// Origins currently flagged as bounce trackers whose grace period has
    /// elapsed at `now`, sorted deterministically.
    pub fn due_for_clearance(&self, now: Instant) -> Vec<String> {
        let mut due: Vec<String> = self
            .suspected
            .iter()
            .filter(|(origin, detected_at)| {
                !self.user_interactions.contains_key(*origin)
                    && now.saturating_duration_since(**detected_at) >= self.grace_period
            })
            .map(|(origin, _)| origin.clone())
            .collect();
        due.sort();
        due
    }

    /// Return and remove all bounce-tracker origins due for clearance at `now`.
    pub fn drain_due_for_clearance(&mut self, now: Instant) -> Vec<String> {
        let due = self.due_for_clearance(now);
        for origin in &due {
            self.suspected.remove(origin);
        }
        due
    }

    /// Mark `origin` as cleared, removing it from the suspected bounce-tracker
    /// set.
    pub fn mark_cleared(&mut self, origin: &str) {
        if let Some(key) = normalize_origin_key(origin) {
            self.suspected.remove(&key);
        }
    }

    /// Number of origins currently flagged as suspected bounce trackers.
    pub fn pending_count(&self) -> usize {
        self.suspected.len()
    }
}

fn normalize_origin_key(origin: &str) -> Option<String> {
    let trimmed = origin.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(url) = Url::parse(trimmed, None) {
        let parsed_origin = url.origin();
        if !parsed_origin.is_opaque() {
            return Some(parsed_origin.serialize());
        }
    }
    None
}
