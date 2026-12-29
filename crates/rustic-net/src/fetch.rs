//! Fetch's main fetch for `http`/`https` over [`Transport`] (Fetch §4.1
//! "main fetch", §4.3 "HTTP fetch", §4.4 "HTTP-redirect fetch", §4.5
//! "HTTP-network-or-cache fetch" without the HTTP cache).
//!
//! [`Fetcher`] owns the [`CookieJar`] and [`PreflightCache`] of one
//! profile and runs a [`FetchRequest`] to a [`FetchResponse`]: request
//! modes, response tainting, the `Origin` header, credentials and cookies,
//! CORS-preflight requests, the CORS check on every hop, redirect
//! tainting, the Cross-Origin-Resource-Policy check and filtered responses.
//! A script-facing binding exposes only the filtered view; the engine may
//! read an opaque response's body through [`FetchResponse::into_internal`]
//! for rendering (images, no-CORS scripts), never for script.
//!
//! Every hop goes back through [`Transport::start`], so the
//! [`NetworkPolicy`](crate::NetworkPolicy) is checked for each URL.

use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rustic_url::{Origin, Url};

use crate::cookie::{CookieContext, CookieJar};
use crate::cors::{
    CorsError, CredentialsMode, PreflightCache, cors_check, cors_unsafe_request_header_names,
    exposed_header_names, is_cors_safelisted_method, is_cors_safelisted_response_header_name,
    is_forbidden_method, is_forbidden_response_header_name, normalize_method, preflight_headers,
    validate_preflight,
};
use crate::intercept::{
    BeforeRequest, Completion, HeadersReceived, InterceptRequest, RequestInterceptor,
};
use crate::redirect::{
    MAX_REDIRECTS, RedirectError, RedirectMode, location_url, rewrite_for_redirect,
};
use crate::referrer::determine_referrer;
use crate::site::{PublicSuffixList, Site, is_potentially_trustworthy_url};
use crate::{
    Exchange, Headers, NetEvent, Request, RequestError, ResponseHead, Signal, Transport,
    TransportError,
};

/// Fetch request "mode".
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RequestMode {
    /// A navigation; responses are basic.
    Navigate,
    /// Cross-origin URLs are network errors.
    SameOrigin,
    /// Cross-origin responses are opaque.
    #[default]
    NoCors,
    /// Cross-origin responses need CORS.
    Cors,
}

/// Fetch "response tainting".
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResponseTainting {
    /// Same-origin (or navigation).
    Basic,
    /// Cross-origin with CORS.
    Cors,
    /// Cross-origin without CORS.
    Opaque,
}

/// Fetch response "type".
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResponseType {
    /// Same-origin: everything but `Set-Cookie` is visible.
    Basic,
    /// CORS: safelisted and exposed headers are visible.
    Cors,
    /// No-CORS cross-origin: nothing is visible.
    Opaque,
    /// A redirect returned in manual mode: nothing is visible.
    OpaqueRedirect,
}

pub use crate::referrer::ReferrerPolicy;

/// Fetch request "destination", as sent in `Sec-Fetch-Dest`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Destination {
    /// `fetch()`, XHR and other script-initiated requests.
    #[default]
    Empty,
    /// A top-level document.
    Document,
    /// A nested document.
    Iframe,
    /// A stylesheet.
    Style,
    /// A classic or module script.
    Script,
    /// An image.
    Image,
    /// A web font.
    Font,
    /// An audio resource (`<audio>`).
    Audio,
    /// A video resource (`<video>`).
    Video,
    /// A text track (`<track>`).
    Track,
    /// A dedicated worker script (`new Worker(...)`).
    Worker,
    /// A shared worker script (`new SharedWorker(...)`).
    SharedWorker,
    /// A service worker script (`navigator.serviceWorker.register(...)`).
    ServiceWorker,
    /// A ping or beacon request (`navigator.sendBeacon(...)`, `<a ping>`).
    /// Sends `Sec-Fetch-Dest: empty` per Fetch §2.2.5 while preserving
    /// ping/beacon classification for content filters and `webRequest`.
    Ping,
    /// A WebSocket handshake (consulted by interceptors only; the
    /// handshake itself is not a fetch).
    WebSocket,
}

impl Destination {
    /// The `Sec-Fetch-Dest` token (Fetch §2.2.5 / Fetch Metadata §2.1).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Empty | Self::Ping => "empty",
            Self::Document => "document",
            Self::Iframe => "iframe",
            Self::Style => "style",
            Self::Script => "script",
            Self::Image => "image",
            Self::Font => "font",
            Self::Audio => "audio",
            Self::Video => "video",
            Self::Track => "track",
            Self::Worker => "worker",
            Self::SharedWorker => "sharedworker",
            Self::ServiceWorker => "serviceworker",
            Self::WebSocket => "websocket",
        }
    }
}

/// A Fetch request before it runs.
#[derive(Clone, Debug)]
pub struct FetchRequest {
    /// The method; the six standard methods are normalized to uppercase.
    pub method: String,
    /// The URL to fetch.
    pub url: Url,
    /// Author or engine header fields. The fetcher adds `Origin`,
    /// `Cookie` and a default `Accept`; callers apply header guards.
    pub headers: Headers,
    /// The request body.
    pub body: Vec<u8>,
    /// The request's origin (its client's origin).
    pub origin: Origin,
    /// The mode.
    pub mode: RequestMode,
    /// The credentials mode.
    pub credentials: CredentialsMode,
    /// The redirect mode.
    pub redirect: RedirectMode,
    /// The referrer policy (updated by a redirect's `Referrer-Policy`).
    pub referrer_policy: ReferrerPolicy,
    /// The referrer URL (the client's URL), or `None` for no referrer.
    pub referrer: Option<Url>,
    /// The destination.
    pub destination: Destination,
    /// Whether a navigation was caused by user activation (`Sec-Fetch-User`).
    pub user_activation: bool,
    /// Fetch "use-CORS-preflight flag" (upload listeners).
    pub use_cors_preflight: bool,
    /// The origin whose site is the request's "site for cookies"
    /// (RFC 6265bis §5.2); `None` for a browser-initiated navigation.
    pub site_for_cookies: Option<Origin>,
    /// The top-level site, for partitioned cookies; navigations use their
    /// own URL's site.
    pub top_level_site: Option<Site>,
}

impl FetchRequest {
    /// A `GET` with defaults: no-CORS, same-origin credentials, follow.
    pub fn new(url: Url, origin: Origin) -> Self {
        Self {
            method: "GET".to_owned(),
            url,
            headers: Headers::new(),
            body: Vec::new(),
            site_for_cookies: Some(origin.clone()),
            origin,
            mode: RequestMode::NoCors,
            credentials: CredentialsMode::SameOrigin,
            redirect: RedirectMode::Follow,
            referrer_policy: ReferrerPolicy::default(),
            referrer: None,
            destination: Destination::Empty,
            user_activation: false,
            use_cors_preflight: false,
            top_level_site: None,
        }
    }

    /// A browser-initiated top-level navigation to `url` (typed by the
    /// user: no referrer, `Sec-Fetch-Site: none`).
    pub fn navigation(url: Url) -> Self {
        Self {
            mode: RequestMode::Navigate,
            destination: Destination::Document,
            user_activation: true,
            credentials: CredentialsMode::Include,
            redirect: RedirectMode::Manual,
            site_for_cookies: None,
            ..Self::new(url, Origin::opaque())
        }
    }
}

/// Why a fetch is a network error. Messages carry no URL or content.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NetworkError {
    /// A hop failed in the transport, including a policy block.
    Transport(TransportError),
    /// The transport refused the request (bad method or header).
    Request(RequestError),
    /// The redirect chain was invalid.
    Redirect(RedirectError),
    /// A response head did not arrive within the head timeout.
    HeadTimeout,
    /// No body bytes arrived within the timeout.
    BodyTimeout,
    /// The method is `CONNECT`, `TRACE` or `TRACK`.
    ForbiddenMethod,
    /// The scheme is not `http` or `https`.
    UnsupportedScheme,
    /// A `same-origin` request reached another origin.
    CrossOriginSameOriginMode,
    /// A `no-cors` request with a redirect mode other than `follow`.
    NoCorsRedirectMode,
    /// The CORS check failed on a response.
    Cors(CorsError),
    /// The CORS-preflight request failed.
    Preflight(CorsError),
    /// A CORS redirect to a URL with credentials.
    RedirectWithCredentials,
    /// `Cross-Origin-Resource-Policy` blocked a no-CORS response.
    BlockedByResourcePolicy,
    /// The client's policy (CSP or mixed content) refused a hop.
    BlockedByClientPolicy,
    /// A content blocker or extension cancelled the request
    /// ([`crate::intercept`]).
    BlockedByClient,
}

