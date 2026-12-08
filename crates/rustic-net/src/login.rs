//! Sign-in flows, third-party cookie policy, OAuth popup handoff state, and
//! W3C Storage Access API grants (`web.login`).
//!
//! Rustic blocks unpartitioned third-party cookies by default while allowing
//! standards-compliant cross-site sign-in (SSO / OAuth / federated login)
//! through:
//! 1. Partitioned cookies (CHIPS) keyed by top-level site.
//! 2. Bounded Storage Access API grants `(top_level_site, embedded_origin)`
//!    granted via user-activated `document.requestStorageAccess()`.
//! 3. Bounded OAuth popup sessions: when a user activates an OAuth sign-in
//!    popup (`window.open` to an identity provider that redirects back or
//!    delivers an authorization result via `postMessage`), a short-lived
//!    unpartitioned cookie access grant can be recorded for the sign-in flow.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use rustic_url::Url;

use crate::site::PublicSuffixList;

/// Maximum number of active Storage Access API grants per browser profile.
pub const MAX_STORAGE_ACCESS_GRANTS: usize = 512;
/// Maximum number of concurrent tracked OAuth popup flows.
pub const MAX_OAUTH_POPUPS: usize = 32;
/// Default lifetime of a user-granted Storage Access permission (30 days).
pub const DEFAULT_GRANT_TTL: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// Default lifetime of an OAuth popup heuristic grant (30 minutes).
pub const DEFAULT_OAUTH_GRANT_TTL: Duration = Duration::from_secs(30 * 60);

/// Browser-wide policy for unpartitioned third-party cookies.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ThirdPartyCookiePolicy {
    /// Block unpartitioned third-party cookies unless a Storage Access grant
    /// or per-site exception exists (Brave-comparable default).
    #[default]
    BlockWithStorageAccess,
    /// Block all unpartitioned third-party cookies even with Storage Access
    /// requests (strict mode).
    BlockAll,
    /// Allow third-party cookies subject only to standard `SameSite` rules.
    AllowAll,
}

/// Decision for whether unpartitioned cookies may be sent/stored for an
/// embedded cross-site request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CookieAccessDecision {
    /// First-party (same-site) request: full unpartitioned cookie access.
    FirstParty,
    /// Third-party request allowed by explicit Storage Access grant or policy.
    AllowedThirdParty,
    /// Third-party request restricted to CHIPS partitioned cookies only.
    PartitionedOnly,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct GrantKey {
    top_level_site: String,
    embedded_origin: String,
}

/// Reason a Storage Access grant was created.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GrantSource {
    /// Explicit `document.requestStorageAccess()` prompt approval.
    StorageAccessApi,
    /// User-activated OAuth popup flow (`window.open` + identity provider).
    OAuthPopupFlow,
}

#[derive(Clone, Debug)]
struct GrantRecord {
    source: GrantSource,
    expires_at: Instant,
}

/// Bounded store of `(top_level_site, embedded_origin)` Storage Access grants.
#[derive(Debug)]
pub struct StorageAccessGrantStore {
    policy: ThirdPartyCookiePolicy,
    grants: BTreeMap<GrantKey, GrantRecord>,
}

impl Default for StorageAccessGrantStore {
    fn default() -> Self {
        Self::new(ThirdPartyCookiePolicy::default())
    }
}

impl StorageAccessGrantStore {
    /// Create an empty grant store with the given third-party cookie policy.
    pub fn new(policy: ThirdPartyCookiePolicy) -> Self {
        Self {
            policy,
            grants: BTreeMap::new(),
        }
    }

    /// Current third-party cookie policy.
    pub fn policy(&self) -> ThirdPartyCookiePolicy {
        self.policy
    }

    /// Update the third-party cookie policy.
    pub fn set_policy(&mut self, policy: ThirdPartyCookiePolicy) {
        self.policy = policy;
    }