impl fmt::Display for NetworkError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transport(error) => error.fmt(formatter),
            Self::Request(error) => error.fmt(formatter),
            Self::Redirect(error) => error.fmt(formatter),
            Self::Cors(error) | Self::Preflight(error) => error.fmt(formatter),
            Self::HeadTimeout => formatter.write_str("no response head before the timeout"),
            Self::BodyTimeout => formatter.write_str("no body progress before the timeout"),
            Self::ForbiddenMethod => formatter.write_str("forbidden request method"),
            Self::UnsupportedScheme => formatter.write_str("scheme cannot be fetched"),
            Self::CrossOriginSameOriginMode => {
                formatter.write_str("cross-origin request in same-origin mode")
            }
            Self::NoCorsRedirectMode => {
                formatter.write_str("no-cors requests must follow redirects")
            }
            Self::RedirectWithCredentials => {
                formatter.write_str("CORS redirect to a URL with credentials")
            }
            Self::BlockedByResourcePolicy => {
                formatter.write_str("blocked by Cross-Origin-Resource-Policy")
            }
            Self::BlockedByClientPolicy => {
                formatter.write_str("blocked by the document's content policy")
            }
            Self::BlockedByClient => formatter.write_str("blocked by a content filter"),
        }
    }
}

impl std::error::Error for NetworkError {}

/// The unfiltered response, for engine-internal consumers.
#[derive(Debug)]
pub struct InternalResponse {
    /// Every URL fetched, the response's URL last.
    pub url_list: Vec<Url>,
    /// The response head as received.
    pub head: ResponseHead,
    /// The exchange, positioned after its head.
    pub exchange: Exchange,
}

/// A filtered Fetch response.
#[derive(Debug)]
pub struct FetchResponse {
    kind: ResponseType,
    headers: Headers,
    internal: InternalResponse,
}

impl FetchResponse {
    /// The response type.
    pub fn response_type(&self) -> ResponseType {
        self.kind
    }

    /// The status: `0` for opaque and opaque-redirect responses.
    pub fn status(&self) -> u16 {
        match self.kind {
            ResponseType::Opaque | ResponseType::OpaqueRedirect => 0,
            ResponseType::Basic | ResponseType::Cors => self.internal.head.status(),
        }
    }

    /// The status message, empty when opaque.
    pub fn status_message(&self) -> &[u8] {
        match self.kind {
            ResponseType::Opaque | ResponseType::OpaqueRedirect => b"",
            ResponseType::Basic | ResponseType::Cors => self.internal.head.reason(),
        }
    }

    /// The visible header fields.
    pub fn headers(&self) -> &Headers {
        &self.headers
    }

    /// The response URL; `None` when opaque.
    pub fn url(&self) -> Option<&Url> {
        match self.kind {
            ResponseType::Opaque => None,
            _ => self.internal.url_list.last(),
        }
    }

    /// Whether the response went through a redirect (visible unless
    /// opaque).
    pub fn redirected(&self) -> bool {
        self.kind != ResponseType::Opaque && self.internal.url_list.len() > 1
    }

    /// Pull one piece of the filtered body. Opaque responses expose no bytes.
    pub fn next_body_chunk(&self, timeout: Duration) -> Result<Option<Vec<u8>>, NetworkError> {
        if !matches!(self.kind, ResponseType::Basic | ResponseType::Cors) {
            return Ok(None);
        }
        match self.internal.exchange.next_event(Some(timeout)) {
            Some(NetEvent::Body(bytes)) => Ok(Some(bytes)),
            Some(NetEvent::Finished) => Ok(None),
            Some(NetEvent::Failed(error)) => Err(NetworkError::Transport(error)),
            Some(NetEvent::Response(_)) => unreachable!("one head per exchange"),
            None => Err(NetworkError::BodyTimeout),
        }
    }

    /// Bump `signal` whenever the body exchange receives an event.
    pub fn attach_body_signal(&self, signal: Arc<Signal>) {
        if matches!(self.kind, ResponseType::Basic | ResponseType::Cors) {
            self.internal.exchange.attach(signal);
        }
    }

    /// Non-blocking poll for the next piece of the filtered body.
    ///
    /// Returns `None` while waiting for the network, `Some(Ok(Some(chunk)))`
    /// when a chunk arrived, `Some(Ok(None))` at EOF (or for opaque responses),
    /// and `Some(Err(err))` on transport failure.
    pub fn poll_body_chunk(&self) -> Option<Result<Option<Vec<u8>>, NetworkError>> {
        if !matches!(self.kind, ResponseType::Basic | ResponseType::Cors) {
            return Some(Ok(None));
        }
        match self.internal.exchange.next_event(Some(Duration::ZERO)) {
            Some(NetEvent::Body(bytes)) => Some(Ok(Some(bytes))),
            Some(NetEvent::Finished) => Some(Ok(None)),
            Some(NetEvent::Failed(error)) => Some(Err(NetworkError::Transport(error))),
            Some(NetEvent::Response(_)) => unreachable!("one head per exchange"),
            None => None,
        }
    }

    /// Read the whole visible body, waiting at most `timeout` per piece.
    /// Opaque responses have no visible body and yield an empty one
    /// without reading the network.
    pub fn read_body(self, timeout: Duration) -> Result<Vec<u8>, NetworkError> {
        match self.kind {
            ResponseType::Opaque | ResponseType::OpaqueRedirect => Ok(Vec::new()),
            ResponseType::Basic | ResponseType::Cors => read_all(&self.internal.exchange, timeout),
        }
    }

    /// The unfiltered response. Script-facing code must not use this.
    pub fn into_internal(self) -> InternalResponse {
        self.internal
    }
}

/// Read every remaining body event of `exchange`.
pub fn read_all(exchange: &Exchange, timeout: Duration) -> Result<Vec<u8>, NetworkError> {
    let mut body = Vec::new();
    loop {
        match exchange.next_event(Some(timeout)) {
            Some(NetEvent::Body(bytes)) => body.extend_from_slice(&bytes),
            Some(NetEvent::Finished) => return Ok(body),
            Some(NetEvent::Failed(error)) => return Err(NetworkError::Transport(error)),
            Some(NetEvent::Response(_)) => unreachable!("one head per exchange"),
            None => return Err(NetworkError::BodyTimeout),
        }
    }
}

/// Platform-aware standards-compliant browser `User-Agent` header value so
/// CDNs and real-world sites serve full desktop pages rather than stripped
/// bot fallbacks.
pub fn default_user_agent() -> &'static str {
    if cfg!(target_os = "windows") {
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Rustic/0.1"
    } else if cfg!(target_os = "macos") {
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Rustic/0.1"
    } else {
        "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Rustic/0.1"
    }
}

/// Default `Sec-CH-UA` brand list header sent on potentially trustworthy URLs.
pub const DEFAULT_SEC_CH_UA: &str =
    "\"Rustic\";v=\"0.1\", \"Chromium\";v=\"131\", \"Not_A Brand\";v=\"24\"";

/// Platform-aware `Sec-CH-UA-Platform` structured string.
pub fn default_sec_ch_ua_platform() -> &'static str {
    if cfg!(target_os = "windows") {
        "\"Windows\""
    } else if cfg!(target_os = "macos") {
        "\"macOS\""
    } else {
        "\"Linux\""
    }
}

/// Partitioned HTTP and CORS-preflight caches shared across navigations
/// of one non-private browser profile.
///
/// Entries remain keyed by top-level site partition, so sharing one
/// [`SharedCaches`] across tabs or sequential navigations never leaks
/// cached responses or preflight grants across sites. Private browsing
/// profiles must not pass a shared cache here.
#[derive(Clone, Debug)]
pub struct SharedCaches {
    http: Arc<Mutex<crate::http_cache::HttpCache>>,
    preflight: Arc<Mutex<PreflightCache>>,
}

impl SharedCaches {
    /// Empty shared caches with the given HTTP cache limits.
    pub fn new(limits: crate::http_cache::CacheLimits) -> Self {
        Self {
            http: Arc::new(Mutex::new(crate::http_cache::HttpCache::new(limits))),
            preflight: Arc::new(Mutex::new(PreflightCache::default())),
        }
    }

    /// Remove every cached HTTP response and CORS-preflight grant.
    pub fn clear(&self) {
        self.http.lock().unwrap_or_else(|e| e.into_inner()).clear();
        *self.preflight.lock().unwrap_or_else(|e| e.into_inner()) = PreflightCache::default();
    }

    /// Number of stored HTTP cache entries.
    pub fn http_entry_count(&self) -> usize {
        self.http.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// Total response body bytes currently stored in the HTTP cache.
    pub fn http_bytes(&self) -> usize {
        self.http.lock().unwrap_or_else(|e| e.into_inner()).bytes()
    }
}

impl Default for SharedCaches {
    fn default() -> Self {
        Self::new(crate::http_cache::CacheLimits::default())
    }
}

/// Runs Fetch requests for one profile.
pub struct Fetcher {
    transport: Transport,
    cookies: CookieJar,
    preflight: Arc<Mutex<PreflightCache>>,
    cache: Arc<Mutex<crate::http_cache::HttpCache>>,
    head_timeout: Duration,
    clock: Box<dyn Fn() -> i64 + Send>,
    accept_language: String,
    user_agent: String,
    /// The broker's content filters and extension hooks (ADR 0102).
    interceptor: Option<Arc<dyn RequestInterceptor>>,
    /// Bounce-tracking mitigation detector and clearance scheduler (M10).
    bounce_tracker: crate::privacy::BounceTracker,
}

impl fmt::Debug for Fetcher {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let preflight_len = self
            .preflight
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len();
        formatter
            .debug_struct("Fetcher")
            .field("cookies", &self.cookies)
            .field("preflight", &preflight_len)
            .finish_non_exhaustive()
    }
}

fn system_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}

/// The facts an interceptor sees about the hop for `current`.
fn intercept_facts<'a>(
    request: &'a FetchRequest,
    hop: &'a Hop,
    current: &'a Url,
    suffixes: &PublicSuffixList,
) -> InterceptRequest<'a> {
    let browser_initiated = matches!(request.origin.serialize().as_str(), "null")
        && request.mode == RequestMode::Navigate;
    InterceptRequest {
        url: current,
        method: &hop.method,
        destination: request.destination,
        navigation: request.mode == RequestMode::Navigate,
        initiator: &request.origin,
        third_party: !browser_initiated
            && !suffixes.is_same_site(&request.origin, &current.origin()),
        redirect_count: hop.url_list.len() - 1,
        headers: &hop.headers,
    }
}

/// An interceptor's redirect: the next hop requests `target`, counted
/// toward the redirect limit like a network redirect, so redirect cycles
/// between filters end.
fn internal_redirect(hop: &mut Hop, target: Url) -> Result<(), NetworkError> {
    if !matches!(target.scheme(), "http" | "https") {
        return Err(NetworkError::Redirect(RedirectError::UnsupportedScheme));
    }
    if hop.url_list.len() > MAX_REDIRECTS {
        return Err(NetworkError::Redirect(RedirectError::TooManyRedirects));
    }
    hop.url_list.push(target);
    Ok(())
}

/// State that changes along a redirect chain.
struct Hop {
    method: String,
    headers: Headers,
    body: Vec<u8>,
    url_list: Vec<Url>,
    tainted_origin: bool,
    tainting: ResponseTainting,
    same_site: bool,
    referrer_policy: ReferrerPolicy,
}

impl Fetcher {
    /// A fetcher with an empty cookie jar using `suffixes`, waiting at
    /// most `head_timeout` for each response head.
    pub fn new(transport: Transport, cookies: CookieJar, head_timeout: Duration) -> Self {
        Self {
            transport,
            cookies,
            preflight: Arc::new(Mutex::new(PreflightCache::default())),
            cache: Arc::new(Mutex::new(crate::http_cache::HttpCache::default())),
            head_timeout,
            clock: Box::new(system_seconds),
            accept_language: "en-US,en".to_owned(),
            user_agent: default_user_agent().to_owned(),
            interceptor: None,
            bounce_tracker: crate::privacy::BounceTracker::default(),
        }
    }

    /// Share partitioned HTTP and CORS-preflight caches with other
    /// fetchers in the same non-private profile.
    pub fn with_shared_caches(mut self, caches: &SharedCaches) -> Self {
        self.cache = Arc::clone(&caches.http);
        self.preflight = Arc::clone(&caches.preflight);
        self
    }

    /// Consult `interceptor` on every hop and response head of later
    /// fetches (content filters and extension request hooks, ADR 0102), or
    /// stop consulting one with `None`.
    pub fn set_interceptor(&mut self, interceptor: Option<Arc<dyn RequestInterceptor>>) {
        self.interceptor = interceptor;
    }

    /// The interceptor consulted on every hop, if any.
    pub fn interceptor(&self) -> Option<&Arc<dyn RequestInterceptor>> {
        self.interceptor.as_ref()
    }

    /// Replace the `Accept-Language` value (default `en-US,en`, a value
    /// shared by many users rather than the system's list, for privacy).
    pub fn set_accept_language(&mut self, value: &str) {
        value.clone_into(&mut self.accept_language);
    }

    /// Replace the default `User-Agent` header value.
    pub fn set_user_agent(&mut self, value: impl Into<String>) {
        self.user_agent = value.into();
    }

    /// The `User-Agent` header sent on requests that do not specify one.
    pub fn user_agent(&self) -> &str {
        &self.user_agent
    }

    /// Replace the wall clock used for cookie expiry (Unix seconds).
    pub fn set_clock(&mut self, clock: impl Fn() -> i64 + Send + 'static) {
        self.clock = Box::new(clock);
    }

    /// The cookie jar.
    pub fn cookies(&self) -> &CookieJar {
        &self.cookies
    }

    /// The cookie jar, mutably (for `document.cookie` and profile
    /// management).
    pub fn cookies_mut(&mut self) -> &mut CookieJar {
        &mut self.cookies
    }

    /// The HTTP cache, with every body read to the end so far stored.
    pub fn http_cache(&mut self) -> std::sync::MutexGuard<'_, crate::http_cache::HttpCache> {
        self.cache.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The HTTP cache, to clear or inspect it mutably.
    pub fn http_cache_mut(&mut self) -> std::sync::MutexGuard<'_, crate::http_cache::HttpCache> {
        self.cache.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The CORS-preflight cache.
    pub fn preflight_cache(&self) -> std::sync::MutexGuard<'_, PreflightCache> {
        self.preflight.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Export an `Alt-Svc` persistence snapshot from the transport pool
    /// (TD-262).
    pub fn export_alt_svc_snapshot(&self, now_instant: Instant, now_unix_secs: u64) -> Vec<u8> {
        self.transport
            .pool()
            .encode_alt_svc_snapshot(now_instant, now_unix_secs)
    }

    /// Restore a previously exported `Alt-Svc` persistence snapshot into the
    /// transport pool (TD-262).
    pub fn import_alt_svc_snapshot(
        &self,
        bytes: &[u8],
        now_instant: Instant,
        now_unix_secs: u64,
    ) -> Result<usize, String> {
        self.transport
            .pool()
            .decode_alt_svc_snapshot(bytes, now_instant, now_unix_secs)
    }

    /// This fetcher's bounce-tracking detector and clearance scheduler.
    pub fn bounce_tracker(&self) -> &crate::privacy::BounceTracker {
        &self.bounce_tracker
    }

    /// Mutable access to this fetcher's bounce-tracking detector and
    /// clearance scheduler.
    pub fn bounce_tracker_mut(&mut self) -> &mut crate::privacy::BounceTracker {
        &mut self.bounce_tracker
    }

    /// Drain all bounce-tracking origins whose grace period has elapsed by
    /// `now` and clear their cookies from the jar, returning the count cleared.
    pub fn purge_due_bounce_trackers(&mut self, now: Instant) -> usize {
        let due = self.bounce_tracker.drain_due_for_clearance(now);
        let cleared = due.len();
        for origin in &due {
            if let Ok(url) = Url::parse(origin, None) {
                if let Some(host) = url.host() {
                    self.cookies.clear_site(host);
                }
            }
        }
        cleared
    }

    fn suffixes(&self) -> &PublicSuffixList {
        self.cookies.suffixes()
    }

    /// The cookie request facts of a WebSocket handshake from a client with
    /// `site_for_cookies` (WebSockets §4: a `GET` with credentials
    /// `include`, never a navigation).
    fn websocket_cookies(
        &self,
        http_url: &Url,
        site_for_cookies: Option<&Origin>,
        top_level_site: Option<Site>,
    ) -> CookieFacts {
        CookieFacts {
            same_site: site_for_cookies
                .is_none_or(|site| self.suffixes().is_same_site(site, &http_url.origin())),
            top_level_navigation: false,
            safe_method: true,
            top_level_site,
        }
    }