    /// Derive the canonical registrable site string (`scheme://registrable-domain`)
    /// for `url`.
    pub fn site_key(url: &Url, psl: &PublicSuffixList) -> Option<String> {
        let host = url.host()?.serialize();
        let reg = psl.registrable_domain(&host).unwrap_or(&host);
        Some(format!("{}://{reg}", url.scheme()))
    }

    /// Derive the canonical origin string (`scheme://host[:port]`) for `url`.
    pub fn origin_key(url: &Url) -> Option<String> {
        let host = url.host()?.serialize();
        match url.port() {
            Some(port) => Some(format!("{}://{host}:{port}", url.scheme())),
            None => Some(format!("{}://{host}", url.scheme())),
        }
    }

    /// Decide cookie access for a request to `request_url` embedded under
    /// `top_level_url`.
    pub fn decide_cookie_access(
        &self,
        top_level_url: &Url,
        request_url: &Url,
        psl: &PublicSuffixList,
        now: Instant,
    ) -> CookieAccessDecision {
        let Some(top_site) = Self::site_key(top_level_url, psl) else {
            return CookieAccessDecision::PartitionedOnly;
        };
        let Some(req_site) = Self::site_key(request_url, psl) else {
            return CookieAccessDecision::PartitionedOnly;
        };
        if top_site == req_site {
            return CookieAccessDecision::FirstParty;
        }
        match self.policy {
            ThirdPartyCookiePolicy::AllowAll => CookieAccessDecision::AllowedThirdParty,
            ThirdPartyCookiePolicy::BlockAll => CookieAccessDecision::PartitionedOnly,
            ThirdPartyCookiePolicy::BlockWithStorageAccess => {
                let Some(origin) = Self::origin_key(request_url) else {
                    return CookieAccessDecision::PartitionedOnly;
                };
                if self.has_grant(&top_site, &origin, now) {
                    CookieAccessDecision::AllowedThirdParty
                } else {
                    CookieAccessDecision::PartitionedOnly
                }
            }
        }
    }

    /// Check whether a non-expired grant exists for `(top_level_site, embedded_origin)`.
    pub fn has_grant(&self, top_level_site: &str, embedded_origin: &str, now: Instant) -> bool {
        if self.policy == ThirdPartyCookiePolicy::BlockAll {
            return false;
        }
        let key = GrantKey {
            top_level_site: top_level_site.to_owned(),
            embedded_origin: embedded_origin.to_owned(),
        };
        self.grants
            .get(&key)
            .is_some_and(|record| record.expires_at > now)
    }

    /// Grant unpartitioned storage access for `(top_level_site, embedded_origin)`.
    /// Returns `false` if blocked by `BlockAll` policy or invalid empty keys.
    pub fn grant(
        &mut self,
        top_level_site: &str,
        embedded_origin: &str,
        source: GrantSource,
        ttl: Duration,
        now: Instant,
    ) -> bool {
        if self.policy == ThirdPartyCookiePolicy::BlockAll
            || top_level_site.is_empty()
            || embedded_origin.is_empty()
        {
            return false;
        }
        self.prune_expired(now);
        let key = GrantKey {
            top_level_site: top_level_site.to_owned(),
            embedded_origin: embedded_origin.to_owned(),
        };
        if !self.grants.contains_key(&key) && self.grants.len() >= MAX_STORAGE_ACCESS_GRANTS {
            if let Some(oldest) = self
                .grants
                .iter()
                .min_by_key(|(_, rec)| rec.expires_at)
                .map(|(k, _)| k.clone())
            {
                self.grants.remove(&oldest);
            }
        }
        self.grants.insert(
            key,
            GrantRecord {
                source,
                expires_at: now + ttl,
            },
        );
        true
    }

    /// Revoke all grants involving `site_or_origin`.
    pub fn revoke_for(&mut self, site_or_origin: &str) {
        self.grants.retain(|k, _| {
            k.top_level_site != site_or_origin && k.embedded_origin != site_or_origin
        });
    }