    /// Open a WebSocket for a client (WebSockets §4 "establish a WebSocket
    /// connection"): `Origin` is the client's origin and the jar's cookies
    /// for the `http`/`https` equivalent of the URL are attached. Pass the
    /// handshake's response fields to [`Self::store_websocket_cookies`].
    pub fn open_websocket(
        &mut self,
        mut request: crate::websocket::WebSocketRequest,
        origin: &Origin,
        site_for_cookies: Option<&Origin>,
        top_level_site: Option<Site>,
    ) -> Result<crate::websocket::WebSocket, crate::TransportError> {
        let http_url = request.http_url();
        if let Some(interceptor) = self.interceptor.clone() {
            // A content blocker or extension sees the handshake like any
            // hop; only `Continue` (or header changes, which a handshake
            // does not take) lets it through: a socket cannot be redirected
            // or answered with a packaged body.
            let headers = Headers::new();
            let verdict = interceptor.before_request(&InterceptRequest {
                url: request.url(),
                method: "GET",
                destination: Destination::WebSocket,
                navigation: false,
                initiator: origin,
                third_party: !self.suffixes().is_same_site(origin, &http_url.origin()),
                redirect_count: 0,
                headers: &headers,
            });
            if !matches!(
                verdict,
                BeforeRequest::Continue | BeforeRequest::SetHeaders(_)
            ) {
                return Err(crate::TransportError::Blocked);
            }
        }
        let facts = self.websocket_cookies(&http_url, site_for_cookies, top_level_site);
        let now = (self.clock)();
        request
            .header("Origin", origin.serialize().as_bytes())
            .map_err(|_| crate::TransportError::Blocked)?;
        if let Some(cookie) = self.cookies.cookie_header(&facts.context(&http_url), now) {
            request
                .header("Cookie", cookie.as_bytes())
                .map_err(|_| crate::TransportError::Blocked)?;
        }
        self.transport.open_websocket(request)
    }

    /// Store the `Set-Cookie` fields of a WebSocket handshake response for
    /// `url` (the `ws`/`wss` URL), as [`Self::open_websocket`] sent it.
    pub fn store_websocket_cookies(
        &mut self,
        url: &Url,
        headers: &Headers,
        site_for_cookies: Option<&Origin>,
        top_level_site: Option<Site>,
    ) {
        let http_url = crate::websocket::http_equivalent(url);
        let facts = self.websocket_cookies(&http_url, site_for_cookies, top_level_site);
        let now = (self.clock)();
        let context = facts.context(&http_url);
        for value in headers.get_all("set-cookie") {
            let text: String = value.iter().map(|&byte| char::from(byte)).collect();
            let _ = self.cookies.set_cookie(&text, &context, now);
        }
    }

    /// Run `request` (Fetch "main fetch" and what it calls).
    pub fn fetch(&mut self, request: FetchRequest) -> Result<FetchResponse, NetworkError> {
        self.fetch_checked(request, &mut |_, _| true)
    }

    /// Like [`Self::fetch`], asking `allow(url, redirect_count)` before
    /// every hop, the first included, so a client's policies (CSP, mixed
    /// content) are rechecked after each redirect before anything is sent
    /// (Fetch main fetch step 7 and §4.4 step 20). A refusal is
    /// [`NetworkError::BlockedByClientPolicy`]. This waits for the
    /// response head on the calling thread; [`Self::begin`] and
    /// [`FetchController`] run fetches without waiting.
    pub fn fetch_checked(
        &mut self,
        request: FetchRequest,
        allow: &mut dyn FnMut(&Url, usize) -> bool,
    ) -> Result<FetchResponse, NetworkError> {
        let signal = Arc::new(Signal::default());
        let mut pending = self.begin_with(request, allow)?;
        pending.signal = Some(Arc::clone(&signal));
        loop {
            let seen = signal.count();
            if let Some(result) = pending.poll(self) {
                return result;
            }
            // Wake for the next event, or when the stage's deadline passes.
            let deadline = pending.deadline().unwrap_or_else(Instant::now);
            signal.wait(seen, deadline);
        }
    }

    /// Start `request` without waiting: the returned fetch advances each
    /// time [`PendingFetch::poll`] is called with this fetcher, as its
    /// exchanges deliver events (TD-161).
    pub fn begin(&mut self, request: FetchRequest) -> Result<PendingFetch<'static>, NetworkError> {
        self.begin_with(request, Box::new(|_: &Url, _: usize| true))
    }

    /// [`Self::begin`] with a client policy check before every hop, as in
    /// [`Self::fetch_checked`].
    pub fn begin_with<'a>(
        &mut self,
        request: FetchRequest,
        allow: impl Into<Allow<'a>>,
    ) -> Result<PendingFetch<'a>, NetworkError> {
        if request.mode == RequestMode::Navigate && request.redirect == RedirectMode::Follow {
            let initial_origin = if request.origin.is_opaque() {
                request.url.origin().serialize()
            } else {
                request.origin.serialize()
            };
            self.bounce_tracker.begin_navigation(&initial_origin);
        }
        let method = normalize_method(&request.method);
        if is_forbidden_method(&method) {
            return Err(NetworkError::ForbiddenMethod);
        }
        if request.mode == RequestMode::NoCors && request.redirect != RedirectMode::Follow {
            return Err(NetworkError::NoCorsRedirectMode);
        }
        let hop = Hop {
            method,
            headers: request.headers.clone(),
            body: request.body.clone(),
            url_list: vec![request.url.clone()],
            tainted_origin: false,
            tainting: ResponseTainting::Basic,
            same_site: true,
            referrer_policy: request.referrer_policy,
        };
        Ok(PendingFetch {
            request,
            hop: Some(hop),
            allow: allow.into(),
            stage: Stage::NextHop,
            signal: None,
        })
    }

    /// Main fetch for the hop at the end of the URL list: the checks, then
    /// a preflight or the request itself.
    fn start_hop(&mut self, pending: &mut PendingFetch<'_>) -> Result<Stage, NetworkError> {
        let request = &pending.request;
        let hop = pending.hop.as_mut().expect("a running fetch");
        let current = hop.url_list.last().expect("non-empty").clone();
        if !matches!(current.scheme(), "http" | "https") {
            return Err(NetworkError::UnsupportedScheme);
        }
        if !pending.allow.check(&current, hop.url_list.len() - 1) {
            return Err(NetworkError::BlockedByClientPolicy);
        }
        hop.same_site &= request
            .site_for_cookies
            .as_ref()
            .is_none_or(|site| self.suffixes().is_same_site(site, &current.origin()));
        // Main fetch step 12.
        let same_origin = current.origin().is_same_origin(&request.origin)
            && hop.tainting == ResponseTainting::Basic;
        if !same_origin {
            match request.mode {
                RequestMode::Navigate => {}
                RequestMode::SameOrigin => return Err(NetworkError::CrossOriginSameOriginMode),
                RequestMode::NoCors => hop.tainting = ResponseTainting::Opaque,
                RequestMode::Cors => hop.tainting = ResponseTainting::Cors,
            }
        }
        if let Some(interceptor) = self.interceptor.clone() {
            let verdict = interceptor.before_request(&intercept_facts(
                request,
                hop,
                &current,
                self.suffixes(),
            ));
            match verdict {
                BeforeRequest::Continue => {}
                BeforeRequest::Cancel => return Err(NetworkError::BlockedByClient),
                BeforeRequest::Redirect(target) => {
                    internal_redirect(hop, target)?;
                    return Ok(Stage::NextHop);
                }
                BeforeRequest::Substitute { content_type, body } => {
                    return Ok(Stage::Ready {
                        head: crate::intercept::substitute_head(&content_type),
                        exchange: Exchange::from_body(body),
                        origin: request.origin.serialize(),
                        current,
                    });
                }
                BeforeRequest::SetHeaders(headers) => {
                    hop.headers = crate::intercept::merge_headers(
                        &hop.headers,
                        &headers,
                        crate::intercept::is_protected_request_header,
                    );
                }
            }
        }
        let serialized_origin = if hop.tainted_origin {
            "null".to_owned()
        } else {
            request.origin.serialize()
        };
        if hop.tainting == ResponseTainting::Cors {
            if let Some(preflight) =
                self.preflight_request(request, hop, &current, &serialized_origin)?
            {
                let exchange = self.start_exchange(preflight, pending.signal.as_ref())?;
                return Ok(Stage::Preflight {
                    exchange,
                    current,
                    origin: serialized_origin,
                    deadline: Instant::now() + self.head_timeout,
                });
            }
        }
        self.start_request(pending, current, serialized_origin)
    }

    /// HTTP-network-or-cache fetch for one hop: a fresh cache entry
    /// answers at once, anything else goes to the network.
    fn start_request(
        &mut self,
        pending: &mut PendingFetch<'_>,
        current: Url,
        origin: String,
    ) -> Result<Stage, NetworkError> {
        let hop = pending.hop.as_ref().expect("a running fetch");
        match self.prepare_network(&pending.request, hop, &current, &origin)? {
            Prepared::CachedBody(head, body) => Ok(Stage::Ready {
                head,
                exchange: Exchange::from_body(body),
                current,
                origin,
            }),
            Prepared::Send(wire, sent) => {
                let exchange = self.start_exchange(*wire, pending.signal.as_ref())?;
                Ok(Stage::Head {
                    exchange,
                    current,
                    origin,
                    sent,
                    deadline: Instant::now() + self.head_timeout,
                })
            }
        }
    }

    /// The checks on a hop's final head: CORS, the resource policy and
    /// redirects. Returns the response, or `None` to fetch the next hop.
    fn finish_hop(
        &mut self,
        pending: &mut PendingFetch<'_>,
        head: ResponseHead,
        exchange: Exchange,
        current: &Url,
        serialized_origin: &str,
    ) -> Result<Option<FetchResponse>, NetworkError> {
        let mut head = head;
        if let Some(interceptor) = self.interceptor.clone() {
            let hop = pending.hop.as_mut().expect("a running fetch");
            let verdict = interceptor.headers_received(
                &intercept_facts(&pending.request, hop, current, self.suffixes()),
                &head,
            );
            match verdict {
                HeadersReceived::Continue => {}
                HeadersReceived::Cancel => return Err(NetworkError::BlockedByClient),
                HeadersReceived::Redirect(target) => {
                    drop(exchange);
                    internal_redirect(hop, target)?;
                    return Ok(None);
                }
                HeadersReceived::SetHeaders(headers) => {
                    head = head.with_headers(crate::intercept::merge_headers(
                        head.headers(),
                        &headers,
                        crate::intercept::is_protected_response_header,
                    ));
                }
            }
        }
        let request = &pending.request;
        let tainting = pending.hop.as_ref().expect("a running fetch").tainting;
        if tainting == ResponseTainting::Cors {
            if let Err(error) = cors_check(serialized_origin, request.credentials, head.headers()) {
                self.preflight
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clear_for(serialized_origin, current);
                return Err(NetworkError::Cors(error));
            }
        }
        if request.mode == RequestMode::NoCors {
            self.resource_policy_check(&request.origin, current, head.headers())?;
        }
        let location = location_url(&head, current).map_err(NetworkError::Redirect)?;
        let Some(location) = location else {
            if request.mode == RequestMode::Navigate && request.redirect == RedirectMode::Follow {
                self.bounce_tracker
                    .commit_navigation(&current.origin().serialize(), Instant::now());
            }
            let hop = pending.hop.take().expect("a running fetch");
            return Ok(Some(self.filtered(request, hop, head, exchange, false)));
        };
        match request.redirect {
            RedirectMode::Manual => {
                let hop = pending.hop.take().expect("a running fetch");
                return Ok(Some(self.filtered(request, hop, head, exchange, true)));
            }
            RedirectMode::Error => {
                return Err(NetworkError::Redirect(RedirectError::RedirectForbidden));
            }
            RedirectMode::Follow => {}
        }
        drop(exchange);
        if request.mode == RequestMode::Navigate {
            let wrote_state = head.headers().get_all("set-cookie").next().is_some();
            self.bounce_tracker
                .note_redirect_hop(&current.origin().serialize(), wrote_state);
        }
        let hop = pending.hop.as_mut().expect("a running fetch");
        // Referrer Policy §8.2 "set request's referrer policy on redirect".
        if let Some(policy) = ReferrerPolicy::from_headers(head.headers()) {
            hop.referrer_policy = policy;
        }
        self.follow(request, hop, current, location, head.status())?;
        Ok(None)
    }

    /// Fetch §4.4 for `follow` mode.
    fn follow(
        &self,
        request: &FetchRequest,
        hop: &mut Hop,
        current: &Url,
        location: Url,
        status: u16,
    ) -> Result<(), NetworkError> {
        if !matches!(location.scheme(), "http" | "https") {
            return Err(NetworkError::Redirect(RedirectError::UnsupportedScheme));
        }
        if hop.url_list.len() > MAX_REDIRECTS {
            return Err(NetworkError::Redirect(RedirectError::TooManyRedirects));
        }
        let has_credentials = !location.username().is_empty() || !location.password().is_empty();
        let location_origin = location.origin();
        if has_credentials
            && ((request.mode == RequestMode::Cors
                && !request.origin.is_same_origin(&location_origin))
                || hop.tainting == ResponseTainting::Cors)
        {
            return Err(NetworkError::RedirectWithCredentials);
        }
        let current_origin = current.origin();
        if !current_origin.is_same_origin(&location_origin)
            && !request.origin.is_same_origin(&current_origin)
        {
            hop.tainted_origin = true;
        }
        rewrite_for_redirect(
            status,
            !current_origin.is_same_origin(&location_origin),
            &mut hop.method,
            &mut hop.headers,
            &mut hop.body,
        );
        hop.url_list.push(location);
        Ok(())
    }

    /// Main fetch step 12.4 and Fetch §4.8: the preflight request to
    /// send, or `None` when the cache already covers the method and every
    /// unsafe header.
    fn preflight_request(
        &self,
        request: &FetchRequest,
        hop: &Hop,
        current: &Url,
        origin: &str,
    ) -> Result<Option<Request>, NetworkError> {
        let unsafe_names = cors_unsafe_request_header_names(&hop.headers);
        if !request.use_cors_preflight
            && is_cors_safelisted_method(&hop.method)
            && unsafe_names.is_empty()
        {
            return Ok(None);
        }
        let credentialed = request.credentials == CredentialsMode::Include;
        let now = Instant::now();
        let partition = self.partition_key(request);
        let cached = {
            let preflight = self.preflight.lock().unwrap_or_else(|e| e.into_inner());
            let method_cached = (is_cors_safelisted_method(&hop.method)
                && !request.use_cors_preflight)
                || preflight.allows_method_in(
                    &partition,
                    origin,
                    current,
                    credentialed,
                    &hop.method,
                    now,
                );
            method_cached
                && unsafe_names.iter().all(|name| {
                    preflight.allows_header_in(&partition, origin, current, credentialed, name, now)
                })
        };
        if cached {
            return Ok(None);
        }
        let mut preflight =
            Request::new("OPTIONS", current.clone()).map_err(NetworkError::Request)?;
        for (name, value) in preflight_headers(&hop.method, &hop.headers).iter() {
            preflight
                .header(name, value)
                .map_err(NetworkError::Request)?;
        }
        preflight
            .header("Origin", origin.as_bytes())
            .map_err(NetworkError::Request)?;
        preflight.set_connection_partition(&self.partition_key(request));
        Ok(Some(preflight))
    }

    /// Validate a preflight's response head and cache its grant.
    fn finish_preflight(
        &mut self,
        request: &FetchRequest,
        hop: &Hop,
        current: &Url,
        origin: &str,
        head: &ResponseHead,
    ) -> Result<(), NetworkError> {
        let grant = validate_preflight(
            head.status(),
            head.headers(),
            origin,
            request.credentials,
            &hop.method,
            &hop.headers,
            request.use_cors_preflight,
        )
        .map_err(NetworkError::Preflight)?;
        let credentialed = request.credentials == CredentialsMode::Include;
        let partition = self.partition_key(request);
        self.preflight
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert_in(
                &partition,
                origin,
                current,
                credentialed,
                &grant,
                Instant::now(),
            );
        Ok(())
    }

    /// Fetch "determine the network partition key": the top-level site, or
    /// for a top-level client the site of its own origin.
    fn partition_key(&self, request: &FetchRequest) -> String {
        match &request.top_level_site {
            Some(site) => site.serialize(),
            None => self.suffixes().site(&request.origin).serialize(),
        }
    }

    /// The HTTP cache partition of one hop: a navigation is its own
    /// top-level document, keyed by the site it goes to.
    fn cache_partition(&self, request: &FetchRequest, current: &Url) -> String {
        if request.mode == RequestMode::Navigate && request.top_level_site.is_none() {
            self.suffixes().site(&current.origin()).serialize()
        } else {
            self.partition_key(request)
        }
    }

    /// HTTP-network-or-cache fetch up to sending: headers, cookies and
    /// the cache lookup.
    fn prepare_network(
        &mut self,
        request: &FetchRequest,
        hop: &Hop,
        current: &Url,
        serialized_origin: &str,
    ) -> Result<Prepared, NetworkError> {
        let mut wire = Request::new(&hop.method, current.clone()).map_err(NetworkError::Request)?;
        // Connections are partitioned like the HTTP cache (ADR 0098).
        wire.set_connection_partition(&self.cache_partition(request, current));
        for (name, value) in hop.headers.iter() {
            wire.header(name, value).map_err(NetworkError::Request)?;
        }
        wire.set_body(hop.body.clone());
        if !hop.headers.contains("user-agent") && !self.user_agent.is_empty() {
            wire.header("User-Agent", self.user_agent.as_bytes())
                .map_err(NetworkError::Request)?;
        }
        if !hop.headers.contains("accept") {
            let accept: &[u8] = if request.mode == RequestMode::Navigate
                || matches!(
                    request.destination,
                    Destination::Document | Destination::Iframe
                ) {
                b"text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,image/apng,*/*;q=0.8"
            } else if request.destination == Destination::Style {
                b"text/css,*/*;q=0.1"
            } else if request.destination == Destination::Image {
                b"image/avif,image/webp,image/apng,image/svg+xml,image/*,*/*;q=0.8"
            } else {
                b"*/*"
            };
            wire.header("Accept", accept)
                .map_err(NetworkError::Request)?;
        }
        if request.mode == RequestMode::Navigate
            && !hop.headers.contains("upgrade-insecure-requests")
        {
            wire.header("Upgrade-Insecure-Requests", b"1")
                .map_err(NetworkError::Request)?;
        }
        if let Some(origin) = origin_header(request, hop, current, serialized_origin) {
            wire.header("Origin", origin.as_bytes())
                .map_err(NetworkError::Request)?;
        }
        if let Some(referrer) = request
            .referrer
            .as_ref()
            .and_then(|referrer| determine_referrer(referrer, current, hop.referrer_policy))
        {
            wire.header("Referer", referrer.as_bytes())
                .map_err(NetworkError::Request)?;
        }
        if !hop.headers.contains("accept-language") {
            wire.header("Accept-Language", self.accept_language.as_bytes())
                .map_err(NetworkError::Request)?;
        }
        if is_potentially_trustworthy_url(current) {
            for (name, value) in self.fetch_metadata(request, hop) {
                wire.header(name, value.as_bytes())
                    .map_err(NetworkError::Request)?;
            }
            if !hop.headers.contains("sec-ch-ua") {
                wire.header("Sec-CH-UA", DEFAULT_SEC_CH_UA.as_bytes())
                    .map_err(NetworkError::Request)?;
            }
            if !hop.headers.contains("sec-ch-ua-mobile") {
                wire.header("Sec-CH-UA-Mobile", b"?0")
                    .map_err(NetworkError::Request)?;
            }
            if !hop.headers.contains("sec-ch-ua-platform") {
                wire.header(
                    "Sec-CH-UA-Platform",
                    default_sec_ch_ua_platform().as_bytes(),
                )
                .map_err(NetworkError::Request)?;
            }
            if !hop.headers.contains("sec-gpc")
                && crate::privacy::PrivacyPolicy::default().global_privacy_control
            {
                wire.header("Sec-GPC", b"1")
                    .map_err(NetworkError::Request)?;
            }
        }
        let include_credentials = request.credentials == CredentialsMode::Include
            || (request.credentials == CredentialsMode::SameOrigin
                && hop.tainting == ResponseTainting::Basic);
        let now = (self.clock)();
        // A top-level navigation is its own top-level site; a nested one
        // (an iframe) carries its top-level document's.
        let top_level_site = match &request.top_level_site {
            Some(site) => Some(site.clone()),
            None if request.mode == RequestMode::Navigate => {
                Some(self.suffixes().site(&current.origin()))
            }
            None => None,
        };
        let cookie_context = CookieFacts {
            same_site: hop.same_site,
            top_level_navigation: request.mode == RequestMode::Navigate
                && request.destination == Destination::Document,
            safe_method: matches!(hop.method.as_str(), "GET" | "HEAD" | "OPTIONS"),
            top_level_site,
        };
        if include_credentials {
            let context = cookie_context.context(current);
            if let Some(cookie) = self.cookies.cookie_header(&context, now) {
                wire.header("Cookie", cookie.as_bytes())
                    .map_err(NetworkError::Request)?;
            }
        }
        // HTTP-network-or-cache fetch: a GET may be answered or
        // revalidated from the partitioned cache.
        let cacheable = hop.method == "GET" && hop.body.is_empty();
        let partition = self.cache_partition(request, current);
        let wire_headers = wire.headers().clone();
        let mut revalidating = false;
        if cacheable {
            let lookup = self.cache.lock().unwrap_or_else(|e| e.into_inner()).lookup(
                &partition,
                current,
                &wire_headers,
                now,
            );
            match lookup {
                crate::http_cache::Lookup::Fresh(head, body) => {
                    return Ok(Prepared::CachedBody(head, body));
                }
                crate::http_cache::Lookup::GatewayTimeout => {
                    let head = ResponseHead::from_parts(
                        crate::HttpVersion::Http11,
                        504,
                        b"Gateway Timeout".to_vec(),
                        Headers::new(),
                    )
                    .expect("504 head is valid");
                    return Ok(Prepared::CachedBody(head, Vec::new()));
                }
                crate::http_cache::Lookup::Revalidate(conditional) => {
                    for (name, value) in conditional {
                        if !hop.headers.contains(name) {
                            wire.header(name, &value).map_err(NetworkError::Request)?;
                            revalidating = true;
                        }
                    }
                }
                crate::http_cache::Lookup::Miss => {}
            }
        }
        Ok(Prepared::Send(
            Box::new(wire),
            Sent {
                include_credentials,
                cookies: cookie_context,
                now,
                cacheable,
                partition,
                wire_headers,
                revalidating,
            },
        ))
    }

    /// HTTP-network-or-cache fetch after the head arrived: `Set-Cookie`,
    /// revalidation and invalidation, and whether to read the body into
    /// the cache before going on.
    fn network_head(
        &mut self,
        hop: &Hop,
        current: &Url,
        sent: &Sent,
        head: ResponseHead,
        exchange: Exchange,
    ) -> Result<HeadOutcome, NetworkError> {
        let now = sent.now;
        let partition = &sent.partition;
        if sent.include_credentials {
            let context = sent.cookies.context(current);
            for value in head.headers().get_all("set-cookie") {
                let text: String = value.iter().map(|&byte| char::from(byte)).collect();
                // A rejected cookie leaves the response unchanged.
                let _ = self.cookies.set_cookie(&text, &context, now);
            }
        }
        if sent.revalidating && head.status() == 304 {
            let freshened = self
                .cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .freshen(partition, current, &sent.wire_headers, &head, now);
            if let Some((head, body)) = freshened {
                return Ok(HeadOutcome::Ready(head, Exchange::from_body(body)));
            }
        }
        if !matches!(hop.method.as_str(), "GET" | "HEAD" | "OPTIONS" | "TRACE")
            && (200..400).contains(&head.status())
        {
            let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            cache.invalidate(current);
            // RFC 9111 §4.4: also invalidate same-origin Location and
            // Content-Location targets.
            for field in ["location", "content-location"] {
                if let Some(raw) = head.headers().get(field) {
                    if let Ok(text) = std::str::from_utf8(raw) {
                        if let Ok(target) = Url::parse(text.trim(), Some(current)) {
                            if target.origin().is_same_origin(&current.origin()) {
                                cache.invalidate(&target);
                            }
                        }
                    }
                }
            }
        }
        if sent.cacheable {
            let may_store = self
                .cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .may_store(&sent.wire_headers, &head);
            if let Some(max_bytes) = may_store {
                // A redirect is read whole before it is followed; any
                // other body streams to its consumer, and the cache keeps
                // a copy once it has all been read.
                if (300..400).contains(&head.status()) {
                    return Ok(HeadOutcome::Fill(head, exchange, max_bytes));
                }
                let cache = Arc::clone(&self.cache);
                let partition = sent.partition.clone();
                let url = current.clone();
                let request = sent.wire_headers.clone();
                let cached_head = head.clone();
                *exchange.tee.borrow_mut() = Some(crate::transport::Tee::new(
                    max_bytes,
                    Box::new(move |body| {
                        cache.lock().unwrap_or_else(|e| e.into_inner()).store(
                            &partition,
                            &url,
                            &request,
                            cached_head,
                            body,
                            now,
                        );
                    }),
                ));
            }
        }
        Ok(HeadOutcome::Ready(head, exchange))
    }

    /// Fetch Metadata §5: `Sec-Fetch-Dest`, `-Mode`, `-Site` (most
    /// restrictive along the redirect chain) and `-User`.
    fn fetch_metadata(&self, request: &FetchRequest, hop: &Hop) -> Vec<(&'static str, String)> {
        let site = if request.mode == RequestMode::Navigate && request.site_for_cookies.is_none() {
            "none"
        } else {
            let mut site = "same-origin";
            for url in &hop.url_list {
                let target = url.origin();
                if request.origin.is_same_origin(&target) {
                    continue;
                }
                if self.suffixes().is_same_site(&request.origin, &target) {
                    site = "same-site";
                } else {
                    site = "cross-site";
                    break;
                }
            }
            site
        };
        let mode = match request.mode {
            RequestMode::Navigate => "navigate",
            RequestMode::SameOrigin => "same-origin",
            RequestMode::NoCors => "no-cors",
            RequestMode::Cors => "cors",
        };
        let mut headers = vec![
            ("Sec-Fetch-Dest", request.destination.as_str().to_owned()),
            ("Sec-Fetch-Mode", mode.to_owned()),
            ("Sec-Fetch-Site", site.to_owned()),
        ];
        if request.mode == RequestMode::Navigate && request.user_activation {
            headers.push(("Sec-Fetch-User", "?1".to_owned()));
        }
        headers
    }

    /// Start an exchange for `request`, bumping `signal` on its events.
    fn start_exchange(
        &self,
        request: Request,
        signal: Option<&Arc<Signal>>,
    ) -> Result<Exchange, NetworkError> {
        let exchange = self
            .transport
            .start(request)
            .map_err(NetworkError::Transport)?;
        if let Some(signal) = signal {
            exchange.attach(Arc::clone(signal));
        }
        Ok(exchange)
    }

    /// Fetch "cross-origin resource policy internal check" for no-CORS
    /// requests.
    fn resource_policy_check(
        &self,
        origin: &Origin,
        current: &Url,
        headers: &Headers,
    ) -> Result<(), NetworkError> {
        let Some(policy) = headers.combined("cross-origin-resource-policy") else {
            return Ok(());
        };
        let target = current.origin();
        let blocked = match policy.as_slice() {
            b"same-origin" => !origin.is_same_origin(&target),
            b"same-site" => {
                !self.suffixes().is_schemelessly_same_site(origin, &target)
                    || (origin.serialize().starts_with("https:") && current.scheme() != "https")
            }
            _ => false,
        };
        if blocked {
            Err(NetworkError::BlockedByResourcePolicy)
        } else {
            Ok(())
        }
    }

    fn filtered(
        &self,
        request: &FetchRequest,
        hop: Hop,
        head: ResponseHead,
        exchange: Exchange,
        opaque_redirect: bool,
    ) -> FetchResponse {
        let kind = if opaque_redirect {
            ResponseType::OpaqueRedirect
        } else {
            match hop.tainting {
                ResponseTainting::Basic => ResponseType::Basic,
                ResponseTainting::Cors => ResponseType::Cors,
                ResponseTainting::Opaque => ResponseType::Opaque,
            }
        };
        let mut headers = Headers::new();
        match kind {
            ResponseType::Basic => {
                for (name, value) in head.headers().iter() {
                    if !is_forbidden_response_header_name(name) {
                        headers
                            .append(name, value)
                            .expect("received fields are valid");
                    }
                }
            }
            ResponseType::Cors => {
                let exposed = exposed_header_names(head.headers(), request.credentials);
                for (name, value) in head.headers().iter() {
                    if is_cors_safelisted_response_header_name(name, &exposed) {
                        headers
                            .append(name, value)
                            .expect("received fields are valid");
                    }
                }
            }
            ResponseType::Opaque | ResponseType::OpaqueRedirect => {}
        }
        FetchResponse {
            kind,
            headers,
            internal: InternalResponse {
                url_list: hop.url_list,
                head,
                exchange,
            },
        }
    }
}