    /// Return the source of an active grant, if any.
    pub fn grant_source(
        &self,
        top_level_site: &str,
        embedded_origin: &str,
        now: Instant,
    ) -> Option<GrantSource> {
        let key = GrantKey {
            top_level_site: top_level_site.to_owned(),
            embedded_origin: embedded_origin.to_owned(),
        };
        self.grants
            .get(&key)
            .filter(|rec| rec.expires_at > now)
            .map(|rec| rec.source)
    }

    /// Remove expired grants.
    pub fn prune_expired(&mut self, now: Instant) {
        self.grants.retain(|_, rec| rec.expires_at > now);
    }

    /// Total number of stored grants.
    pub fn len(&self) -> usize {
        self.grants.len()
    }

    /// Whether no grants are stored.
    pub fn is_empty(&self) -> bool {
        self.grants.is_empty()
    }
}

/// State of an active OAuth popup sign-in flow initiated via `window.open`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OAuthPopupFlow {
    /// Unique popup identifier.
    pub popup_id: u64,
    /// Relying-party (opener) origin.
    pub opener_origin: String,
    /// Identity-provider origin opened in the popup.
    pub idp_origin: String,
    /// Whether `opener` is preserved (not severed by `noopener` or COOP).
    pub has_opener: bool,
    /// Whether the popup has completed its callback/postMessage handoff.
    pub completed: bool,
}

/// Tracks active user-initiated OAuth popups and enforces origin matching on
/// `postMessage` token handoff and optional temporary Storage Access grants.
#[derive(Debug, Default)]
pub struct OAuthPopupTracker {
    next_id: u64,
    flows: Vec<OAuthPopupFlow>,
}

impl OAuthPopupTracker {
    /// Create an empty popup tracker.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a popup opened with transient user activation. Returns `None`
    /// if the concurrent popup limit [`MAX_OAUTH_POPUPS`] is reached or if
    /// `has_user_activation` is `false`.
    pub fn open_popup(
        &mut self,
        opener_url: &Url,
        idp_url: &Url,
        has_user_activation: bool,
        noopener: bool,
    ) -> Option<OAuthPopupFlow> {
        if !has_user_activation || self.flows.len() >= MAX_OAUTH_POPUPS {
            return None;
        }
        let opener_origin = StorageAccessGrantStore::origin_key(opener_url)?;
        let idp_origin = StorageAccessGrantStore::origin_key(idp_url)?;
        self.next_id = self.next_id.saturating_add(1);
        let flow = OAuthPopupFlow {
            popup_id: self.next_id,
            opener_origin,
            idp_origin,
            has_opener: !noopener,
            completed: false,
        };
        self.flows.push(flow.clone());
        Some(flow)
    }

    /// Verify a `window.opener.postMessage(payload, targetOrigin)` callback
    /// from `popup_id` and record an OAuth Storage Access grant on `grants` if
    /// the target origin matches the opener origin.
    pub fn complete_post_message(
        &mut self,
        popup_id: u64,
        target_origin: &str,
        opener_url: &Url,
        psl: &PublicSuffixList,
        grants: &mut StorageAccessGrantStore,
        now: Instant,
    ) -> Result<(), &'static str> {
        let Some(flow) = self.flows.iter_mut().find(|f| f.popup_id == popup_id) else {
            return Err("unknown OAuth popup");
        };
        if !flow.has_opener {
            return Err("popup opener was severed");
        }
        if target_origin != "*" && target_origin != flow.opener_origin {
            return Err("postMessage targetOrigin does not match opener origin");
        }
        flow.completed = true;
        if let Some(top_site) = StorageAccessGrantStore::site_key(opener_url, psl) {
            grants.grant(
                &top_site,
                &flow.idp_origin,
                GrantSource::OAuthPopupFlow,
                DEFAULT_OAUTH_GRANT_TTL,
                now,
            );
        }
        Ok(())
    }

    /// Close and remove a popup by ID.
    pub fn close_popup(&mut self, popup_id: u64) -> bool {
        let before = self.flows.len();
        self.flows.retain(|f| f.popup_id != popup_id);
        self.flows.len() != before
    }

    /// Number of currently open tracked popups.
    pub fn active_count(&self) -> usize {
        self.flows.len()
    }
}