/// Fetch §3.1 "append a request `Origin` header".
fn origin_header(
    request: &FetchRequest,
    hop: &Hop,
    current: &Url,
    serialized: &str,
) -> Option<String> {
    if hop.tainting == ResponseTainting::Cors {
        return Some(serialized.to_owned());
    }
    if matches!(hop.method.as_str(), "GET" | "HEAD") {
        return None;
    }
    if request.mode == RequestMode::Cors {
        return Some(serialized.to_owned());
    }
    let downgrade = serialized.starts_with("https:") && !is_potentially_trustworthy_url(current);
    let null = match hop.referrer_policy {
        ReferrerPolicy::NoReferrer => true,
        ReferrerPolicy::NoReferrerWhenDowngrade
        | ReferrerPolicy::StrictOrigin
        | ReferrerPolicy::StrictOriginWhenCrossOrigin => downgrade,
        ReferrerPolicy::SameOrigin => !request.origin.is_same_origin(&current.origin()),
        ReferrerPolicy::Origin
        | ReferrerPolicy::OriginWhenCrossOrigin
        | ReferrerPolicy::UnsafeUrl => false,
    };
    Some(if null {
        "null".to_owned()
    } else {
        serialized.to_owned()
    })
}

/// The policy callback behind [`Allow`]: the hop's URL and redirect count.
type AllowFn<'a> = dyn FnMut(&Url, usize) -> bool + 'a;

/// A client policy asked before every hop (see [`Fetcher::fetch_checked`]).
pub struct Allow<'a>(Box<AllowFn<'a>>);

impl Allow<'_> {
    fn check(&mut self, url: &Url, redirects: usize) -> bool {
        (self.0)(url, redirects)
    }
}

impl<'a, F: FnMut(&Url, usize) -> bool + 'a> From<Box<F>> for Allow<'a> {
    fn from(check: Box<F>) -> Self {
        Allow(check)
    }
}

impl<'a> From<Box<dyn FnMut(&Url, usize) -> bool + 'a>> for Allow<'a> {
    fn from(check: Box<dyn FnMut(&Url, usize) -> bool + 'a>) -> Self {
        Allow(check)
    }
}

impl<'a> From<&'a mut dyn FnMut(&Url, usize) -> bool> for Allow<'a> {
    fn from(check: &'a mut dyn FnMut(&Url, usize) -> bool) -> Self {
        Allow(Box::new(move |url: &Url, redirects: usize| {
            check(url, redirects)
        }))
    }
}

/// The cookie facts of one hop, kept while its request is in flight.
struct CookieFacts {
    same_site: bool,
    top_level_navigation: bool,
    safe_method: bool,
    top_level_site: Option<Site>,
}

impl CookieFacts {
    fn context<'a>(&self, url: &'a Url) -> CookieContext<'a> {
        CookieContext {
            url,
            same_site: self.same_site,
            top_level_navigation: self.top_level_navigation,
            safe_method: self.safe_method,
            http_api: true,
            top_level_site: self.top_level_site.clone(),
        }
    }
}

/// What a hop sent, for processing its response head.
struct Sent {
    include_credentials: bool,
    cookies: CookieFacts,
    now: i64,
    cacheable: bool,
    partition: String,
    wire_headers: Headers,
    revalidating: bool,
}

/// A hop before it is sent.
enum Prepared {
    /// A fresh cache entry answers it.
    CachedBody(ResponseHead, Vec<u8>),
    /// It goes to the network.
    Send(Box<Request>, Sent),
}

/// What a hop's head leads to.
enum HeadOutcome {
    /// The response, to check and deliver or redirect.
    Ready(ResponseHead, Exchange),
    /// A storable redirect: its body is read into the cache first.
    Fill(ResponseHead, Exchange, usize),
}

/// Where a running fetch is.
enum Stage {
    /// About to start the hop at the end of the URL list.
    NextHop,
    /// Waiting for a CORS preflight's head.
    Preflight {
        exchange: Exchange,
        current: Url,
        origin: String,
        deadline: Instant,
    },
    /// Waiting for a hop's head.
    Head {
        exchange: Exchange,
        current: Url,
        origin: String,
        sent: Sent,
        deadline: Instant,
    },
    /// Reading a storable body into the HTTP cache.
    Fill {
        head: ResponseHead,
        exchange: Exchange,
        current: Url,
        origin: String,
        partition: String,
        wire_headers: Headers,
        max_bytes: usize,
        overflowed: bool,
        now: i64,
        body: Vec<u8>,
        deadline: Instant,
    },
    /// A head to check and deliver (or redirect).
    Ready {
        head: ResponseHead,
        exchange: Exchange,
        current: Url,
        origin: String,
    },
    /// Delivered or failed.
    Done,
}

/// A fetch in flight (TD-161): [`Fetcher::begin`] starts it, and each
/// [`PendingFetch::poll`] takes it as far as the events already received
/// allow, never waiting. Redirects, preflights and cache fills are steps
/// of the same fetch. Dropping it cancels its exchange.
pub struct PendingFetch<'a> {
    request: FetchRequest,
    hop: Option<Hop>,
    allow: Allow<'a>,
    stage: Stage,
    signal: Option<Arc<Signal>>,
}

impl fmt::Debug for PendingFetch<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let stage = match self.stage {
            Stage::NextHop => "next hop",
            Stage::Preflight { .. } => "preflight",
            Stage::Head { .. } => "head",
            Stage::Fill { .. } => "cache fill",
            Stage::Ready { .. } => "ready",
            Stage::Done => "done",
        };
        formatter
            .debug_struct("PendingFetch")
            .field("stage", &stage)
            .finish_non_exhaustive()
    }
}

impl PendingFetch<'_> {
    /// The request being fetched.
    pub fn request(&self) -> &FetchRequest {
        &self.request
    }

    /// Bump `signal` whenever an exchange of this fetch receives an
    /// event, from now on.
    pub fn attach(&mut self, signal: Arc<Signal>) {
        match &self.stage {
            Stage::Preflight { exchange, .. }
            | Stage::Head { exchange, .. }
            | Stage::Fill { exchange, .. } => exchange.attach(Arc::clone(&signal)),
            Stage::NextHop | Stage::Ready { .. } | Stage::Done => {}
        }
        self.signal = Some(signal);
    }

    /// When the current wait times out, if the fetch is waiting.
    pub fn deadline(&self) -> Option<Instant> {
        match &self.stage {
            Stage::Preflight { deadline, .. }
            | Stage::Head { deadline, .. }
            | Stage::Fill { deadline, .. } => Some(*deadline),
            Stage::NextHop | Stage::Ready { .. } | Stage::Done => None,
        }
    }

    /// Advance with the events received so far: the response or the
    /// network error once there is one, `None` while waiting. Polling a
    /// finished fetch again returns `None`.
    pub fn poll(&mut self, fetcher: &mut Fetcher) -> Option<Result<FetchResponse, NetworkError>> {
        if matches!(self.stage, Stage::Done) {
            return None;
        }
        let result = match self.advance(fetcher) {
            Ok(None) => return None,
            Ok(response) => response.map(Ok),
            Err(error) => Some(Err(error)),
        };
        self.stage = Stage::Done;
        if let (Some(interceptor), Some(result)) = (fetcher.interceptor.clone(), &result) {
            let outcome = match result {
                Ok(response) => Completion::Delivered(response.status()),
                Err(_) => Completion::Failed,
            };
            let request = &self.request;
            interceptor.completed(
                &InterceptRequest {
                    url: &request.url,
                    method: &request.method,
                    destination: request.destination,
                    navigation: request.mode == RequestMode::Navigate,
                    initiator: &request.origin,
                    third_party: request.mode != RequestMode::Navigate
                        && !fetcher
                            .suffixes()
                            .is_same_site(&request.origin, &request.url.origin()),
                    redirect_count: 0,
                    headers: &request.headers,
                },
                outcome,
            );
        }
        result
    }

    fn advance(&mut self, fetcher: &mut Fetcher) -> Result<Option<FetchResponse>, NetworkError> {
        loop {
            let stage = std::mem::replace(&mut self.stage, Stage::Done);
            self.stage = match stage {
                Stage::Done => return Ok(None),
                Stage::NextHop => fetcher.start_hop(self)?,
                Stage::Preflight {
                    exchange,
                    current,
                    origin,
                    deadline,
                } => match exchange.next_event(Some(Duration::ZERO)) {
                    Some(NetEvent::Response(head)) => {
                        drop(exchange);
                        let hop = self.hop.as_ref().expect("a running fetch");
                        fetcher.finish_preflight(&self.request, hop, &current, &origin, &head)?;
                        fetcher.start_request(self, current, origin)?
                    }
                    Some(NetEvent::Failed(error)) => return Err(NetworkError::Transport(error)),
                    Some(NetEvent::Body(_) | NetEvent::Finished) => {
                        unreachable!("an exchange reports its head before any body or end")
                    }
                    None if Instant::now() >= deadline => return Err(NetworkError::HeadTimeout),
                    None => {
                        self.stage = Stage::Preflight {
                            exchange,
                            current,
                            origin,
                            deadline,
                        };
                        return Ok(None);
                    }
                },
                Stage::Head {
                    exchange,
                    current,
                    origin,
                    sent,
                    deadline,
                } => match exchange.next_event(Some(Duration::ZERO)) {
                    Some(NetEvent::Response(head)) => {
                        let hop = self.hop.as_ref().expect("a running fetch");
                        match fetcher.network_head(hop, &current, &sent, head, exchange)? {
                            HeadOutcome::Ready(head, exchange) => Stage::Ready {
                                head,
                                exchange,
                                current,
                                origin,
                            },
                            HeadOutcome::Fill(head, exchange, max_bytes) => Stage::Fill {
                                head,
                                exchange,
                                current,
                                origin,
                                partition: sent.partition,
                                wire_headers: sent.wire_headers,
                                max_bytes,
                                overflowed: false,
                                now: sent.now,
                                body: Vec::new(),
                                deadline: Instant::now() + fetcher.head_timeout,
                            },
                        }
                    }
                    Some(NetEvent::Failed(error)) => return Err(NetworkError::Transport(error)),
                    Some(NetEvent::Body(_) | NetEvent::Finished) => {
                        unreachable!("an exchange reports its head before any body or end")
                    }
                    None if Instant::now() >= deadline => return Err(NetworkError::HeadTimeout),
                    None => {
                        self.stage = Stage::Head {
                            exchange,
                            current,
                            origin,
                            sent,
                            deadline,
                        };
                        return Ok(None);
                    }
                },
                Stage::Fill {
                    head,
                    exchange,
                    current,
                    origin,
                    partition,
                    wire_headers,
                    max_bytes,
                    mut overflowed,
                    now,
                    mut body,
                    mut deadline,
                } => {
                    let mut finished = false;
                    while let Some(event) = exchange.next_event(Some(Duration::ZERO)) {
                        match event {
                            NetEvent::Body(bytes) => {
                                if !overflowed {
                                    if bytes.len() > max_bytes.saturating_sub(body.len()) {
                                        overflowed = true;
                                        body.clear();
                                    } else {
                                        body.extend_from_slice(&bytes);
                                    }
                                }
                                // As `read_all`: the timeout is per piece.
                                deadline = Instant::now() + fetcher.head_timeout;
                            }
                            NetEvent::Finished => {
                                finished = true;
                                break;
                            }
                            NetEvent::Failed(error) => {
                                return Err(NetworkError::Transport(error));
                            }
                            NetEvent::Response(_) => unreachable!("one head per exchange"),
                        }
                    }
                    if finished {
                        if !overflowed {
                            fetcher
                                .cache
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .store(
                                    &partition,
                                    &current,
                                    &wire_headers,
                                    head.clone(),
                                    body.clone(),
                                    now,
                                );
                        }
                        Stage::Ready {
                            head,
                            exchange: Exchange::from_body(body),
                            current,
                            origin,
                        }
                    } else if Instant::now() >= deadline {
                        return Err(NetworkError::BodyTimeout);
                    } else {
                        self.stage = Stage::Fill {
                            head,
                            exchange,
                            current,
                            origin,
                            partition,
                            wire_headers,
                            max_bytes,
                            overflowed,
                            now,
                            body,
                            deadline,
                        };
                        return Ok(None);
                    }
                }
                Stage::Ready {
                    head,
                    exchange,
                    current,
                    origin,
                } => match fetcher.finish_hop(self, head, exchange, &current, &origin)? {
                    Some(response) => return Ok(Some(response)),
                    None => Stage::NextHop,
                },
            };
        }
    }
}

/// Several fetches in flight at once on one thread (TD-161, TD-165):
/// their exchanges run on the transport's threads, and [`Self::wait`]
/// returns as soon as any of them can move.
pub struct FetchController<'a> {
    signal: Arc<Signal>,
    pending: Vec<(u64, PendingFetch<'a>)>,
    next_id: u64,
}

impl fmt::Debug for FetchController<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FetchController")
            .field("pending", &self.pending.len())
            .finish_non_exhaustive()
    }
}

impl Default for FetchController<'_> {
    fn default() -> Self {
        Self {
            signal: Arc::new(Signal::default()),
            pending: Vec::new(),
            next_id: 0,
        }
    }
}

impl<'a> FetchController<'a> {
    /// Start `request` with a client policy check before every hop; its
    /// id names it in [`Self::wait`]'s results.
    pub fn start(
        &mut self,
        fetcher: &mut Fetcher,
        request: FetchRequest,
        allow: impl Into<Allow<'a>>,
    ) -> Result<u64, NetworkError> {
        let mut pending = fetcher.begin_with(request, allow)?;
        pending.attach(Arc::clone(&self.signal));
        let id = self.next_id;
        self.next_id += 1;
        self.pending.push((id, pending));
        Ok(id)
    }

    /// Fetches still in flight.
    pub fn len(&self) -> usize {
        self.pending.len()
    }

    /// Whether nothing is in flight.
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    /// Cancel the fetch `id`, if it is still in flight.
    pub fn cancel(&mut self, id: u64) {
        self.pending.retain(|(other, _)| *other != id);
    }

    /// Advance every fetch, and return those that finished, in the
    /// order they were started. Waits until at least one finishes or
    /// `until` passes; an empty controller returns at once.
    pub fn wait(
        &mut self,
        fetcher: &mut Fetcher,
        until: Option<Instant>,
    ) -> Vec<(u64, Result<FetchResponse, NetworkError>)> {
        loop {
            let seen = self.signal.count();
            let mut done = Vec::new();
            let mut index = 0;
            while index < self.pending.len() {
                if let Some(result) = self.pending[index].1.poll(fetcher) {
                    let (id, _) = self.pending.remove(index);
                    done.push((id, result));
                } else {
                    index += 1;
                }
            }
            if !done.is_empty() || self.pending.is_empty() {
                return done;
            }
            let next_deadline = self
                .pending
                .iter()
                .filter_map(|(_, pending)| pending.deadline())
                .min();
            let deadline = match (next_deadline, until) {
                (Some(a), Some(b)) => a.min(b),
                (Some(a), None) => a,
                (None, Some(b)) => b,
                (None, None) => Instant::now() + Duration::from_millis(50),
            };
            if !self.signal.wait(seen, deadline)
                && until.is_some_and(|until| Instant::now() >= until)
            {
                return done;
            }
        }
    }
}
