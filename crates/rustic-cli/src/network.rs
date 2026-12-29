//! Loading documents and subresources over HTTP(S) for the development
//! command line (M6, NET-02/NET-05).
//!
//! The network is off unless the user grants origins: `--allow-origin
//! ORIGIN=ADDR` routes one `http`/`https` origin to a loopback socket
//! address (a fixture server, ADR 0051), `--allow-origin ORIGIN` lets one
//! origin resolve through the system resolver, and `--allow-remote` lets
//! every origin resolve (TD-157); resolved names reach only public
//! addresses, never loopback or private ones. `--ca-file PEM` replaces the platform trust store with the
//! given roots, for fixture servers with their own certificate authority.
//! Without a grant an `http(s)` argument fails before anything is sent.
//!
//! A document arrives through [`rustic_net::navigation::Navigation`]; its
//! response URL is the base URL and origin, its `Content-Type` charset the
//! transport encoding, and its policy container the CSP every subresource
//! is checked against. Each stylesheet, script and image request then
//! passes, on every hop, the document's CSP and the mixed-content check;
//! responses are checked for status and, for scripts and stylesheets,
//! for their MIME type (`X-Content-Type-Options: nosniff`).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::net::SocketAddr;
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::Duration;

use rustic_base::{CancellationToken, EscapedText};
use rustic_encoding::Encoding;
use rustic_net::cookie::{CookieJar, CookieLimits};
use rustic_net::cors::CredentialsMode;
use rustic_net::csp::{CspList, FetchDirective, Verdict};
use rustic_net::fetch::{
    Destination, FetchRequest, FetchResponse, Fetcher, NetworkError, RequestMode,
};
use rustic_net::loading::{LoadRole, LoadScheduler, request_priority, set_priority_header};
use rustic_net::mime::{MimeType, extract_mime_type};
use rustic_net::mixed_content::{self, MixedContent};
use rustic_net::navigation::{
    DocumentKind, Navigation, NavigationError, NavigationOutcome, NavigationRequest,
    PolicyContainer,
};
use rustic_net::referrer::ReferrerPolicy;
use rustic_net::site::{PublicSuffixList, Site};
use rustic_net::tls::TlsConfig;
use rustic_net::{FetchPriority, HttpPriority, NetworkPolicy, Transport, TransportLimits};
use rustic_style::FetchError;
use rustic_url::{Origin, Url};

/// Most `--allow-origin` grants per run.
const MAX_ORIGIN_GRANTS: usize = 64;
/// Largest `--ca-file` accepted.
const MAX_CA_FILE_BYTES: u64 = 1024 * 1024;
/// How long to wait for a response head, and for each piece of a body.
pub(crate) const NETWORK_TIMEOUT: Duration = Duration::from_secs(25);
pub(crate) const MAX_STREAMED_FETCH_BODIES: usize = 16;
/// Most distinct stylesheet charsets remembered per document.
const MAX_REMEMBERED_CHARSETS: usize = 4096;

/// The user's network grants, parsed once from the arguments.
#[derive(Default)]
struct NetworkConfig {
    /// Granted origins: a fixed loopback address, or `None` to resolve.
    routes: Vec<(Url, Option<SocketAddr>)>,
    /// `--allow-remote`: every origin may resolve.
    any_remote: bool,
    /// `--offline`: refuse all network requests with [`NetworkLoadError::Offline`].
    offline: bool,
    ca_pem: Option<Vec<u8>>,
    /// The user's locale, for the HTML fallback encoding (`--locale`).
    locale: Option<String>,
    /// Where navigations that turn into downloads are saved
    /// (`--download-dir`); without it downloads are refused.
    download_dir: Option<std::path::PathBuf>,
    /// Rustic Block, when `--filter-list` or `--filter-rules` was given:
    /// every fetch of the run passes through it (ADR 0102).
    blocker: Option<std::sync::Arc<rustic_block::engine::BlockEngine>>,
    /// A renderer's cosmetic plan from the broker (`--block-cosmetics`).
    cosmetics: Option<String>,
    /// Installed extensions' request hooks (`--extension`), served by the
    /// extension host's own thread.
    extensions: Option<std::sync::Arc<rustic_extensions::broker::ExtensionInterceptor>>,
    /// `--no-speculative-loading`: no preload scanner, no request
    /// priorities, no speculation rules (the baseline for measurements).
    no_speculative: bool,
    /// `--loading-stats`: report each session's preload use on stderr.
    loading_stats: bool,
}

/// Most `--extension` packages per run.
const MAX_EXTENSIONS: usize = 16;
/// Largest `--extension` package.
const MAX_EXTENSION_BYTES: u64 = 64 * 1024 * 1024;

/// Start the extension host on its own thread (its agents are not `Send`)
/// with `packages` installed. Naming a package on the command line is the
/// user's consent to its permission prompt, which is printed. Returns the
/// fetcher-side interceptor once every package is installed and running.
fn start_extension_host(
    packages: Vec<Vec<u8>>,
) -> Result<rustic_extensions::broker::ExtensionInterceptor, String> {
    let (interceptor, calls) = rustic_extensions::broker::channel_pair();
    let (ready, installed) = std::sync::mpsc::channel::<Result<(), String>>();
    std::thread::Builder::new()
        .name("rustic-extensions".into())
        .spawn(move || {
            let mut host = rustic_extensions::host::ExtensionHost::new();
            for bytes in &packages {
                let outcome = host
                    .request_install(bytes)
                    .and_then(|prompt| {
                        eprintln!("rustic: installing extension: {}", prompt.render());
                        let id = prompt.extension.clone();
                        host.approve_install(&id)
                    })
                    .map_err(|e| format!("--extension: {e}"));
                if let Err(error) = outcome {
                    let _ = ready.send(Err(error));
                    return;
                }
            }
            let _ = ready.send(Ok(()));
            let started = std::time::Instant::now();
            let mut pages: std::collections::BTreeMap<(u64, u64), rustic_engine::ScriptedDocument> =
                std::collections::BTreeMap::new();
            // Serve request hooks until the run ends (the thread is
            // detached; the process exit stops it).
            loop {
                host.serve_broker(&calls, Duration::from_millis(50));
                host.set_time(started.elapsed());
                host.tick(&mut pages);
            }
        })
        .map_err(|e| format!("--extension: {e}"))?;
    installed
        .recv()
        .map_err(|_| "--extension: the extension host stopped".to_owned())??;
    Ok(interceptor)
}

/// Most `--filter-list` files per run.
const MAX_FILTER_LISTS: usize = 16;
/// Largest `--filter-rules` file.
const MAX_FILTER_RULES_BYTES: u64 = 1024 * 1024;

/// Read one bounded regular file named by an option.
fn read_option_file(option: &str, path: &OsStr, max: u64) -> Result<String, String> {
    let metadata = std::fs::metadata(path).map_err(|e| format!("{option}: {e}"))?;
    if !metadata.is_file() || metadata.len() > max {
        return Err(format!(
            "{option} must be a regular file of at most {max} bytes"
        ));
    }
    let bytes = std::fs::read(path).map_err(|e| format!("{option}: {e}"))?;
    String::from_utf8(bytes).map_err(|_| format!("{option}: the file is not UTF-8"))
}

/// Build Rustic Block from the user's lists and dynamic rules. Lists on
/// the command line are the user's own (`ListAuth::User`): nothing is
/// fetched, and `!#include` is refused.
fn build_blocker(
    lists: &[String],
    rules: Option<&str>,
) -> Result<rustic_block::engine::BlockEngine, String> {
    use rustic_block::lists::{ListLimits, compile};
    let limits = ListLimits::default();
    let mut filters = Vec::new();
    for text in lists {
        let list =
            compile(text, &limits, &mut |_| None).map_err(|e| format!("--filter-list: {e}"))?;
        filters.extend(list.filters);
    }
    let rules = match rules {
        Some(text) => {
            let (rules, errors) = rustic_block::dynamic::DynamicRules::parse(text);
            if let Some(error) = errors.first() {
                return Err(format!("--filter-rules: {error}"));
            }
            rules
        }
        None => rustic_block::dynamic::DynamicRules::default(),
    };
    let engine = rustic_block::engine::BlockEngine::new(PublicSuffixList::bundled(), false);
    engine.publish(filters, rules);
    Ok(engine)
}

static CONFIG: OnceLock<NetworkConfig> = OnceLock::new();

/// Remove `--allow-origin`, `--ca-file` and `--locale` options from `args` and keep
/// them for the run. Values are validated here, so a bad grant is a usage
/// error before any command runs.
pub fn configure(args: Vec<OsString>) -> Result<Vec<OsString>, String> {
    let mut output = Vec::new();
    let mut config = NetworkConfig::default();
    let mut lists: Vec<String> = Vec::new();
    let mut rules: Option<String> = None;
    let mut packages: Vec<Vec<u8>> = Vec::new();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        if arg == "--" {
            output.push(arg);
            output.extend(args);
            break;
        }
        if arg == "--allow-origin" {
            let value = args
                .next()
                .and_then(|value| value.into_string().ok())
                .ok_or("--allow-origin requires ORIGIN=ADDRESS")?;
            if config.routes.len() >= MAX_ORIGIN_GRANTS {
                return Err("at most 64 --allow-origin grants are accepted".into());
            }
            config.routes.push(parse_grant(&value)?);
        } else if arg == "--allow-remote" {
            config.any_remote = true;
        } else if arg == "--offline" {
            config.offline = true;
        } else if arg == "--ca-file" {
            let path = args.next().ok_or("--ca-file requires a PEM file")?;
            let metadata = std::fs::metadata(&path).map_err(|e| format!("--ca-file: {e}"))?;
            if !metadata.is_file() || metadata.len() > MAX_CA_FILE_BYTES {
                return Err("--ca-file must be a regular file of at most 1 MiB".into());
            }
            let pem = std::fs::read(&path).map_err(|e| format!("--ca-file: {e}"))?;
            TlsConfig::with_roots_pem(&pem).map_err(|e| format!("--ca-file: {e}"))?;
            config.ca_pem = Some(pem);
        } else if arg == "--download-dir" {
            let dir = args.next().ok_or("--download-dir requires a directory")?;
            let dir = std::path::PathBuf::from(dir);
            if !dir.is_dir() {
                return Err("--download-dir must name an existing directory".into());
            }
            config.download_dir = Some(dir);
        } else if arg == "--locale" {
            let locale = args
                .next()
                .and_then(|value| value.into_string().ok())
                .filter(|value| {
                    (1..=35).contains(&value.len())
                        && value
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
                })
                .ok_or("--locale requires a language tag such as en or zh-TW")?;
            config.locale = Some(locale);
        } else if arg == "--filter-list" {
            let path = args
                .next()
                .ok_or("--filter-list requires a filter list file")?;
            if lists.len() >= MAX_FILTER_LISTS {
                return Err("at most 16 --filter-list files are accepted".into());
            }
            let max = rustic_block::lists::ListLimits::default().max_bytes as u64;
            lists.push(read_option_file("--filter-list", &path, max)?);
        } else if arg == "--filter-rules" {
            let path = args.next().ok_or("--filter-rules requires a rules file")?;
            rules = Some(read_option_file(
                "--filter-rules",
                &path,
                MAX_FILTER_RULES_BYTES,
            )?);
        } else if arg == "--extension" {
            let path = args
                .next()
                .ok_or("--extension requires an extension package")?;
            if packages.len() >= MAX_EXTENSIONS {
                return Err("at most 16 --extension packages are accepted".into());
            }
            let metadata = std::fs::metadata(&path).map_err(|e| format!("--extension: {e}"))?;
            if !metadata.is_file() || metadata.len() > MAX_EXTENSION_BYTES {
                return Err("--extension must be a regular file of at most 64 MiB".into());
            }
            packages.push(std::fs::read(&path).map_err(|e| format!("--extension: {e}"))?);
        } else if arg == "--no-speculative-loading" {
            config.no_speculative = true;
        } else if arg == "--loading-stats" {
            config.loading_stats = true;
        } else if arg == "--block-cosmetics" {
            let plan = args
                .next()
                .and_then(|value| value.into_string().ok())
                .filter(|value| value.len() <= rustic_block::content::MAX_TRANSPORT_BYTES)
                .ok_or("--block-cosmetics requires a cosmetic plan")?;
            config.cosmetics = Some(plan);
        } else {
            output.push(arg);
        }
    }
    if !lists.is_empty() || rules.is_some() {
        config.blocker = Some(std::sync::Arc::new(build_blocker(
            &lists,
            rules.as_deref(),
        )?));
    }
    if !packages.is_empty() {
        config.extensions = Some(std::sync::Arc::new(start_extension_host(packages)?));
    }
    if CONFIG.set(config).is_err() {
        return Err("network options configured twice".into());
    }
    Ok(output)
}

/// `ORIGIN=ADDRESS`, for example `http://a.test=127.0.0.1:8080` (a
/// loopback fixture), or `ORIGIN` alone, for example `https://example.com`
/// (resolved, public addresses only).
fn parse_grant(value: &str) -> Result<(Url, Option<SocketAddr>), String> {
    let invalid = || {
        format!(
            "--allow-origin {}: expected an http(s) ORIGIN, or ORIGIN=ADDRESS with a loopback \
             address",
            EscapedText(value)
        )
    };
    let (origin, address) = match value.rsplit_once('=') {
        Some((origin, address)) => (origin, Some(address)),
        None => (value, None),
    };
    let origin = Url::parse(origin, None).map_err(|_| invalid())?;
    let mut policy = NetworkPolicy::deny_all();
    let address = match address {
        Some(address) => {
            let address: SocketAddr = address.parse().map_err(|_| invalid())?;
            policy.allow(&origin, address).map_err(|_| invalid())?;
            Some(address)
        }
        None => {
            policy.allow_resolved(&origin).map_err(|_| invalid())?;
            None
        }
    };
    Ok((origin, address))
}

/// The locale whose HTML fallback encoding a network document without an
/// encoding declaration uses: `--locale`, else `en` (windows-1252), so
/// output does not depend on the environment.
pub fn fallback_locale() -> &'static str {
    CONFIG
        .get()
        .and_then(|config| config.locale.as_deref())
        .unwrap_or("en")
}

/// Whether the loading pipeline speculates (preload scanner, request
/// priorities, speculation rules); `--no-speculative-loading` turns it off
/// for baseline measurements (ADR 0118).
pub fn speculative_loading() -> bool {
    !CONFIG.get().is_some_and(|config| config.no_speculative)
}

/// Whether `--loading-stats` asked for each session's preload report.
pub(crate) fn loading_stats() -> bool {
    CONFIG.get().is_some_and(|config| config.loading_stats)
}

/// The `--locale` the user gave, if any (a broker passes it on).
pub fn configured_locale() -> Option<&'static str> {
    CONFIG.get().and_then(|config| config.locale.as_deref())
}

/// The Rustic Block cosmetic plan for a document, as transport JSON: the
/// broker's plan when this is a renderer, or one computed from this
/// process's filters. `None` when content filtering is off or the plan is
/// empty.
pub fn block_cosmetics(document: &Url) -> Option<String> {
    let config = CONFIG.get()?;
    if let Some(plan) = &config.cosmetics {
        return Some(plan.clone());
    }
    let plan = config.blocker.as_ref()?.cosmetic_plan(document);
    (!plan.is_empty()).then(|| rustic_block::content::transport_json(&plan))
}

/// The active Rustic Block engine, when content filtering is configured.
#[allow(dead_code, reason = "shell panel hook for Rustic Block")]
pub fn blocker() -> Option<std::sync::Arc<rustic_block::engine::BlockEngine>> {
    CONFIG.get()?.blocker.clone()
}

/// Whether Rustic Block allows a popup from `opener` to `target`.
pub fn block_allow_popup(opener: &Url, target: &Url) -> bool {
    CONFIG
        .get()
        .and_then(|config| config.blocker.as_ref())
        .is_none_or(|engine| engine.allow_popup(opener, target))
}

/// Matching extension content-script bundles for a document at `document`.
pub fn extension_content_scripts(
    document: &Url,
    tab: u64,
    top_frame: bool,
) -> Vec<rustic_extensions::host::ContentScriptBundle> {
    CONFIG
        .get()
        .and_then(|config| config.extensions.as_ref())
        .map(|ext| ext.content_scripts_for_document(document, tab, top_frame, false))
        .unwrap_or_default()
}

/// Effective toolbar actions for installed extensions on `tab`.
pub fn extension_toolbar_actions(tab: u64) -> Vec<rustic_extensions::host::ToolbarActionInfo> {
    CONFIG
        .get()
        .and_then(|config| config.extensions.as_ref())
        .map(|ext| ext.toolbar_actions(tab))
        .unwrap_or_default()
}

/// Dispatch a toolbar action click or open the extension's popup for `tab`.
#[allow(dead_code, reason = "shell panel hook for extension toolbar actions")]
pub fn extension_click_action(
    id: &rustic_extensions::package::ExtensionId,
    tab: u64,
    url: &Url,
) -> Result<Option<rustic_extensions::host::PopupView>, String> {
    let Some(ext) = CONFIG.get().and_then(|config| config.extensions.as_ref()) else {
        return Err("no extensions configured".to_owned());
    };
    ext.click_action_or_open_popup(id, tab, url)
}

/// Close any open extension popup.
#[allow(dead_code, reason = "shell panel hook for extension popups")]
pub fn extension_close_popup() -> bool {
    CONFIG
        .get()
        .and_then(|config| config.extensions.as_ref())
        .is_some_and(|ext| ext.close_popup())
}

/// The download folder `--download-dir` granted, if any.
#[cfg_attr(
    not(feature = "window"),
    expect(dead_code, reason = "read by the window shell")
)]
pub(crate) fn download_dir() -> Option<std::path::PathBuf> {
    CONFIG
        .get_or_init(NetworkConfig::default)
        .download_dir
        .clone()
}

/// Whether any origin is routed to a loopback fixture address (an
/// AppContainer cannot reach those, TD-176).
#[cfg(windows)]
pub(crate) fn has_loopback_grants() -> bool {
    CONFIG
        .get()
        .is_some_and(|config| config.routes.iter().any(|(_, address)| address.is_some()))
}

/// Whether the interactive browser window (`rustic view`) enabled default
/// public-web access (`web.network_default`).
static BROWSER_WINDOW_ACCESS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Hosts blocked by per-site network/Shields controls in the browser window.
static SITE_BLOCKLIST: std::sync::Mutex<std::collections::BTreeSet<String>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());

/// Enable default public-web `http(s)` access for the interactive browser
/// window (`rustic view`, `web.network_default`), preserving public-unicast
/// SSRF isolation and honoring `--offline` or explicit `--allow-origin`
/// overrides.
pub fn enable_browser_window_access() {
    BROWSER_WINDOW_ACCESS.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Whether interactive browser-window default web access is active.
pub fn browser_window_access() -> bool {
    BROWSER_WINDOW_ACCESS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Whether `--offline` was given.
pub fn is_offline() -> bool {
    CONFIG.get().is_some_and(|config| config.offline)
}

/// Whether the browser window currently uses general public-web resolution
/// (not offline, and not restricted to explicit `--allow-origin` fixtures).
pub fn browser_window_uses_public_web() -> bool {
    let config = CONFIG.get_or_init(NetworkConfig::default);
    effective_policy(config).allows_public_web()
}

/// Block `host` (case-insensitive) via per-site browser network controls.
pub fn block_site(host: &str) {
    let normalized = normalize_host(host);
    if !normalized.is_empty() {
        if let Ok(mut list) = SITE_BLOCKLIST.lock() {
            list.insert(normalized);
        }
    }
}

/// Remove a per-site block on `host`.
pub fn unblock_site(host: &str) {
    let normalized = normalize_host(host);
    if let Ok(mut list) = SITE_BLOCKLIST.lock() {
        list.remove(&normalized);
    }
}

/// Whether `host` (or any parent domain in the per-site blocklist) is blocked.
pub fn is_site_blocked(host: &str) -> bool {
    let normalized = normalize_host(host);
    if normalized.is_empty() {
        return false;
    }
    SITE_BLOCKLIST
        .lock()
        .is_ok_and(|list| host_matches_blocklist(&normalized, &list))
}

fn normalize_host(host: &str) -> String {
    host.trim().trim_end_matches('.').to_ascii_lowercase()
}

fn host_matches_blocklist(host: &str, blocked: &std::collections::BTreeSet<String>) -> bool {
    if blocked.contains(host) {
        return true;
    }
    let mut rest = host;
    while let Some((_, parent)) = rest.split_once('.') {
        if blocked.contains(parent) {
            return true;
        }
        rest = parent;
    }
    false
}

/// Effective network access policy for a browser window or CLI run
/// (`web.network_default`).
///
/// Interactive browser windows (`rustic view`) reach public `http://` and
/// `https://` websites out of the box without `--allow-origin` CLI grants,
/// while preserving `rustic-net`'s public-unicast-only SSRF boundary so
/// remote pages cannot reach loopback, RFC 1918 private, or link-local
/// addresses. Explicit `--allow-origin` grants, `--offline`, and per-site
/// Shields/permission blocks govern access cleanly.
#[derive(Clone)]
pub struct DefaultWebAccessPolicy {
    allow_public_web: bool,
    offline: bool,
    routes: Vec<(Url, Option<SocketAddr>)>,
    blocked_hosts: std::collections::BTreeSet<String>,
    blocker: Option<std::sync::Arc<rustic_block::engine::BlockEngine>>,
    in_process_transport: bool,
}

impl fmt::Debug for DefaultWebAccessPolicy {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("DefaultWebAccessPolicy")
            .field("allow_public_web", &self.allow_public_web)
            .field("offline", &self.offline)
            .field("routes", &self.routes.len())
            .field("blocked_hosts", &self.blocked_hosts.len())
            .field("has_blocker", &self.blocker.is_some())
            .field("in_process_transport", &self.in_process_transport)
            .finish()
    }
}

impl DefaultWebAccessPolicy {
    /// Default policy for an interactive browser window (`rustic view`):
    /// reaches public `http(s)` websites out of the box while blocking
    /// loopback and private-network SSRF targets.
    pub fn for_browser_window() -> Self {
        Self {
            allow_public_web: true,
            offline: false,
            routes: Vec::new(),
            blocked_hosts: std::collections::BTreeSet::new(),
            blocker: None,
            in_process_transport: false,
        }
    }

    /// Build an effective policy from CLI options and whether this run is an
    /// interactive browser window.
    ///
    /// - `--offline` always denies network access ([`NetworkLoadError::Offline`]).
    /// - In browser-window mode with no explicit `--allow-origin` routes,
    ///   general public-web resolution is enabled by default.
    /// - When explicit `--allow-origin` routes are supplied (without
    ///   `--allow-remote`), access stays restricted to those origins so
    ///   isolated test harnesses remain hermetic.
    /// - Headless CLI commands keep default-deny unless `--allow-origin` or
    ///   `--allow-remote` is given.
    pub fn from_cli_grants(
        routes: Vec<(Url, Option<SocketAddr>)>,
        any_remote: bool,
        offline: bool,
        browser_window: bool,
    ) -> Self {
        let allow_public_web = if offline {
            false
        } else if browser_window {
            any_remote || routes.is_empty()
        } else {
            any_remote
        };
        Self {
            allow_public_web,
            offline,
            routes,
            blocked_hosts: std::collections::BTreeSet::new(),
            blocker: None,
            in_process_transport: false,
        }
    }

    /// Run HTTP exchanges on in-process transport threads rather than
    /// spawning a `rustic __network` helper process (used by library tests
    /// where `current_exe()` is the test harness binary).
    pub fn with_in_process_transport(mut self, in_process: bool) -> Self {
        self.in_process_transport = in_process;
        self
    }

    /// Toggle offline mode (`--offline`).
    pub fn with_offline(mut self, offline: bool) -> Self {
        self.offline = offline;
        if offline {
            self.allow_public_web = false;
        }
        self
    }

    /// Add an explicit `--allow-origin` route. When called without
    /// `--allow-remote`, restricts general public-web resolution to explicit
    /// origins.
    pub fn allow_origin(&mut self, origin: Url, address: Option<SocketAddr>) {
        self.routes.push((origin, address));
    }

    /// Attach a Shields [`rustic_block::engine::BlockEngine`] for per-site
    /// filtering.
    pub fn with_blocker(
        mut self,
        blocker: std::sync::Arc<rustic_block::engine::BlockEngine>,
    ) -> Self {
        self.blocker = Some(blocker);
        self
    }

    /// Block `host` (and its subdomains) via per-site network controls.
    pub fn block_host(&mut self, host: &str) {
        let normalized = normalize_host(host);
        if !normalized.is_empty() {
            self.blocked_hosts.insert(normalized);
        }
    }

    /// Unblock `host` in per-site network controls.
    pub fn unblock_host(&mut self, host: &str) {
        let normalized = normalize_host(host);
        self.blocked_hosts.remove(&normalized);
    }

    /// Whether `host` is blocked by this policy's per-site host controls.
    pub fn is_host_blocked(&self, host: &str) -> bool {
        let normalized = normalize_host(host);
        if normalized.is_empty() {
            return false;
        }
        host_matches_blocklist(&normalized, &self.blocked_hosts)
    }

    /// Whether offline mode is active.
    pub fn is_offline(&self) -> bool {
        self.offline
    }

    /// Whether general public-web resolution is allowed.
    pub fn allows_public_web(&self) -> bool {
        !self.offline && self.allow_public_web
    }

    /// Convert to `rustic-net`'s [`NetworkPolicy`], preserving public-unicast
    /// SSRF isolation for all resolved origins.
    pub fn to_network_policy(&self) -> Result<NetworkPolicy, NetworkLoadError> {
        if self.offline {
            return Ok(NetworkPolicy::deny_all());
        }
        let mut policy = NetworkPolicy::deny_all();
        if self.allow_public_web {
            policy.allow_any_remote();
        }
        for (origin, address) in &self.routes {
            match address {
                Some(address) => policy.allow(origin, *address),
                None => policy.allow_resolved(origin),
            }
            .map_err(|_| NetworkLoadError::NoGrants)?;
        }
        Ok(policy)
    }

    /// Validate whether a top-level navigation to `url` is admitted by offline
    /// state, scheme, per-site host/Shields controls, and origin grants.
    pub fn allows_navigation(&self, url: &Url) -> Result<(), NetworkLoadError> {
        if self.offline {
            return Err(NetworkLoadError::Offline);
        }
        if !matches!(url.scheme(), "http" | "https") {
            return Err(NetworkLoadError::Navigation(
                NavigationError::UnsupportedScheme,
            ));
        }
        if let Some(host) = url.host().map(rustic_url::Host::serialize) {
            if self.is_host_blocked(&host) || is_site_blocked(&host) {
                return Err(NetworkLoadError::Navigation(NavigationError::Network(
                    NetworkError::BlockedByClient,
                )));
            }
        }
        if let Some(blocker) = &self.blocker {
            let initiator = Origin::opaque();
            let headers = rustic_net::Headers::new();
            let req = rustic_net::intercept::InterceptRequest {
                url,
                method: "GET",
                destination: Destination::Document,
                navigation: true,
                initiator: &initiator,
                third_party: false,
                redirect_count: 0,
                headers: &headers,
            };
            if matches!(
                rustic_net::intercept::RequestInterceptor::before_request(blocker.as_ref(), &req),
                rustic_net::intercept::BeforeRequest::Cancel
            ) {
                return Err(NetworkLoadError::Navigation(NavigationError::Network(
                    NetworkError::BlockedByClient,
                )));
            }
        }
        if !self.allow_public_web && self.routes.is_empty() {
            return Err(NetworkLoadError::NoGrants);
        }
        Ok(())
    }

    /// Resolve and check the target socket address for `url` using `resolve`,
    /// enforcing offline mode, per-site blocks, and public-unicast SSRF
    /// isolation.
    pub fn check_address(
        &self,
        url: &Url,
        resolve: &rustic_net::Resolver,
    ) -> Result<SocketAddr, rustic_net::PolicyError> {
        if self.offline {
            return Err(rustic_net::PolicyError::NotAllowed);
        }
        if let Some(host) = url.host().map(rustic_url::Host::serialize) {
            if self.is_host_blocked(&host) || is_site_blocked(&host) {
                return Err(rustic_net::PolicyError::NotAllowed);
            }
        }
        let policy = self
            .to_network_policy()
            .map_err(|_| rustic_net::PolicyError::NotAllowed)?;
        policy.address(url, resolve)
    }

    /// Navigate to `url` under this explicit policy.
    pub fn navigate(
        &self,
        url: &str,
        max_bytes: usize,
        cancellation: CancellationToken,
    ) -> Result<NetworkDocument, NetworkLoadError> {
        let config = CONFIG.get_or_init(NetworkConfig::default);
        navigate_with_policy(url, self, config, max_bytes, cancellation)
    }
}

/// Request interceptor enforcing per-site host blocks on every fetch hop
/// (navigations, redirects, and subresources).
struct SiteAccessInterceptor {
    blocked_hosts: std::collections::BTreeSet<String>,
}

impl rustic_net::intercept::RequestInterceptor for SiteAccessInterceptor {
    fn before_request(
        &self,
        request: &rustic_net::intercept::InterceptRequest<'_>,
    ) -> rustic_net::intercept::BeforeRequest {
        if let Some(host) = request.url.host().map(rustic_url::Host::serialize) {
            let normalized = normalize_host(&host);
            if host_matches_blocklist(&normalized, &self.blocked_hosts)
                || is_site_blocked(&normalized)
            {
                return rustic_net::intercept::BeforeRequest::Cancel;
            }
        }
        rustic_net::intercept::BeforeRequest::Continue
    }
}

fn effective_policy(config: &NetworkConfig) -> DefaultWebAccessPolicy {
    let mut policy = DefaultWebAccessPolicy::from_cli_grants(
        config.routes.clone(),
        config.any_remote,
        config.offline,
        browser_window_access(),
    );
    if let Some(blocker) = &config.blocker {
        policy = policy.with_blocker(std::sync::Arc::clone(blocker));
    }
    policy
}

/// Whether network loading is permitted (either explicit `--allow-origin` /
/// `--allow-remote` grants, or interactive browser-window default web access,
/// and not `--offline`).
pub fn has_grants() -> bool {
    let config = CONFIG.get_or_init(NetworkConfig::default);
    if config.offline {
        return false;
    }
    !config.routes.is_empty() || config.any_remote || browser_window_access()
}

/// Whether a command-line argument names an `http:` or `https:` URL.
pub fn is_network_argument(argument: &OsStr) -> bool {
    let Some(text) = argument.to_str() else {
        return false;
    };
    let lower = text.get(..8).unwrap_or(text).to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// Why a network document could not be loaded.
#[derive(Debug)]
pub enum NetworkLoadError {
    /// The argument is not a valid URL.
    InvalidUrl,
    /// No `--allow-origin` grants were given.
    NoGrants,
    /// The browser is in offline mode (`--offline`).
    Offline,
    /// The TLS configuration could not be built.
    Tls(String),
    /// The navigation failed.
    Navigation(NavigationError),
    /// Reading the body failed.
    Body(NetworkError),
    /// The response was a download, not a document.
    Download(String),
    /// The download was saved here.
    Saved(String),
    /// Saving the download failed.
    DownloadFailed(String),
    /// A 204 or 205 response: there is no document.
    NoContent,
    /// The response is not HTML.
    NotHtml(String),
    /// The body exceeded `--max-input-bytes`.
    TooLarge(usize),
    /// A streamed body stopped part way (TD-165).
    BodyFailed(String),
    /// The profile could not be read.
    Profile(String),
}

impl fmt::Display for NetworkLoadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUrl => formatter.write_str("not a valid URL"),
            Self::NoGrants => formatter
                .write_str("network loading needs --allow-origin ORIGIN[=ADDRESS] for each origin, or --allow-remote"),
            Self::Offline => formatter.write_str("the browser is offline"),
            Self::Tls(error) => write!(formatter, "TLS setup failed: {error}"),
            Self::Navigation(error) => write!(formatter, "navigation failed: {error}"),
            Self::Body(error) => write!(formatter, "reading the response failed: {error}"),
            Self::Download(name) => write!(
                formatter,
                "the response is a download ({}), not a document",
                EscapedText(name)
            ),
            Self::Saved(path) => write!(
                formatter,
                "the response is a download, not a document; saved as {}",
                EscapedText(path)
            ),
            Self::DownloadFailed(error) => write!(formatter, "the download was not saved: {error}"),
            Self::NoContent => formatter.write_str("the response has no content (204 or 205)"),
            Self::NotHtml(mime) => write!(
                formatter,
                "the response is {}, not an HTML document",
                EscapedText(mime)
            ),
            Self::TooLarge(limit) => write!(formatter, "the response exceeds {limit} bytes"),
            Self::BodyFailed(error) => write!(formatter, "reading the response failed: {error}"),
            Self::Profile(error) => write!(formatter, "profile: {error}"),
        }
    }
}

impl std::error::Error for NetworkLoadError {}

/// A committed network document: its bytes and the session its
/// subresources load through.
#[derive(Debug)]
pub struct NetworkDocument {
    pub(crate) session: Rc<NetworkSession>,
    pub(crate) bytes: Vec<u8>,
    /// The `Content-Type` charset, the HTML "transport layer" encoding.
    pub(crate) transport_encoding: Option<Encoding>,
    /// The document's policy container (CSP and referrer policy).
    pub(crate) policy: PolicyContainer,
}

impl NetworkDocument {
    /// Borrow the [`NetworkSession`] governing this document's subresources.
    pub fn session(&self) -> &NetworkSession {
        &self.session
    }
}

/// A document ready to parse, with the session its loads go through.
#[derive(Debug)]
pub(crate) struct SessionDocument {
    pub(crate) session: Rc<dyn Session>,
    /// The body so far: a streamed document grows as the parser reads it
    /// ([`Session::next_document_chunk`]).
    pub(crate) bytes: RefCell<Vec<u8>>,
    /// The transport-layer encoding (response `charset`).
    pub(crate) transport_encoding: Option<Encoding>,
}

impl From<NetworkDocument> for SessionDocument {
    fn from(document: NetworkDocument) -> Self {
        Self {
            session: document.session,
            bytes: RefCell::new(document.bytes),
            transport_encoding: document.transport_encoding,
        }
    }
}

/// What a subresource request is for.
#[derive(Clone, Debug)]
pub(crate) enum ResourceKind {
    /// A `<link rel=stylesheet>` or `@import`; in a quirks-mode document
    /// a same-origin sheet may have any MIME type.
    Stylesheet { quirks: bool },
    /// An `<img>`.
    Image,
    /// An `@font-face` source: CORS mode with same-origin credentials
    /// (CSS Fonts 4 §4.8.2).
    Font,
    /// A classic or module script.
    Script {
        nonce: Option<String>,
        parser_inserted: bool,
        module: bool,
    },
}

/// A subresource request started ahead of use: its URL, what it is for
/// and its RFC 9218 priority.
pub(crate) type Preload = (Url, ResourceKind, HttpPriority);

/// The priority of a subresource request nobody started ahead of use,
/// from what it is for alone.
pub(crate) fn default_priority(kind: &ResourceKind) -> HttpPriority {
    let role = match kind {
        ResourceKind::Stylesheet { .. } => LoadRole::RenderBlockingStyle,
        ResourceKind::Image => LoadRole::Image,
        ResourceKind::Font => LoadRole::Font,
        ResourceKind::Script { module: true, .. } => LoadRole::DeferredScript,
        ResourceKind::Script { .. } => LoadRole::ParserBlockingScript,
    };
    request_priority(role, FetchPriority::Auto)
}

/// Attach the RFC 9218 `Priority` header when the request is not in CORS mode.
///
/// `Priority` is a transport hint, not an author-set header; placing it in
/// `FetchRequest::headers` for CORS-mode requests (cross-origin `@font-face`
/// fonts and module scripts) would otherwise trigger a spurious CORS preflight
/// for `Access-Control-Request-Headers: priority`.
fn maybe_set_priority_header(request: &mut FetchRequest, priority: HttpPriority) {
    if request.mode != RequestMode::Cors {
        set_priority_header(&mut request.headers, priority);
    }
}

/// The connection state one network document's subresources share.
pub struct NetworkSession {
    /// Shared with the session's frames (one cookie jar and cache).
    fetcher: Rc<RefCell<Fetcher>>,
    live_fetch_bodies: Rc<Cell<usize>>,
    document_url: Url,
    origin: Origin,
    csp: CspList,
    secure: bool,
    referrer_policy: ReferrerPolicy,
    cancellation: CancellationToken,
    charsets: RefCell<HashMap<String, String>>,
    /// The document's COOP, COEP and origin-keying (ADR 0057).
    isolation: rustic_net::isolation::IsolationPolicy,
    /// For a frame's document: the top-level site and the site for
    /// cookies of its requests (ADR 0062); `None` at the top level.
    frame: Option<(Site, Origin)>,
    /// Subresource fetches started ahead of use (TD-165).
    inflight: RefCell<Inflight>,
    /// Non-blocking script `fetch()` and `XMLHttpRequest` transfers in flight.
    async_script_fetches: RefCell<AsyncScriptFetches>,
    /// The rest of a navigated document's body, read as the parser asks
    /// for it (TD-165), and how many more bytes it may have.
    document_rest: RefCell<Option<DocumentRest>>,
    /// The document was served with `Cache-Control: no-store` (it may not
    /// enter the back/forward cache, ADR 0118).
    no_store: bool,
    /// The scanner looking for inline speculation rules in the document's
    /// bytes as the broker relays them (ADR 0118), when navigation
    /// prefetch is on.
    rules: RefCell<Option<RulesScan>>,
}

/// A document's speculation-rules scan.
struct RulesScan {
    scanner: rustic_html::PreloadScanner,
    /// The largest document a prefetch may fetch.
    max_bytes: usize,
}

impl fmt::Debug for NetworkSession {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("NetworkSession")
            .field("policies", &self.csp.policies().len())
            .field("secure", &self.secure)
            .finish_non_exhaustive()
    }
}

/// What a document's loads go through: the network session in the
/// process that owns the network, or an IPC proxy in a renderer.
pub(crate) trait Session: fmt::Debug {
    /// The document URL (its fallback base URL and origin).
    fn document_url(&self) -> &Url;
    /// The document's CSP, for decisions the renderer makes itself.
    fn csp(&self) -> &CspList;
    /// Whether the document is a local file (UTF-8 fallback, no network).
    fn is_local(&self) -> bool {
        false
    }
    /// Whether the document may compile strings (`'unsafe-eval'`).
    fn allows_eval(&self) -> bool {
        self.csp().check_eval().allowed()
    }
    /// Fetch one subresource, at most `max_bytes`.
    fn fetch(
        &self,
        url: &Url,
        kind: &ResourceKind,
        max_bytes: usize,
    ) -> Result<Vec<u8>, FetchError>;
    /// Start fetching subresources the document will ask for, side by
    /// side and most urgent first, so [`Self::fetch`] finds them in
    /// flight or done (TD-165, ADR 0118). Each carries its RFC 9218
    /// priority. A session that cannot does nothing, and each loads on
    /// request.
    fn prefetch(&self, _requests: &[Preload]) {}

    /// Advance existing transfers without waiting for a network event.
    fn image_pending(&self, url: &Url) -> bool {
        self.resource_pending(url, &ResourceKind::Image)
    }
    /// Whether a prefetched subresource of `kind` is still queued or in flight,
    /// advancing existing transfers without waiting for a network event.
    fn resource_pending(&self, _url: &Url, _kind: &ResourceKind) -> bool {
        false
    }
    /// The `charset` label of a subresource already fetched.
    fn charset_of(&self, url: &Url) -> Option<String>;
    /// Run a script `fetch()` synchronously.
    fn script_fetch(
        &self,
        request: rustic_engine::ScriptRequest,
    ) -> Result<rustic_engine::ScriptResponse, rustic_engine::NetworkFailure>;
    /// Start a non-blocking script `fetch()` / `XMLHttpRequest`.
    fn start_script_fetch(
        &self,
        _request: rustic_engine::ScriptRequest,
    ) -> Option<Result<rustic_engine::AsyncFetchId, rustic_engine::NetworkFailure>> {
        None
    }
    /// Poll a non-blocking script fetch started via [`Self::start_script_fetch`].
    fn poll_script_fetch(&self, _id: rustic_engine::AsyncFetchId) -> rustic_engine::AsyncFetchPoll {
        rustic_engine::AsyncFetchPoll::Ready(Err(rustic_engine::NetworkFailure))
    }
    /// Cancel a non-blocking script fetch started via [`Self::start_script_fetch`].
    fn abort_script_fetch(&self, _id: rustic_engine::AsyncFetchId) {}
    /// Open a script `WebSocket` (a local document has none).
    fn websocket(
        &self,
        _request: rustic_net::websocket::WebSocketRequest,
    ) -> Result<Rc<dyn rustic_engine::ScriptWebSocket>, rustic_engine::NetworkFailure> {
        Err(rustic_engine::NetworkFailure)
    }
    /// The document's Web Storage, or `None` for an opaque origin.
    fn storage_host(&self) -> Result<Option<Rc<dyn rustic_engine::StorageHost>>, String>;
    /// Semicolon-joined non-HttpOnly `document.cookie` string for the document.
    fn cookie_header_for_script(&self) -> String {
        String::new()
    }
    /// Apply a `document.cookie = ...` assignment to the session cookie jar.
    fn set_cookie_from_script(&self, _raw: &str) {}
    /// Persist what the load changed (cookies, the profile).
    fn finish(&self) -> Result<(), String>;
    /// The next piece of the document body, `None` at its end (TD-165):
    /// a navigated document streams into the parser as it arrives.
    fn next_document_chunk(&self) -> Result<Option<Vec<u8>>, NetworkLoadError> {
        Ok(None)
    }
    /// The next piece of the document body if one has already arrived,
    /// without waiting: an empty piece when none has, `None` at the end
    /// (the preload scanner reads ahead with it, ADR 0118).
    fn poll_document_chunk(&self) -> Result<Option<Vec<u8>>, NetworkLoadError> {
        Ok(Some(Vec::new()))
    }
    /// Open a popup the page asked for (ADR 0062): only a split run's
    /// broker can, in a renderer of its own.
    fn open_popup(&self, _popup: &rustic_engine::PopupRequest) -> Result<(), String> {
        Err("popups open only in a split run (TD-178)".to_owned())
    }
}

impl Session for NetworkSession {
    fn document_url(&self) -> &Url {
        &self.document_url
    }

    fn csp(&self) -> &CspList {
        &self.csp
    }

    fn fetch(
        &self,
        url: &Url,
        kind: &ResourceKind,
        max_bytes: usize,
    ) -> Result<Vec<u8>, FetchError> {
        self.fetch_resource(url, kind, max_bytes)
    }

    fn resource_pending(&self, url: &Url, kind: &ResourceKind) -> bool {
        {
            let mut fetcher = self.fetcher.borrow_mut();
            let mut state = self.inflight.borrow_mut();
            let finished = state
                .controller
                .wait(&mut fetcher, Some(std::time::Instant::now()));
            state.done.extend(finished);
        }
        self.pump();
        let state = self.inflight.borrow();
        let key = resource_key(url, kind);
        state.queue_keys.contains(&key)
            || state
                .ids
                .get(&key)
                .is_some_and(|start| !state.done.contains_key(&start.id))
    }

    fn prefetch(&self, requests: &[Preload]) {
        self.prefetch_resources(requests);
    }

    fn next_document_chunk(&self) -> Result<Option<Vec<u8>>, NetworkLoadError> {
        self.read_document_chunk(true)
    }

    fn poll_document_chunk(&self) -> Result<Option<Vec<u8>>, NetworkLoadError> {
        self.read_document_chunk(false)
    }

    fn charset_of(&self, url: &Url) -> Option<String> {
        self.charsets.borrow().get(&url.serialize()).cloned()
    }

    fn script_fetch(
        &self,
        request: rustic_engine::ScriptRequest,
    ) -> Result<rustic_engine::ScriptResponse, rustic_engine::NetworkFailure> {
        self.script_fetch_impl(request)
    }

    fn start_script_fetch(
        &self,
        request: rustic_engine::ScriptRequest,
    ) -> Option<Result<rustic_engine::AsyncFetchId, rustic_engine::NetworkFailure>> {
        Some(self.start_script_fetch_impl(request))
    }

    fn poll_script_fetch(&self, id: rustic_engine::AsyncFetchId) -> rustic_engine::AsyncFetchPoll {
        self.poll_script_fetch_impl(id)
    }

    fn abort_script_fetch(&self, id: rustic_engine::AsyncFetchId) {
        self.abort_script_fetch_impl(id);
    }

    fn websocket(
        &self,
        request: rustic_net::websocket::WebSocketRequest,
    ) -> Result<Rc<dyn rustic_engine::ScriptWebSocket>, rustic_engine::NetworkFailure> {
        self.websocket_impl(request)
    }

    fn storage_host(&self) -> Result<Option<Rc<dyn rustic_engine::StorageHost>>, String> {
        let top_level_site = self.frame.as_ref().map(|(site, _)| site);
        crate::storage::host_for_partition(&self.origin, top_level_site)
            .map_err(|error| error.to_string())
    }

    fn cookie_header_for_script(&self) -> String {
        use rustic_net::cookie::CookieContext;
        let same_site = self.frame.as_ref().is_none_or(|(_, c)| !c.is_opaque());
        let top_level_site = self.frame.as_ref().map(|(s, _)| s.clone());
        let context = CookieContext {
            url: &self.document_url,
            same_site,
            top_level_navigation: false,
            safe_method: true,
            http_api: false,
            top_level_site,
        };
        let mut fetcher = self.fetcher.borrow_mut();
        let cookies = fetcher.cookies_mut().cookies_for(&context, now());
        cookies
            .into_iter()
            .map(|c| format!("{}={}", c.name(), c.value()))
            .collect::<Vec<_>>()
            .join("; ")
    }

    fn set_cookie_from_script(&self, raw: &str) {
        use rustic_net::cookie::CookieContext;
        let same_site = self.frame.as_ref().is_none_or(|(_, c)| !c.is_opaque());
        let top_level_site = self.frame.as_ref().map(|(s, _)| s.clone());
        let context = CookieContext {
            url: &self.document_url,
            same_site,
            top_level_navigation: false,
            safe_method: true,
            http_api: false,
            top_level_site,
        };
        let _ = self
            .fetcher
            .borrow_mut()
            .cookies_mut()
            .set_cookie(raw, &context, now());
    }

    fn finish(&self) -> Result<(), String> {
        self.save_cookies().map_err(|error| error.to_string())
    }
}

/// Exposes a [`Session`]'s cookie jar to script `document.cookie`.
#[derive(Debug)]
pub(crate) struct SessionCookies(pub(crate) Rc<dyn Session>);

impl rustic_engine::CookieHost for SessionCookies {
    fn cookie_string(&self) -> String {
        self.0.cookie_header_for_script()
    }

    fn set_cookie(&self, raw: &str) {
        self.0.set_cookie_from_script(raw);
    }
}

impl Drop for NetworkSession {
    fn drop(&mut self) {
        if loading_stats() {
            eprintln!(
                "rustic: loading {}: {}",
                EscapedText(&self.document_url.serialize()),
                self.loading_report()
            );
        }
    }
}

/// A [`Preload`]'s priority as the IPC byte: urgency in the low bits,
/// [`rustic_ipc::protocol::PRIORITY_INCREMENTAL`] for `i`.
pub(crate) fn priority_byte(priority: HttpPriority) -> u8 {
    let incremental = if priority.incremental {
        rustic_ipc::protocol::PRIORITY_INCREMENTAL
    } else {
        0
    };
    priority.urgency.min(HttpPriority::MAX_URGENCY) | incremental
}

/// The priority an IPC byte names (clamped; the renderer's claim is a
/// hint only).
pub(crate) fn priority_from_byte(byte: u8) -> HttpPriority {
    HttpPriority::new(
        byte & 7,
        byte & rustic_ipc::protocol::PRIORITY_INCREMENTAL != 0,
    )
}

/// Unix seconds, the cookie jar's clock.
fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}

/// Navigate to `url` with the configured grants (or interactive browser-window
/// default web access) and read the document, at most `max_bytes` of it.
pub fn navigate(
    url: &str,
    max_bytes: usize,
    cancellation: CancellationToken,
) -> Result<NetworkDocument, NetworkLoadError> {
    let config = CONFIG.get_or_init(NetworkConfig::default);
    let access = effective_policy(config);
    navigate_with_policy(url, &access, config, max_bytes, cancellation)
}

fn navigate_with_policy(
    url: &str,
    access: &DefaultWebAccessPolicy,
    config: &NetworkConfig,
    max_bytes: usize,
    cancellation: CancellationToken,
) -> Result<NetworkDocument, NetworkLoadError> {
    let url = Url::parse(url, None).map_err(|_| NetworkLoadError::InvalidUrl)?;
    let url = rustic_net::privacy::strip_tracking_parameters(&url);
    access.allows_navigation(&url)?;
    let mut fetcher = build_fetcher_with_policy(access, config, max_bytes)?;
    // A persistent profile's cookies outlive the run.
    let saved =
        crate::storage::saved_cookies().map_err(|e| NetworkLoadError::Profile(e.to_string()))?;
    if let Some(saved) = saved {
        if fetcher
            .cookies_mut()
            .import_persistent(&saved, now())
            .is_none()
        {
            eprintln!("rustic: profile: the saved cookies are malformed; ignored");
        }
    }
    let saved_alt_svc =
        crate::storage::saved_alt_svc().map_err(|e| NetworkLoadError::Profile(e.to_string()))?;
    if let Some(saved_alt_svc) = saved_alt_svc {
        if fetcher
            .import_alt_svc_snapshot(
                &saved_alt_svc,
                std::time::Instant::now(),
                u64::try_from(now()).unwrap_or(0),
            )
            .is_err()
        {
            eprintln!("rustic: profile: the saved Alt-Svc cache is malformed; ignored");
        }
    }
    // A speculation-rules prefetch of this URL answers it (ADR 0118).
    let prefetched = take_prefetched(&url);
    let committed = if let Some(committed) = prefetched {
        committed
    } else {
        let navigation = Navigation::new(NavigationRequest::browser(url), NETWORK_TIMEOUT);
        let outcome = navigation
            .run(&mut fetcher)
            .map_err(NetworkLoadError::Navigation)?;
        match outcome {
            NavigationOutcome::Commit(committed) => committed,
            NavigationOutcome::Download(download) => {
                let name = download.sanitized_filename();
                let Some(dir) = &config.download_dir else {
                    return Err(NetworkLoadError::Download(name));
                };
                return Err(match save_download(*download, dir, max_bytes) {
                    Ok(path) => NetworkLoadError::Saved(path.to_string_lossy().into_owned()),
                    Err(error) => NetworkLoadError::DownloadFailed(error.to_string()),
                });
            }
            NavigationOutcome::NoContent => return Err(NetworkLoadError::NoContent),
        }
    };
    if committed.kind != DocumentKind::Html {
        return Err(NetworkLoadError::NotHtml(committed.mime.essence()));
    }
    let document_url = committed.url().clone();
    let transport_encoding = committed.encoding;
    let policy = committed.policy.clone();
    let origin = committed.origin.clone();
    let isolation = rustic_net::isolation::IsolationPolicy::from_headers(
        &committed.headers,
        mixed_content::is_secure_context(&origin, None),
    );
    // The parser reads the rest of the body as it arrives (TD-165).
    let (bytes, rest) = match committed.body {
        rustic_net::navigation::DocumentBody::Bytes(bytes) => (bytes, None),
        rustic_net::navigation::DocumentBody::Network { prefix, exchange } => {
            (prefix, Some(exchange))
        }
    };
    if bytes.len() > max_bytes {
        return Err(NetworkLoadError::TooLarge(max_bytes));
    }
    let no_store = has_no_store(&committed.headers);
    let mut session = NetworkSession::new(fetcher, document_url, origin, &policy, cancellation);
    session.isolation = isolation;
    session.no_store = no_store;
    // Persist cookies set by the document or its redirect chain immediately so
    // concurrent tabs, OAuth/SSO hops and later navigations observe them.
    let _ = session.save_cookies();
    let streamed = rest.is_some();
    session.document_rest = RefCell::new(rest.map(|exchange| DocumentRest {
        exchange,
        left: max_bytes - bytes.len(),
        max_bytes,
    }));
    // Inline speculation rules are honored only without a CSP, which could
    // forbid them (ADR 0118).
    if navigation_prefetch() && session.csp.is_empty() {
        if let Ok(scanner) = rustic_html::PreloadScanner::new(
            transport_encoding.unwrap_or(Encoding::Utf8),
            true,
            rustic_html::TokenizerLimits::default(),
            session.cancellation.clone(),
        ) {
            *session.rules.borrow_mut() = Some(RulesScan { scanner, max_bytes });
            session.scan_speculation_rules(Some(&bytes));
            if !streamed {
                session.scan_speculation_rules(None);
            }
        }
    }
    Ok(NetworkDocument {
        session: Rc::new(session),
        bytes,
        transport_encoding,
        policy,
    })
}

/// Navigate using a constructed [`NavigationRequest`] (for example a `GET` or
/// `POST` form submission with `application/x-www-form-urlencoded` or
/// `multipart/form-data` body).
pub fn navigate_request(
    mut request: NavigationRequest,
    max_bytes: usize,
    cancellation: CancellationToken,
) -> Result<NetworkDocument, NetworkLoadError> {
    request.url = rustic_net::privacy::strip_tracking_parameters(&request.url);
    let config = CONFIG.get_or_init(NetworkConfig::default);
    let access = effective_policy(config);
    access.allows_navigation(&request.url)?;
    let mut fetcher = build_fetcher_with_policy(&access, config, max_bytes)?;
    let saved =
        crate::storage::saved_cookies().map_err(|e| NetworkLoadError::Profile(e.to_string()))?;
    if let Some(saved) = saved {
        if fetcher
            .cookies_mut()
            .import_persistent(&saved, now())
            .is_none()
        {
            eprintln!("rustic: profile: the saved cookies are malformed; ignored");
        }
    }
    let saved_alt_svc =
        crate::storage::saved_alt_svc().map_err(|e| NetworkLoadError::Profile(e.to_string()))?;
    if let Some(saved_alt_svc) = saved_alt_svc {
        if fetcher
            .import_alt_svc_snapshot(
                &saved_alt_svc,
                std::time::Instant::now(),
                u64::try_from(now()).unwrap_or(0),
            )
            .is_err()
        {
            eprintln!("rustic: profile: the saved Alt-Svc cache is malformed; ignored");
        }
    }
    let navigation = Navigation::new(request, NETWORK_TIMEOUT);
    let outcome = navigation
        .run(&mut fetcher)
        .map_err(NetworkLoadError::Navigation)?;
    let committed = match outcome {
        NavigationOutcome::Commit(committed) => committed,
        NavigationOutcome::Download(download) => {
            let name = download.sanitized_filename();
            let Some(dir) = &config.download_dir else {
                return Err(NetworkLoadError::Download(name));
            };
            return Err(match save_download(*download, dir, max_bytes) {
                Ok(path) => NetworkLoadError::Saved(path.to_string_lossy().into_owned()),
                Err(error) => NetworkLoadError::DownloadFailed(error.to_string()),
            });
        }
        NavigationOutcome::NoContent => return Err(NetworkLoadError::NoContent),
    };
    if committed.kind != DocumentKind::Html {
        return Err(NetworkLoadError::NotHtml(committed.mime.essence()));
    }
    let document_url = committed.url().clone();
    let transport_encoding = committed.encoding;
    let policy = committed.policy.clone();
    let origin = committed.origin.clone();
    let isolation = rustic_net::isolation::IsolationPolicy::from_headers(
        &committed.headers,
        mixed_content::is_secure_context(&origin, None),
    );
    let (bytes, rest) = match committed.body {
        rustic_net::navigation::DocumentBody::Bytes(bytes) => (bytes, None),
        rustic_net::navigation::DocumentBody::Network { prefix, exchange } => {
            (prefix, Some(exchange))
        }
    };
    if bytes.len() > max_bytes {
        return Err(NetworkLoadError::TooLarge(max_bytes));
    }
    let no_store = has_no_store(&committed.headers);
    let mut session = NetworkSession::new(fetcher, document_url, origin, &policy, cancellation);
    session.isolation = isolation;
    session.no_store = no_store;
    let _ = session.save_cookies();
    session.document_rest = RefCell::new(rest.map(|exchange| DocumentRest {
        exchange,
        left: max_bytes - bytes.len(),
        max_bytes,
    }));
    Ok(NetworkDocument {
        session: Rc::new(session),
        bytes,
        transport_encoding,
        policy,
    })
}

// ---- Speculation-rules navigation prefetch (PERF-09, ADR 0118) ----------

/// Navigation prefetches kept at most, across all documents.
const MAX_NAVIGATION_PREFETCHES: usize = 4;

/// How long a prefetched navigation response may answer a navigation.
const PREFETCH_LIFETIME: Duration = Duration::from_secs(300);

/// Whether the window host turned navigation prefetch on.
static NAVIGATION_PREFETCH: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Turn speculation-rules navigation prefetch on for this process (the
/// window host, whose navigations can use it).
pub(crate) fn enable_navigation_prefetch() {
    NAVIGATION_PREFETCH.store(true, std::sync::atomic::Ordering::Relaxed);
}

fn navigation_prefetch() -> bool {
    NAVIGATION_PREFETCH.load(std::sync::atomic::Ordering::Relaxed) && speculative_loading()
}

/// A prefetched navigation response: everything its commit needs.
struct Prefetched {
    url_list: Vec<Url>,
    status: u16,
    origin: Origin,
    policy: PolicyContainer,
    mime: MimeType,
    kind: DocumentKind,
    encoding: Option<Encoding>,
    headers: rustic_net::Headers,
    bytes: Vec<u8>,
}

/// Where a prefetch stands.
enum PrefetchState {
    Pending,
    Ready(Box<Prefetched>),
    Failed,
}

/// One prefetch, keyed by its URL (without fragment).
struct PrefetchEntry {
    url: String,
    started: std::time::Instant,
    state: std::sync::Arc<(std::sync::Mutex<PrefetchState>, std::sync::Condvar)>,
}

/// The process's navigation prefetches, oldest first.
static PREFETCHES: std::sync::Mutex<Vec<PrefetchEntry>> = std::sync::Mutex::new(Vec::new());

/// The URLs an inline speculation-rule set asks to prefetch: `list` rules
/// of `prefetch` and `prerender` (prerendering is not implemented, so a
/// prerender rule is prefetched; TD-289), resolved against `base`. Rules
/// with `where` (document rules) or `requires` are skipped, as is
/// malformed JSON.
pub(crate) fn speculation_rule_urls(text: &str, base: &Url) -> Vec<Url> {
    use rustic_devtools::json::Value;
    let Ok(rules) = Value::parse(text) else {
        return Vec::new();
    };
    let mut urls: Vec<Url> = Vec::new();
    for action in ["prefetch", "prerender"] {
        let Some(list) = rules.get(action).and_then(Value::as_array) else {
            continue;
        };
        for rule in list {
            let source = rule.get("source").and_then(Value::as_str);
            if source.is_some_and(|source| source != "list")
                || rule.get("where").is_some()
                || rule.get("requires").is_some()
            {
                continue;
            }
            let Some(entries) = rule.get("urls").and_then(Value::as_array) else {
                continue;
            };
            for entry in entries {
                let Some(Ok(url)) = entry.as_str().map(|text| Url::parse(text, Some(base))) else {
                    continue;
                };
                if !urls.iter().any(|seen| seen.serialize() == url.serialize()) {
                    urls.push(url);
                }
            }
        }
    }
    urls
}

/// Prefetch the same-origin `http(s)` documents among `urls` that
/// `document` asked for, each on its own thread with `Sec-Purpose:
/// prefetch`; at most [`MAX_NAVIGATION_PREFETCHES`] are kept, oldest
/// evicted first.
fn start_navigation_prefetches(document: &Url, urls: Vec<Url>, max_bytes: usize) {
    let origin = document.origin();
    for url in urls {
        let key = url.serialize_without_fragment();
        if !matches!(url.scheme(), "http" | "https")
            || !url.origin().is_same_origin(&origin)
            || key == document.serialize_without_fragment()
        {
            continue;
        }
        let state = std::sync::Arc::new((
            std::sync::Mutex::new(PrefetchState::Pending),
            std::sync::Condvar::new(),
        ));
        {
            let Ok(mut entries) = PREFETCHES.lock() else {
                return;
            };
            entries.retain(|entry| entry.started.elapsed() < PREFETCH_LIFETIME);
            if entries.iter().any(|entry| entry.url == key) {
                continue;
            }
            if entries.len() >= MAX_NAVIGATION_PREFETCHES {
                entries.remove(0);
            }
            entries.push(PrefetchEntry {
                url: key,
                started: std::time::Instant::now(),
                state: std::sync::Arc::clone(&state),
            });
        }
        let finish = std::sync::Arc::clone(&state);
        let spawned = std::thread::Builder::new()
            .name("rustic-prefetch".into())
            .spawn(move || {
                let result = prefetch_navigation(url, max_bytes);
                let (lock, ready) = &*finish;
                if let Ok(mut slot) = lock.lock() {
                    *slot = match result {
                        Some(prefetched) => PrefetchState::Ready(Box::new(prefetched)),
                        None => PrefetchState::Failed,
                    };
                }
                ready.notify_all();
            });
        if spawned.is_err() {
            let (lock, ready) = &*state;
            if let Ok(mut slot) = lock.lock() {
                *slot = PrefetchState::Failed;
            }
            ready.notify_all();
        }
    }
}

/// Fetch `url` as a navigation would, with its own fetcher and the
/// profile's saved cookies; keep a same-origin, successful, storable HTML
/// response within `max_bytes`.
fn prefetch_navigation(url: Url, max_bytes: usize) -> Option<Prefetched> {
    let config = CONFIG.get()?;
    let mut fetcher = build_fetcher(config, max_bytes).ok()?;
    if let Ok(Some(saved)) = crate::storage::saved_cookies() {
        let _ = fetcher.cookies_mut().import_persistent(&saved, now());
    }
    let origin = url.origin();
    let outcome = Navigation::new(NavigationRequest::browser(url), NETWORK_TIMEOUT)
        .with_purpose("prefetch")
        .run(&mut fetcher)
        .ok()?;
    let NavigationOutcome::Commit(committed) = outcome else {
        return None;
    };
    let rustic_net::navigation::CommittedNavigation {
        url_list,
        status,
        origin: document_origin,
        policy,
        mime,
        kind,
        encoding,
        headers,
        body,
    } = *committed;
    let same_origin = url_list
        .last()
        .is_some_and(|last| last.origin().is_same_origin(&origin));
    if kind != DocumentKind::Html
        || !(200..300).contains(&status)
        || !same_origin
        || has_no_store(&headers)
    {
        return None;
    }
    let bytes = body.read_all(NETWORK_TIMEOUT).ok()?;
    if bytes.len() > max_bytes {
        return None;
    }
    Some(Prefetched {
        url_list,
        status,
        origin: document_origin,
        policy,
        mime,
        kind,
        encoding,
        headers,
        bytes,
    })
}

/// The prefetched response for a navigation to `url`, waiting for a
/// prefetch still in flight (at most [`NETWORK_TIMEOUT`]); each prefetch
/// answers one navigation.
fn take_prefetched(url: &Url) -> Option<Box<rustic_net::navigation::CommittedNavigation>> {
    if url.fragment().is_some() {
        return None;
    }
    let key = url.serialize();
    let state = {
        let mut entries = PREFETCHES.lock().ok()?;
        let at = entries
            .iter()
            .position(|entry| entry.url == key && entry.started.elapsed() < PREFETCH_LIFETIME)?;
        entries.remove(at).state
    };
    let (lock, ready) = &*state;
    let mut slot = lock.lock().ok()?;
    let deadline = std::time::Instant::now() + NETWORK_TIMEOUT;
    while matches!(*slot, PrefetchState::Pending) {
        let left = deadline.checked_duration_since(std::time::Instant::now())?;
        slot = ready.wait_timeout(slot, left).ok()?.0;
    }
    let PrefetchState::Ready(prefetched) = std::mem::replace(&mut *slot, PrefetchState::Failed)
    else {
        return None;
    };
    let Prefetched {
        url_list,
        status,
        origin,
        policy,
        mime,
        kind,
        encoding,
        headers,
        bytes,
    } = *prefetched;
    Some(Box::new(rustic_net::navigation::CommittedNavigation {
        url_list,
        status,
        origin,
        policy,
        mime,
        kind,
        encoding,
        headers,
        body: rustic_net::navigation::DocumentBody::Bytes(bytes),
    }))
}

/// Whether a response's `Cache-Control` has the `no-store` directive
/// (RFC 9111 §5.2.2.5), which keeps its document out of the back/forward
/// cache (ADR 0118).
pub(crate) fn has_no_store(headers: &rustic_net::Headers) -> bool {
    headers.get_all("cache-control").any(|value| {
        value.split(|&b| b == b',').any(|directive| {
            let name = directive.split(|&b| b == b'=').next().unwrap_or_default();
            name.trim_ascii().eq_ignore_ascii_case(b"no-store")
        })
    })
}

/// Names Windows reserves for devices, in any case and with any extension.
fn is_device_name(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit())
}

/// Save a download as ADR 0055 requires: a sanitized name, never over an
/// existing file (` (n)` before the extension instead), written to an
/// exclusive `.part` file within `max_bytes` and renamed when complete.
/// The file is never opened or executed.
pub(crate) fn save_download(
    download: rustic_net::navigation::Download,
    dir: &std::path::Path,
    max_bytes: usize,
) -> std::io::Result<std::path::PathBuf> {
    use std::io::Write as _;
    let mut name = download.sanitized_filename();
    if is_device_name(&name) {
        name.insert(0, '_');
    }
    let (stem, extension) = match name.rfind('.') {
        Some(dot) if dot > 0 => (name[..dot].to_owned(), name[dot..].to_owned()),
        _ => (name.clone(), String::new()),
    };
    let bytes = download
        .body
        .read_all(NETWORK_TIMEOUT)
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    if bytes.len() > max_bytes {
        return Err(std::io::Error::other(format!(
            "larger than {max_bytes} bytes"
        )));
    }
    for attempt in 0..100u32 {
        let candidate = if attempt == 0 {
            name.clone()
        } else {
            format!("{stem} ({attempt}){extension}")
        };
        let target = dir.join(&candidate);
        let part = dir.join(format!("{candidate}.part"));
        if target.exists() {
            continue;
        }
        let mut file = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&part)
        {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        };
        let written = file.write_all(&bytes).and_then(|()| file.sync_all());
        drop(file);
        if let Err(error) = written {
            let _ = std::fs::remove_file(&part);
            return Err(error);
        }
        if target.exists() {
            let _ = std::fs::remove_file(&part);
            continue;
        }
        std::fs::rename(&part, &target)?;
        return Ok(target);
    }
    Err(std::io::Error::other(
        "no free file name after 100 attempts",
    ))
}

/// Process-wide partitioned HTTP and CORS-preflight cache for non-private
/// browsing profiles (64 MiB total, 1024 entries, 8 MiB per entry).
static SHARED_CACHES: OnceLock<rustic_net::SharedCaches> = OnceLock::new();

fn shared_caches() -> &'static rustic_net::SharedCaches {
    SHARED_CACHES.get_or_init(|| {
        rustic_net::SharedCaches::new(rustic_net::CacheLimits {
            max_entries: 1024,
            max_total_bytes: 64 * 1024 * 1024,
            max_entry_bytes: 8 * 1024 * 1024,
        })
    })
}

fn build_fetcher(config: &NetworkConfig, max_bytes: usize) -> Result<Fetcher, NetworkLoadError> {
    let access = effective_policy(config);
    build_fetcher_with_policy(&access, config, max_bytes)
}

fn build_fetcher_with_policy(
    access: &DefaultWebAccessPolicy,
    config: &NetworkConfig,
    max_bytes: usize,
) -> Result<Fetcher, NetworkLoadError> {
    if access.is_offline() {
        return Err(NetworkLoadError::Offline);
    }
    let policy = access.to_network_policy()?;
    let transport_max = if max_bytes >= crate::loader::DEFAULT_MAX_FILE_BYTES {
        max_bytes.max(32 * 1024 * 1024)
    } else {
        max_bytes
    };
    let limits = TransportLimits {
        max_body_bytes: u64::try_from(transport_max).unwrap_or(u64::MAX),
        ..TransportLimits::default()
    };
    let jar = CookieJar::new(PublicSuffixList::bundled(), CookieLimits::default());
    let shared = (!crate::storage::is_private()).then(shared_caches);
    if !access.in_process_transport && !crate::broker::single_process() {
        // Split run: exchanges (sockets, TLS, HTTP parsing) run in the
        // network process; this process keeps the decisions (ISO-07).
        let transport = crate::netproc::transport(policy, limits, config.ca_pem.as_deref())
            .map_err(NetworkLoadError::Tls)?;
        let mut fetcher = Fetcher::new(transport, jar, NETWORK_TIMEOUT);
        if let Some(caches) = shared {
            fetcher = fetcher.with_shared_caches(caches);
        }
        install_blocker(access, config, &mut fetcher);
        return Ok(fetcher);
    }
    let transport =
        Transport::new(policy, limits).map_err(|e| NetworkLoadError::Tls(e.to_string()))?;
    let tls = match &config.ca_pem {
        Some(pem) => TlsConfig::with_roots_pem(pem),
        None => TlsConfig::platform(),
    }
    .map_err(|e| NetworkLoadError::Tls(e.to_string()))?;
    let mut fetcher = Fetcher::new(transport.with_tls(tls), jar, NETWORK_TIMEOUT);
    if let Some(caches) = shared {
        fetcher = fetcher.with_shared_caches(caches);
    }
    install_blocker(access, config, &mut fetcher);
    Ok(fetcher)
}

/// Every hop of every fetch passes per-site network controls, Rustic Block
/// (Shields), and the installed extensions' request hooks: any cancel wins
/// (`InterceptorChain`).
fn install_blocker(access: &DefaultWebAccessPolicy, config: &NetworkConfig, fetcher: &mut Fetcher) {
    use rustic_net::intercept::{InterceptorChain, RequestInterceptor};
    let mut members: Vec<std::sync::Arc<dyn RequestInterceptor>> = Vec::new();
    let has_site_blocks = !access.blocked_hosts.is_empty()
        || SITE_BLOCKLIST.lock().is_ok_and(|list| !list.is_empty());
    if has_site_blocks {
        members.push(std::sync::Arc::new(SiteAccessInterceptor {
            blocked_hosts: access.blocked_hosts.clone(),
        }));
    }
    if let Some(blocker) = &access.blocker {
        members.push(blocker.clone());
    } else if let Some(blocker) = &config.blocker {
        members.push(blocker.clone());
    }
    if let Some(extensions) = &config.extensions {
        members.push(extensions.clone());
    }
    let interceptor: Option<std::sync::Arc<dyn RequestInterceptor>> = match members.len() {
        0 => None,
        1 => members.pop(),
        _ => Some(std::sync::Arc::new(InterceptorChain::new(members))),
    };
    if interceptor.is_some() {
        fetcher.set_interceptor(interceptor);
    }
}

impl NetworkSession {
    /// Navigate and open a [`NetworkDocument`] for an interactive browser
    /// window using `policy` (`web.network_default`), without requiring
    /// `--allow-origin` command-line flags.
    pub fn for_browser_window(
        url: &str,
        policy: &DefaultWebAccessPolicy,
        max_bytes: usize,
        cancellation: CancellationToken,
    ) -> Result<NetworkDocument, NetworkLoadError> {
        policy.navigate(url, max_bytes, cancellation)
    }

    fn new(
        fetcher: Fetcher,
        document_url: Url,
        origin: Origin,
        policy: &PolicyContainer,
        cancellation: CancellationToken,
    ) -> Self {
        let secure = mixed_content::is_secure_context(&origin, None);
        Self {
            fetcher: Rc::new(RefCell::new(fetcher)),
            live_fetch_bodies: Rc::new(Cell::new(0)),
            document_url,
            origin,
            csp: CspList::from_container(policy),
            secure,
            referrer_policy: policy.referrer_policy,
            cancellation,
            charsets: RefCell::new(HashMap::new()),
            isolation: rustic_net::isolation::IsolationPolicy::default(),
            frame: None,
            inflight: RefCell::default(),
            async_script_fetches: RefCell::default(),
            document_rest: RefCell::new(None),
            no_store: false,
            rules: RefCell::new(None),
        }
    }

    /// Give the speculation-rules scanner the document's next `bytes`
    /// (`None` at the end) and start the navigation prefetches the rule
    /// sets it finished ask for (ADR 0118).
    fn scan_speculation_rules(&self, bytes: Option<&[u8]>) {
        let (urls, max_bytes) = {
            let Ok(mut slot) = self.rules.try_borrow_mut() else {
                return;
            };
            let Some(scan) = slot.as_mut() else {
                return;
            };
            match bytes {
                Some(bytes) => scan.scanner.write(bytes),
                None => scan.scanner.end(),
            }
            // Only the rule sets matter here; the renderer's own scanner
            // preloads subresources.
            drop(scan.scanner.scan());
            let urls: Vec<Url> = scan
                .scanner
                .take_speculation_rules()
                .iter()
                .flat_map(|text| speculation_rule_urls(text, &self.document_url))
                .collect();
            (urls, scan.max_bytes)
        };
        if !urls.is_empty() {
            start_navigation_prefetches(&self.document_url, urls, max_bytes);
        }
    }

    /// Whether the document was served with `Cache-Control: no-store`.
    pub(crate) fn no_store(&self) -> bool {
        self.no_store
    }

    /// The document's origin.
    pub(crate) fn origin(&self) -> &Origin {
        &self.origin
    }

    /// The document's COOP, COEP and origin-keying.
    pub(crate) fn isolation(&self) -> rustic_net::isolation::IsolationPolicy {
        self.isolation
    }

    /// Navigate a popup this document opened to `url`: a top-level
    /// navigation it initiated with user activation, sharing the cookie
    /// jar and cache, without a referrer for `noreferrer`.
    pub(crate) fn open_popup(
        &self,
        url: &Url,
        noreferrer: bool,
        max_bytes: usize,
    ) -> Result<NetworkDocument, NetworkLoadError> {
        if !matches!(url.scheme(), "http" | "https") {
            return Err(NetworkLoadError::Navigation(
                NavigationError::UnsupportedScheme,
            ));
        }
        let request = NavigationRequest {
            initiator: Some(rustic_net::navigation::Initiator {
                origin: self.origin.clone(),
                url: self.document_url.clone(),
                policy: PolicyContainer {
                    referrer_policy: if noreferrer {
                        ReferrerPolicy::NoReferrer
                    } else {
                        self.referrer_policy
                    },
                    ..PolicyContainer::default()
                },
            }),
            user_activation: true,
            ..NavigationRequest::browser(url.clone())
        };
        let outcome = {
            let mut fetcher = self
                .fetcher
                .try_borrow_mut()
                .map_err(|_| NetworkLoadError::NoContent)?;
            Navigation::new(request, NETWORK_TIMEOUT)
                .run(&mut fetcher)
                .map_err(NetworkLoadError::Navigation)?
        };
        let committed = match outcome {
            NavigationOutcome::Commit(committed) => committed,
            NavigationOutcome::Download(download) => {
                return Err(NetworkLoadError::Download(download.sanitized_filename()));
            }
            NavigationOutcome::NoContent => return Err(NetworkLoadError::NoContent),
        };
        if committed.kind != DocumentKind::Html {
            return Err(NetworkLoadError::NotHtml(committed.mime.essence()));
        }
        let document_url = committed.url().clone();
        let origin = committed.origin.clone();
        let isolation = rustic_net::isolation::IsolationPolicy::from_headers(
            &committed.headers,
            mixed_content::is_secure_context(&origin, None),
        );
        let transport_encoding = committed.encoding;
        let policy = committed.policy.clone();
        let bytes = committed
            .body
            .read_all(NETWORK_TIMEOUT)
            .map_err(NetworkLoadError::Body)?;
        if bytes.len() > max_bytes {
            return Err(NetworkLoadError::TooLarge(max_bytes));
        }
        let secure = mixed_content::is_secure_context(&origin, None);
        let session = Self {
            fetcher: Rc::clone(&self.fetcher),
            live_fetch_bodies: Rc::clone(&self.live_fetch_bodies),
            document_url,
            csp: CspList::from_container(&policy),
            secure,
            referrer_policy: policy.referrer_policy,
            cancellation: self.cancellation.clone(),
            charsets: RefCell::new(HashMap::new()),
            isolation,
            frame: None,
            inflight: RefCell::default(),
            async_script_fetches: RefCell::default(),
            document_rest: RefCell::new(None),
            no_store: false,
            rules: RefCell::new(None),
            origin,
        };
        Ok(NetworkDocument {
            session: Rc::new(session),
            bytes,
            transport_encoding,
            policy,
        })
    }

    /// The top-level site and whether the ancestors so far are all
    /// same-site with it, for a frame of this document.
    pub(crate) fn frame_context(&self) -> (Site, bool) {
        match &self.frame {
            Some((site, for_cookies)) => (site.clone(), !for_cookies.is_opaque()),
            None => (PublicSuffixList::bundled().site(&self.origin), true),
        }
    }

    /// Navigate an `iframe` of this document to `url` (ADR 0062): the
    /// document's CSP `frame-src` and mixed-content rules on every hop, the
    /// response's `frame-ancestors` or `X-Frame-Options`, and the
    /// document's COEP. The frame's own session shares this one's cookie
    /// jar and cache, as a third party when `container` says so.
    pub(crate) fn open_frame(
        &self,
        url: &Url,
        container: rustic_net::navigation::FrameContainer,
        max_bytes: usize,
    ) -> Result<NetworkDocument, NetworkLoadError> {
        let allowed = |hop: &Url, redirects: usize| {
            if hop.scheme() != "data"
                && mixed_content::check(hop, Destination::Iframe, self.secure)
                    == MixedContent::Blocked
            {
                eprintln!("rustic: mixed content: blocked insecure iframe navigation");
                return false;
            }
            let verdict =
                self.csp
                    .check_request(hop, FetchDirective::Frame, &self.origin, redirects);
            report(&verdict);
            verdict.allowed()
        };
        if !allowed(url, 0) {
            return Err(NetworkLoadError::Navigation(NavigationError::FrameRefused));
        }
        let target = match mixed_content::check(url, Destination::Iframe, self.secure) {
            MixedContent::Upgrade(upgraded) => upgraded,
            _ => url.clone(),
        };
        let top_level_site = container.top_level_site.clone();
        let for_cookies = if container.same_site_ancestors {
            container
                .ancestors
                .last()
                .cloned()
                .unwrap_or_else(Origin::opaque)
        } else {
            Origin::opaque()
        };
        let request = NavigationRequest {
            initiator: Some(rustic_net::navigation::Initiator {
                origin: self.origin.clone(),
                url: self.document_url.clone(),
                policy: PolicyContainer {
                    referrer_policy: self.referrer_policy,
                    ..PolicyContainer::default()
                },
            }),
            user_activation: false,
            container: Some(container),
            ..NavigationRequest::browser(target)
        };
        let mut navigation = Navigation::new(request, NETWORK_TIMEOUT);
        let mut redirects = 0;
        let outcome = loop {
            let mut fetcher = self
                .fetcher
                .try_borrow_mut()
                .map_err(|_| NetworkLoadError::NoContent)?;
            match navigation
                .step(&mut fetcher)
                .map_err(NetworkLoadError::Navigation)?
            {
                rustic_net::navigation::NavigationStep::Redirected(next) => {
                    redirects += 1;
                    drop(fetcher);
                    if !allowed(&next, redirects) {
                        navigation.cancel();
                        return Err(NetworkLoadError::Navigation(NavigationError::FrameRefused));
                    }
                }
                rustic_net::navigation::NavigationStep::Finished(outcome) => break outcome,
            }
        };
        let committed = match outcome {
            NavigationOutcome::Commit(committed) => committed,
            NavigationOutcome::Download(download) => {
                return Err(NetworkLoadError::Download(download.sanitized_filename()));
            }
            NavigationOutcome::NoContent => return Err(NetworkLoadError::NoContent),
        };
        if committed.kind != DocumentKind::Html {
            return Err(NetworkLoadError::NotHtml(committed.mime.essence()));
        }
        let document_url = committed.url().clone();
        let origin = committed.origin.clone();
        let isolation = rustic_net::isolation::IsolationPolicy::from_headers(
            &committed.headers,
            mixed_content::is_secure_context(&origin, None),
        );
        // HTML "check a navigation response's adherence to its embedder
        // policy": a require-corp embedder takes only frames that set a
        // COEP, and cross-origin ones that also send CORP.
        if self.isolation.embedder == rustic_net::isolation::EmbedderPolicy::RequireCorp
            && (isolation.embedder == rustic_net::isolation::EmbedderPolicy::UnsafeNone
                || !rustic_net::isolation::embedder_allows(
                    self.isolation.embedder,
                    &self.origin,
                    &document_url,
                    &committed.headers,
                ))
        {
            eprintln!(
                "rustic: Cross-Origin-Embedder-Policy: blocked a frame without a compatible \
                 embedder policy"
            );
            return Err(NetworkLoadError::Navigation(NavigationError::FrameRefused));
        }
        let transport_encoding = committed.encoding;
        let policy = committed.policy.clone();
        let bytes = committed
            .body
            .read_all(NETWORK_TIMEOUT)
            .map_err(NetworkLoadError::Body)?;
        if bytes.len() > max_bytes {
            return Err(NetworkLoadError::TooLarge(max_bytes));
        }
        let secure = mixed_content::is_secure_context(&origin, None);
        let session = Self {
            fetcher: Rc::clone(&self.fetcher),
            live_fetch_bodies: Rc::clone(&self.live_fetch_bodies),
            document_url,
            csp: CspList::from_container(&policy),
            secure,
            referrer_policy: policy.referrer_policy,
            cancellation: self.cancellation.clone(),
            charsets: RefCell::new(HashMap::new()),
            isolation,
            frame: Some((top_level_site, for_cookies)),
            inflight: RefCell::default(),
            async_script_fetches: RefCell::default(),
            document_rest: RefCell::new(None),
            no_store: false,
            rules: RefCell::new(None),
            origin,
        };
        Ok(NetworkDocument {
            session: Rc::new(session),
            bytes,
            transport_encoding,
            policy,
        })
    }

    /// Purge due bounce-tracker origins and save persistent cookies and the
    /// `Alt-Svc` cache in the profile.
    pub(crate) fn save_cookies(&self) -> Result<(), rustic_storage::ProfileError> {
        let now_unix = now();
        let now_instant = std::time::Instant::now();
        let (cookie_bytes, alt_svc_bytes) = {
            let mut fetcher = self.fetcher.borrow_mut();
            let _ = fetcher.purge_due_bounce_trackers(now_instant);
            let cookies = fetcher.cookies().export_persistent(now_unix);
            let alt_svc =
                fetcher.export_alt_svc_snapshot(now_instant, u64::try_from(now_unix).unwrap_or(0));
            (cookies, alt_svc)
        };
        crate::storage::save_alt_svc(alt_svc_bytes)?;
        crate::storage::save_cookies(cookie_bytes)
    }

    /// Fetch one subresource of the document, at most `max_bytes`. A
    /// resource [`Session::prefetch`] already started is taken from the
    /// fetches in flight; anything else is fetched now.
    fn fetch_resource(
        &self,
        url: &Url,
        kind: &ResourceKind,
        max_bytes: usize,
    ) -> Result<Vec<u8>, FetchError> {
        if self.cancellation.check().is_err() {
            return Err(FetchError::Cancelled);
        }
        if !matches!(url.scheme(), "http" | "https") {
            return Err(FetchError::Blocked);
        }
        let key = resource_key(url, kind);
        let (started, queued) = {
            let mut inflight = self.inflight.borrow_mut();
            let started = inflight.ids.remove(&key);
            // A preload still waiting for its turn is needed now: it
            // starts at once, as the page's own request.
            let queued = match started {
                Some(_) => None,
                None => inflight.queue.remove(|queued| queued.key == key),
            };
            if queued.is_some() {
                inflight.queue_keys.remove(&key);
            }
            if started.is_some() {
                inflight.stats.used += 1;
            }
            (started, queued)
        };
        let priority = queued.map_or_else(|| default_priority(kind), |(priority, _)| priority);
        let (result, recheck) = match started {
            Some(started) => {
                // A preload checked with another nonce or parser state
                // than the page's request is checked again with the
                // page's own (CSP's nonce and `strict-dynamic` rules).
                let recheck = !same_script_policy(&started.kind, kind);
                match self.wait_for(started.id)? {
                    // A network process that died took every exchange
                    // in flight with it, preloads the page had not asked
                    // for yet included: the page's request is made again
                    // on the fresh process, as it would have been without
                    // the preload.
                    Err(NetworkError::Transport(rustic_net::TransportError::NetworkProcess)) => {
                        let (mut request, mut allow) = self.resource_request(url, kind, true)?;
                        maybe_set_priority_header(&mut request, started.priority);
                        let mut fetcher = self
                            .fetcher
                            .try_borrow_mut()
                            .map_err(|_| FetchError::Failed)?;
                        (fetcher.fetch_checked(request, &mut *allow), false)
                    }
                    Err(NetworkError::BlockedByClientPolicy | NetworkError::BlockedByClient) => {
                        let (mut request, mut allow) = self.resource_request(url, kind, true)?;
                        if speculative_loading() {
                            maybe_set_priority_header(&mut request, started.priority);
                        }
                        let mut fetcher = self
                            .fetcher
                            .try_borrow_mut()
                            .map_err(|_| FetchError::Failed)?;
                        (fetcher.fetch_checked(request, &mut *allow), false)
                    }
                    result => (result, recheck),
                }
            }
            None => {
                let (mut request, mut allow) = self.resource_request(url, kind, true)?;
                if speculative_loading() {
                    maybe_set_priority_header(&mut request, priority);
                }
                let mut fetcher = self
                    .fetcher
                    .try_borrow_mut()
                    .map_err(|_| FetchError::Failed)?;
                (fetcher.fetch_checked(request, &mut *allow), false)
            }
        };
        self.pump();
        self.finish_resource(url, kind, max_bytes, result, recheck)
    }

    /// The next piece of the navigated document's body (see
    /// [`Session::next_document_chunk`]), waiting at most
    /// [`NETWORK_TIMEOUT`] and checking for cancellation as it waits;
    /// without `wait`, an empty piece when none has arrived yet.
    pub(crate) fn read_document_chunk(
        &self,
        wait: bool,
    ) -> Result<Option<Vec<u8>>, NetworkLoadError> {
        let mut slot = self.document_rest.borrow_mut();
        let Some(rest) = slot.as_mut() else {
            return Ok(None);
        };
        if !wait {
            if self.cancellation.check().is_err() {
                *slot = None;
                return Err(NetworkLoadError::BodyFailed("cancelled".to_owned()));
            }
            match rest.exchange.next_event(Some(Duration::ZERO)) {
                None => return Ok(Some(Vec::new())),
                Some(event) => {
                    drop(slot);
                    return self.document_event(event);
                }
            }
        }
        let deadline = std::time::Instant::now() + NETWORK_TIMEOUT;
        let event = loop {
            if self.cancellation.check().is_err() {
                *slot = None;
                return Err(NetworkLoadError::BodyFailed("cancelled".to_owned()));
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                *slot = None;
                return Err(NetworkLoadError::Body(NetworkError::BodyTimeout));
            }
            let wait = (deadline - now).min(Duration::from_millis(100));
            if let Some(event) = rest.exchange.next_event(Some(wait)) {
                break event;
            }
        };
        drop(slot);
        self.document_event(event)
    }

    /// What a document body event means for the parser.
    fn document_event(
        &self,
        event: rustic_net::NetEvent,
    ) -> Result<Option<Vec<u8>>, NetworkLoadError> {
        let mut slot = self.document_rest.borrow_mut();
        let Some(rest) = slot.as_mut() else {
            return Ok(None);
        };
        match event {
            rustic_net::NetEvent::Body(bytes) => {
                if bytes.len() > rest.left {
                    let max_bytes = rest.max_bytes;
                    *slot = None;
                    return Err(NetworkLoadError::TooLarge(max_bytes));
                }
                rest.left -= bytes.len();
                drop(slot);
                self.scan_speculation_rules(Some(&bytes));
                Ok(Some(bytes))
            }
            rustic_net::NetEvent::Finished => {
                *slot = None;
                drop(slot);
                self.scan_speculation_rules(None);
                Ok(None)
            }
            rustic_net::NetEvent::Failed(error) => {
                *slot = None;
                Err(NetworkLoadError::Body(NetworkError::Transport(error)))
            }
            rustic_net::NetEvent::Response(_) => {
                *slot = None;
                Err(NetworkLoadError::BodyFailed(
                    "a second response head".to_owned(),
                ))
            }
        }
    }

    /// Queue `requests` to start side by side (TD-165), most urgent
    /// first under the scheduler's limits (ADR 0118), for
    /// [`Self::fetch_resource`] to collect later.
    fn prefetch_resources(&self, requests: &[Preload]) {
        {
            let mut inflight = self.inflight.borrow_mut();
            for (url, kind, priority) in requests {
                if !matches!(url.scheme(), "http" | "https") {
                    continue;
                }
                let key = resource_key(url, kind);
                if inflight.ids.contains_key(&key)
                    || inflight.queue_keys.contains(&key)
                    || inflight.ids.len() + inflight.queue.len() >= MAX_PREFETCHES
                {
                    continue;
                }
                // Without speculation every request has the same turn.
                let priority = if speculative_loading() {
                    *priority
                } else {
                    HttpPriority::default()
                };
                let queued = Queued {
                    key: key.clone(),
                    url: url.clone(),
                    kind: kind.clone(),
                };
                if inflight.queue.push(priority, queued).is_ok() {
                    inflight.queue_keys.insert(key);
                }
            }
        }
        self.pump();
    }

    /// Start the queued requests the scheduler lets start now, given the
    /// ones in flight. A request refused before sending (CSP, mixed
    /// content, Rustic Block, an extension) is not sent and not reported
    /// here: the page's own request is refused again, and reported, if
    /// the page asks for it.
    fn pump(&self) {
        let Ok(mut fetcher) = self.fetcher.try_borrow_mut() else {
            return;
        };
        let Ok(mut inflight) = self.inflight.try_borrow_mut() else {
            return;
        };
        let in_flight: Vec<HttpPriority> = inflight
            .ids
            .values()
            .filter(|started| !inflight.done.contains_key(&started.id))
            .map(|started| started.priority)
            .collect();
        let startable = if speculative_loading() {
            inflight.queue.take_startable(&in_flight)
        } else {
            // The baseline starts everything at once, as before.
            let mut all = Vec::new();
            while let Some(next) = inflight.queue.remove(|_| true) {
                all.push(next);
            }
            all
        };
        for (priority, queued) in startable {
            inflight.queue_keys.remove(&queued.key);
            let Ok((mut request, allow)) = self.resource_request(&queued.url, &queued.kind, false)
            else {
                inflight.stats.refused += 1;
                continue;
            };
            if speculative_loading() {
                maybe_set_priority_header(&mut request, priority);
            }
            match inflight.controller.start(&mut fetcher, request, allow) {
                Ok(id) => {
                    inflight.stats.started += 1;
                    inflight.ids.insert(
                        queued.key,
                        Started {
                            id,
                            kind: queued.kind,
                            priority,
                        },
                    );
                }
                Err(_) => inflight.stats.refused += 1,
            }
        }
    }

    /// How many preloads this session started, the page used and the
    /// policy refused, for `--loading-stats` and tests.
    pub(crate) fn loading_report(&self) -> String {
        let inflight = self.inflight.borrow();
        let stats = inflight.stats;
        format!(
            "started={} used={} refused={} unused={}",
            stats.started,
            stats.used,
            stats.refused,
            inflight.ids.len() + inflight.queue.len()
        )
    }

    /// Advance the fetches in flight until `id` finishes, keeping the
    /// others' results.
    fn wait_for(&self, id: u64) -> Result<Result<FetchResponse, NetworkError>, FetchError> {
        loop {
            if let Some(result) = self.inflight.borrow_mut().done.remove(&id) {
                return Ok(result);
            }
            if self.cancellation.check().is_err() {
                self.inflight.borrow_mut().controller.cancel(id);
                return Err(FetchError::Cancelled);
            }
            let mut fetcher = self
                .fetcher
                .try_borrow_mut()
                .map_err(|_| FetchError::Failed)?;
            let mut inflight = self.inflight.borrow_mut();
            if inflight.controller.is_empty() {
                return Err(FetchError::Failed);
            }
            let until = std::time::Instant::now() + Duration::from_millis(100);
            let finished = inflight.controller.wait(&mut fetcher, Some(until));
            let any = !finished.is_empty();
            inflight.done.extend(finished);
            drop(inflight);
            drop(fetcher);
            // A finished fetch frees a slot for a waiting one.
            if any {
                self.pump();
            }
        }
    }

    /// Fetch a worker, service-worker, media, or ping/beacon request through
    /// the broker fetcher with mixed-content, CSP, and content-filter checks
    /// (TD-236).
    #[allow(
        dead_code,
        reason = "broker fetch hook for worker, media, and ping destinations"
    )]
    pub fn fetch_destination(
        &self,
        url: &Url,
        destination: Destination,
        method: &str,
        body: Vec<u8>,
        max_bytes: usize,
    ) -> Result<Vec<u8>, FetchError> {
        let directive = match destination {
            Destination::Audio | Destination::Video | Destination::Track => FetchDirective::Media,
            Destination::Worker | Destination::SharedWorker | Destination::ServiceWorker => {
                FetchDirective::Worker
            }
            Destination::Ping | Destination::Empty | Destination::WebSocket => {
                FetchDirective::Connect
            }
            Destination::Style => FetchDirective::StyleElement,
            Destination::Image => FetchDirective::Image,
            Destination::Font => FetchDirective::Font,
            Destination::Script => FetchDirective::ScriptElement,
            Destination::Document | Destination::Iframe => FetchDirective::Frame,
        };
        let target = match mixed_content::check(url, destination, self.secure) {
            MixedContent::Allowed => url.clone(),
            MixedContent::Upgrade(upgraded) => upgraded,
            MixedContent::Blocked => return Err(FetchError::Blocked),
        };
        let mode = match destination {
            Destination::Worker | Destination::SharedWorker | Destination::ServiceWorker => {
                RequestMode::SameOrigin
            }
            Destination::Ping | Destination::Audio | Destination::Video | Destination::Track => {
                RequestMode::NoCors
            }
            _ => RequestMode::Cors,
        };
        let request = FetchRequest {
            method: method.to_owned(),
            body,
            mode,
            credentials: CredentialsMode::SameOrigin,
            destination,
            referrer: Some(self.document_url.clone()),
            referrer_policy: self.referrer_policy,
            top_level_site: self.frame.as_ref().map(|(site, _)| site.clone()),
            site_for_cookies: self.frame.as_ref().map_or_else(
                || Some(self.origin.clone()),
                |(_, for_cookies)| Some(for_cookies.clone()),
            ),
            ..FetchRequest::new(target, self.origin.clone())
        };
        let secure = self.secure;
        let csp = self.csp.clone();
        let origin = self.origin.clone();
        let mut fetcher = self
            .fetcher
            .try_borrow_mut()
            .map_err(|_| FetchError::Failed)?;
        let response = fetcher
            .fetch_checked(request, &mut |hop, redirects| {
                if mixed_content::check(hop, destination, secure) == MixedContent::Blocked {
                    return false;
                }
                let verdict = csp.check_request(hop, directive, &origin, redirects);
                report(&verdict);
                verdict.allowed()
            })
            .map_err(|error| match error {
                NetworkError::BlockedByClientPolicy
                | NetworkError::BlockedByClient
                | NetworkError::BlockedByResourcePolicy
                | NetworkError::Cors(_)
                | NetworkError::Preflight(_)
                | NetworkError::Transport(rustic_net::TransportError::Blocked) => {
                    FetchError::Blocked
                }
                _ => FetchError::Failed,
            })?;
        let internal = response.into_internal();
        let body = rustic_net::fetch::read_all(&internal.exchange, NETWORK_TIMEOUT)
            .map_err(|_| FetchError::Failed)?;
        if body.len() > max_bytes {
            return Err(FetchError::TooLarge);
        }
        Ok(body)
    }

    /// The Fetch request for a subresource, and the client policy (mixed
    /// content and CSP) asked before each of its hops.
    fn resource_request(
        &self,
        url: &Url,
        kind: &ResourceKind,
        report_violations: bool,
    ) -> Result<(FetchRequest, Box<HopPolicy>), FetchError> {
        let (destination, directive) = match kind {
            ResourceKind::Stylesheet { .. } => (Destination::Style, FetchDirective::StyleElement),
            ResourceKind::Image => (Destination::Image, FetchDirective::Image),
            ResourceKind::Font => (Destination::Font, FetchDirective::Font),
            ResourceKind::Script { .. } => (Destination::Script, FetchDirective::ScriptElement),
        };
        let (nonce, parser_inserted) = match kind {
            ResourceKind::Script {
                nonce,
                parser_inserted,
                ..
            } => (nonce.as_deref(), *parser_inserted),
            _ => (None, true),
        };
        let target = match mixed_content::check(url, destination, self.secure) {
            MixedContent::Allowed => url.clone(),
            MixedContent::Upgrade(upgraded) => upgraded,
            MixedContent::Blocked => {
                if report_violations {
                    eprintln!(
                        "rustic: mixed content: blocked insecure {} request",
                        destination.as_str()
                    );
                }
                return Err(FetchError::Blocked);
            }
        };
        // HTML: classic elements without `crossorigin` are no-cors with
        // credentials; module scripts are CORS, same-origin credentials.
        let module = matches!(
            kind,
            ResourceKind::Script { module: true, .. } | ResourceKind::Font
        );
        let request = FetchRequest {
            mode: if module {
                RequestMode::Cors
            } else {
                RequestMode::NoCors
            },
            credentials: if module {
                CredentialsMode::SameOrigin
            } else if self.isolation.embedder
                == rustic_net::isolation::EmbedderPolicy::Credentialless
                && !target.origin().is_same_origin(&self.origin)
            {
                // COEP credentialless: cross-origin no-cors requests omit
                // credentials.
                CredentialsMode::Omit
            } else {
                CredentialsMode::Include
            },
            destination,
            referrer: Some(self.document_url.clone()),
            referrer_policy: self.referrer_policy,
            top_level_site: self.frame.as_ref().map(|(site, _)| site.clone()),
            site_for_cookies: self.frame.as_ref().map_or_else(
                || Some(self.origin.clone()),
                |(_, for_cookies)| Some(for_cookies.clone()),
            ),
            ..FetchRequest::new(target, self.origin.clone())
        };
        let secure = self.secure;
        let csp = self.csp.clone();
        let origin = self.origin.clone();
        let nonce = nonce.map(str::to_owned);
        let allow = Box::new(move |hop: &Url, redirects: usize| {
            if mixed_content::check(hop, destination, secure) == MixedContent::Blocked {
                return false;
            }
            let verdict = csp.check_request_with_nonce(
                hop,
                directive,
                &origin,
                redirects,
                nonce.as_deref(),
                parser_inserted,
            );
            if report_violations {
                report(&verdict);
            }
            verdict.allowed()
        });
        Ok((request, allow))
    }

    /// The checks on a subresource's response, and its body.
    fn finish_resource(
        &self,
        url: &Url,
        kind: &ResourceKind,
        max_bytes: usize,
        result: Result<FetchResponse, NetworkError>,
        recheck: bool,
    ) -> Result<Vec<u8>, FetchError> {
        let destination = match kind {
            ResourceKind::Stylesheet { .. } => Destination::Style,
            ResourceKind::Image => Destination::Image,
            ResourceKind::Font => Destination::Font,
            ResourceKind::Script { .. } => Destination::Script,
        };
        // CORS-mode requests: no opaque bodies, so no ORB or CORP checks.
        let module = matches!(
            kind,
            ResourceKind::Script { module: true, .. } | ResourceKind::Font
        );
        let response = result.map_err(|error| match error {
            NetworkError::BlockedByClientPolicy
            | NetworkError::BlockedByClient
            | NetworkError::BlockedByResourcePolicy
            | NetworkError::Cors(_)
            | NetworkError::Preflight(_)
            | NetworkError::Transport(rustic_net::TransportError::Blocked) => FetchError::Blocked,
            _ => FetchError::Failed,
        })?;
        // Opaque responses (status 0) carry a body the renderer may use
        // (images, classic scripts and stylesheets loaded no-cors).
        let same_origin = matches!(
            response.response_type(),
            rustic_net::fetch::ResponseType::Basic | rustic_net::fetch::ResponseType::Cors
        );
        let internal = response.into_internal();
        if recheck {
            if let ResourceKind::Script {
                nonce,
                parser_inserted,
                ..
            } = kind
            {
                for (redirects, hop) in internal.url_list.iter().enumerate() {
                    let verdict = self.csp.check_request_with_nonce(
                        hop,
                        FetchDirective::ScriptElement,
                        &self.origin,
                        redirects,
                        nonce.as_deref(),
                        *parser_inserted,
                    );
                    report(&verdict);
                    if !verdict.allowed() {
                        return Err(FetchError::Blocked);
                    }
                }
            }
        }
        let status = internal.head.status();
        if status == 404 || status == 410 {
            return Err(FetchError::NotFound);
        }
        if !(200..=299).contains(&status) {
            return Err(FetchError::Failed);
        }
        let headers = internal.head.headers();
        let mime = extract_mime_type(headers);
        let nosniff = headers.get("x-content-type-options").is_some_and(|value| {
            value
                .split(|&byte| byte == b',')
                .next()
                .is_some_and(|first| first.trim_ascii().eq_ignore_ascii_case(b"nosniff"))
        });
        check_mime(kind, mime.as_ref(), nosniff, same_origin)?;
        let final_url = internal
            .url_list
            .last()
            .cloned()
            .unwrap_or_else(|| url.clone());
        if !module
            && !rustic_net::isolation::embedder_allows(
                self.isolation.embedder,
                &self.origin,
                &final_url,
                headers,
            )
        {
            eprintln!("rustic: COEP require-corp: blocked a cross-origin resource without CORP");
            return Err(FetchError::Blocked);
        }
        let bytes = rustic_net::fetch::read_all(&internal.exchange, NETWORK_TIMEOUT)
            .map_err(|_| FetchError::Failed)?;
        if bytes.len() > max_bytes {
            return Err(FetchError::TooLarge);
        }
        // Opaque Response Blocking: another site's documents and data never
        // reach the renderer through a no-cors request.
        if !module
            && rustic_net::isolation::opaque_response_blocked(
                &self.origin,
                &final_url,
                destination,
                headers,
                &bytes,
            )
        {
            eprintln!(
                "rustic: ORB: blocked a cross-origin response that is not a {}",
                destination.as_str()
            );
            return Err(FetchError::Blocked);
        }
        if matches!(
            kind,
            ResourceKind::Stylesheet { .. } | ResourceKind::Script { .. }
        ) {
            let label = mime.as_ref().and_then(|mime| mime.parameter("charset"));
            let mut charsets = self.charsets.borrow_mut();
            if let Some(label) = label.filter(|_| charsets.len() < MAX_REMEMBERED_CHARSETS) {
                charsets.insert(url.serialize(), label.to_owned());
            }
        }
        Ok(bytes)
    }
}

/// The client policy asked before each hop of a subresource fetch.
type HopPolicy = dyn FnMut(&Url, usize) -> bool;

/// The unread rest of a navigated document's body.
struct DocumentRest {
    exchange: rustic_net::Exchange,
    /// Bytes it may still have.
    left: usize,
    /// The whole document's limit, for the error.
    max_bytes: usize,
}

/// Most subresource fetches one document starts ahead of use: each holds
/// a transfer thread and up to one body, so the rest load on request.
const MAX_PREFETCHES: usize = 32;

/// Most concurrent non-blocking script `fetch()` / `XMLHttpRequest` transfers per document.
pub(crate) const MAX_ASYNC_SCRIPT_FETCHES: usize = 64;

/// Maximum buffered body size for one asynchronous script `fetch()` / `XMLHttpRequest`.
const MAX_SCRIPT_FETCH_BODY_BYTES: usize = 32 * 1024 * 1024;

/// Non-blocking script `fetch()` / `XMLHttpRequest` transfers in flight.
#[derive(Default)]
struct AsyncScriptFetches {
    next_id: u64,
    active: HashMap<u64, AsyncScriptStage>,
}

/// Filtered response metadata captured once headers arrive.
struct ScriptResponseHead {
    kind: &'static str,
    url: Option<Url>,
    redirected: bool,
    status: u16,
    status_text: Vec<u8>,
    headers: Vec<(String, Vec<u8>)>,
}

type HopAllowFn = Box<dyn FnMut(&Url, usize) -> bool + 'static>;

struct AsyncScriptBody {
    head: ScriptResponseHead,
    response: FetchResponse,
    body: Vec<u8>,
    deadline: std::time::Instant,
}

enum AsyncScriptStage {
    Head(Box<rustic_net::fetch::PendingFetch<'static>>),
    Body(Box<AsyncScriptBody>),
    Ready(Result<Box<rustic_engine::ScriptResponse>, rustic_engine::NetworkFailure>),
}

/// Fetches a document started ahead of use, those waiting for their
/// turn, and those that finished while another was awaited.
#[derive(Default)]
struct Inflight {
    controller: rustic_net::fetch::FetchController<'static>,
    ids: HashMap<String, Started>,
    done: HashMap<u64, Result<FetchResponse, NetworkError>>,
    /// Requests waiting for a slot, most urgent first (ADR 0118).
    queue: LoadScheduler<Queued>,
    /// The keys in `queue`.
    queue_keys: std::collections::HashSet<String>,
    stats: PreloadStats,
}

/// A request started ahead of use.
struct Started {
    id: u64,
    /// What it was checked as (the page's request may differ in nonce).
    kind: ResourceKind,
    priority: HttpPriority,
}

/// A request waiting for its turn.
struct Queued {
    key: String,
    url: Url,
    kind: ResourceKind,
}

/// Counts of one session's preloads.
#[derive(Clone, Copy, Debug, Default)]
struct PreloadStats {
    started: usize,
    used: usize,
    refused: usize,
}

/// What identifies a subresource request: its URL and how it is fetched
/// (its destination, and CORS mode for module scripts). A script's nonce
/// and parser state decide only its CSP check, which is made again when
/// a preload checked differently is used ([`same_script_policy`]).
fn resource_key(url: &Url, kind: &ResourceKind) -> String {
    let kind = match kind {
        ResourceKind::Stylesheet { .. } => "style".to_owned(),
        ResourceKind::Image => "image".to_owned(),
        ResourceKind::Font => "font".to_owned(),
        ResourceKind::Script { module, .. } => format!("script {module}"),
    };
    format!("{kind} {}", url.serialize())
}

/// Whether a request checked as `checked` passed the same CSP script
/// checks `wanted` would.
fn same_script_policy(checked: &ResourceKind, wanted: &ResourceKind) -> bool {
    match (checked, wanted) {
        (
            ResourceKind::Script {
                nonce: a,
                parser_inserted: b,
                ..
            },
            ResourceKind::Script {
                nonce: c,
                parser_inserted: d,
                ..
            },
        ) => a == c && b == d,
        _ => true,
    }
}

/// Fetch §2.2.6 "should response to request be blocked due to its MIME
/// type" and "due to nosniff", and HTML's stylesheet type check (a
/// stylesheet must be `text/css` in a standards-mode document; quirks
/// mode's same-origin exception is not implemented).
fn check_mime(
    kind: &ResourceKind,
    mime: Option<&MimeType>,
    nosniff: bool,
    same_origin: bool,
) -> Result<(), FetchError> {
    match kind {
        ResourceKind::Script { .. } => {
            if mime.is_some_and(MimeType::is_blocked_for_script)
                || (nosniff && !mime.is_some_and(MimeType::is_javascript))
            {
                eprintln!("rustic: blocked a script with a non-JavaScript MIME type");
                return Err(FetchError::Blocked);
            }
        }
        ResourceKind::Stylesheet { quirks } => {
            // A quirks-mode document takes a CORS-same-origin sheet of any
            // type as CSS (HTML's link processing, CSSOM's style resource
            // fetch), unless `nosniff` blocks it first (Fetch).
            let css = mime.is_some_and(|mime| mime.essence() == "text/css");
            if !css && !(*quirks && same_origin && !nosniff) {
                eprintln!("rustic: skipped a stylesheet whose MIME type is not text/css");
                return Err(FetchError::Blocked);
            }
        }
        ResourceKind::Image | ResourceKind::Font => {}
    }
    Ok(())
}

/// Print CSP violations to standard error, the CLI's console.
fn report(verdict: &Verdict) {
    for violation in &verdict.violations {
        eprintln!("rustic: CSP: {violation}");
    }
}

/// The engine's inline-script CSP decisions for a network document.
#[derive(Debug)]
pub(crate) struct InlinePolicy(pub(crate) Rc<dyn Session>);

// The engine keeps the policy only for the load, on this thread.
impl rustic_engine::ScriptPolicy for InlinePolicy {
    fn allows_inline_script(&self, nonce: Option<&str>, source: &str) -> bool {
        let verdict =
            self.0
                .csp()
                .check_inline(rustic_net::csp::InlineKind::ScriptElement, nonce, source);
        report(&verdict);
        verdict.allowed()
    }

    fn allows_handler_attribute(&self, source: &str) -> bool {
        let verdict =
            self.0
                .csp()
                .check_inline(rustic_net::csp::InlineKind::ScriptAttribute, None, source);
        report(&verdict);
        verdict.allowed()
    }
}

/// `fetch()` for a local file: URLs resolve against the file, and every
/// fetch is a network error (local documents have no network, and
/// `file:` fetches are network errors in Fetch).
#[derive(Debug)]
pub(crate) struct LocalFetch(pub(crate) Url);

impl rustic_engine::FetchHost for LocalFetch {
    fn base_url(&self) -> Option<Url> {
        Some(self.0.clone())
    }

    fn fetch(
        &self,
        _: rustic_engine::ScriptRequest,
    ) -> Result<rustic_engine::ScriptResponse, rustic_engine::NetworkFailure> {
        Err(rustic_engine::NetworkFailure)
    }
}

/// `fetch()` for a document, through its session.
#[derive(Debug)]
pub(crate) struct SessionFetch(pub(crate) Rc<dyn Session>);

impl rustic_engine::FetchHost for SessionFetch {
    fn base_url(&self) -> Option<Url> {
        Some(self.0.document_url().clone())
    }

    fn fetch(
        &self,
        request: rustic_engine::ScriptRequest,
    ) -> Result<rustic_engine::ScriptResponse, rustic_engine::NetworkFailure> {
        self.0.script_fetch(request)
    }

    fn start_fetch(
        &self,
        request: rustic_engine::ScriptRequest,
    ) -> Option<Result<rustic_engine::AsyncFetchId, rustic_engine::NetworkFailure>> {
        self.0.start_script_fetch(request)
    }

    fn poll_fetch(&self, id: rustic_engine::AsyncFetchId) -> rustic_engine::AsyncFetchPoll {
        self.0.poll_script_fetch(id)
    }

    fn abort_fetch(&self, id: rustic_engine::AsyncFetchId) {
        self.0.abort_script_fetch(id);
    }

    fn fetch_script(
        &self,
        url: &Url,
        module: bool,
        nonce: Option<&str>,
    ) -> Result<Vec<u8>, rustic_engine::NetworkFailure> {
        self.0
            .fetch(
                url,
                &ResourceKind::Script {
                    nonce: nonce.map(str::to_owned),
                    parser_inserted: false,
                    module,
                },
                32 * 1024 * 1024,
            )
            .map_err(|_| rustic_engine::NetworkFailure)
    }
}

/// Bumped by every WebSocket event in this process, so an event loop with
/// nothing else to do can wait for one.
pub(crate) fn websocket_signal() -> &'static std::sync::Arc<rustic_net::Signal> {
    static SIGNAL: OnceLock<std::sync::Arc<rustic_net::Signal>> = OnceLock::new();
    SIGNAL.get_or_init(std::sync::Arc::default)
}

/// Wait until a WebSocket has an event or `deadline` passes: in a
/// renderer, the broker waits for its sockets; otherwise the process's
/// signal, which must have moved past `seen`.
pub(crate) fn wait_for_websocket(seen: u64, deadline: std::time::Instant) -> bool {
    crate::renderer::wait_for_websocket(deadline)
        .unwrap_or_else(|| websocket_signal().wait(seen, deadline))
}

/// `WebSocket` for a document, through its session.
#[derive(Debug)]
pub(crate) struct SessionWebSockets(pub(crate) Rc<dyn Session>);

impl rustic_engine::WebSocketHost for SessionWebSockets {
    fn base_url(&self) -> Option<Url> {
        Some(self.0.document_url().clone())
    }

    fn connect(
        &self,
        request: rustic_net::websocket::WebSocketRequest,
    ) -> Result<Rc<dyn rustic_engine::ScriptWebSocket>, rustic_engine::NetworkFailure> {
        self.0.websocket(request)
    }
}

/// A session's WebSocket: handshake cookies go to the session's jar.
struct SessionSocket {
    socket: rustic_net::websocket::WebSocket,
    fetcher: Rc<RefCell<Fetcher>>,
    url: Url,
    site_for_cookies: Option<Origin>,
    top_level_site: Option<Site>,
}

impl fmt::Debug for SessionSocket {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SessionSocket")
            .finish_non_exhaustive()
    }
}

impl rustic_engine::ScriptWebSocket for SessionSocket {
    fn send(&self, message: rustic_net::websocket::Message) {
        self.socket.send(message);
    }

    fn close(&self, code: Option<u16>, reason: &str) {
        self.socket.close(code, reason);
    }

    fn buffered_amount(&self) -> usize {
        self.socket.buffered_amount()
    }

    fn poll(&self) -> Option<rustic_net::websocket::WebSocketEvent> {
        let event = self.socket.next_event(Some(Duration::ZERO))?;
        if let rustic_net::websocket::WebSocketEvent::Open { headers, .. } = &event {
            if let Ok(mut fetcher) = self.fetcher.try_borrow_mut() {
                fetcher.store_websocket_cookies(
                    &self.url,
                    headers,
                    self.site_for_cookies.as_ref(),
                    self.top_level_site.clone(),
                );
            }
        }
        Some(event)
    }
}

impl NetworkSession {
    /// A script `WebSocket` (WebSockets §4): the document's CSP
    /// (`connect-src`) and mixed-content check, then the session's
    /// transport and cookies.
    fn websocket_impl(
        &self,
        request: rustic_net::websocket::WebSocketRequest,
    ) -> Result<Rc<dyn rustic_engine::ScriptWebSocket>, rustic_engine::NetworkFailure> {
        if self.cancellation.check().is_err() {
            return Err(rustic_engine::NetworkFailure);
        }
        let http_url = request.http_url();
        if mixed_content::check(&http_url, Destination::Empty, self.secure) != MixedContent::Allowed
        {
            eprintln!("rustic: mixed content: blocked an insecure WebSocket");
            return Err(rustic_engine::NetworkFailure);
        }
        let verdict =
            self.csp
                .check_request(request.url(), FetchDirective::Connect, &self.origin, 0);
        report(&verdict);
        if !verdict.allowed() {
            return Err(rustic_engine::NetworkFailure);
        }
        let url = request.url().clone();
        let top_level_site = self.frame.as_ref().map(|(site, _)| site.clone());
        let site_for_cookies = self.frame.as_ref().map_or_else(
            || self.origin.clone(),
            |(_, for_cookies)| for_cookies.clone(),
        );
        let socket = self
            .fetcher
            .try_borrow_mut()
            .map_err(|_| rustic_engine::NetworkFailure)?
            .open_websocket(
                request,
                &self.origin,
                Some(&site_for_cookies),
                top_level_site.clone(),
            )
            .map_err(|_| rustic_engine::NetworkFailure)?;
        socket.attach(std::sync::Arc::clone(websocket_signal()));
        Ok(Rc::new(SessionSocket {
            socket,
            fetcher: Rc::clone(&self.fetcher),
            url,
            site_for_cookies: Some(site_for_cookies),
            top_level_site,
        }))
    }

    /// `fetch()` from the document: the same session, with the document's
    /// CSP (`connect-src`) and mixed-content check on every hop.
    fn script_fetch_impl(
        &self,
        request: rustic_engine::ScriptRequest,
    ) -> Result<rustic_engine::ScriptResponse, rustic_engine::NetworkFailure> {
        let session = self;
        if session.cancellation.check().is_err() {
            return Err(rustic_engine::NetworkFailure);
        }
        let mut headers = rustic_net::Headers::new();
        for (name, value) in &request.headers {
            headers
                .append(name, value)
                .map_err(|_| rustic_engine::NetworkFailure)?;
        }
        let fetch_request = FetchRequest {
            method: request.method,
            headers,
            body: request.body.unwrap_or_default(),
            mode: match request.mode.as_str() {
                "same-origin" => RequestMode::SameOrigin,
                "no-cors" => RequestMode::NoCors,
                _ => RequestMode::Cors,
            },
            credentials: match request.credentials.as_str() {
                "omit" => CredentialsMode::Omit,
                "include" => CredentialsMode::Include,
                _ => CredentialsMode::SameOrigin,
            },
            redirect: match request.redirect.as_str() {
                "error" => rustic_net::redirect::RedirectMode::Error,
                "manual" => rustic_net::redirect::RedirectMode::Manual,
                _ => rustic_net::redirect::RedirectMode::Follow,
            },
            referrer: Some(session.document_url.clone()),
            referrer_policy: ReferrerPolicy::from_token(&request.referrer_policy)
                .unwrap_or(session.referrer_policy),
            destination: Destination::Empty,
            top_level_site: session.frame.as_ref().map(|(site, _)| site.clone()),
            site_for_cookies: session.frame.as_ref().map_or_else(
                || Some(session.origin.clone()),
                |(_, for_cookies)| Some(for_cookies.clone()),
            ),
            ..FetchRequest::new(request.url, session.origin.clone())
        };
        let mut fetcher = session
            .fetcher
            .try_borrow_mut()
            .map_err(|_| rustic_engine::NetworkFailure)?;
        let response = fetcher
            .fetch_checked(fetch_request, &mut |hop, redirects| {
                if mixed_content::check(hop, Destination::Empty, session.secure)
                    != MixedContent::Allowed
                {
                    eprintln!("rustic: mixed content: blocked an insecure fetch()");
                    return false;
                }
                let verdict = session.csp.check_request(
                    hop,
                    FetchDirective::Connect,
                    &session.origin,
                    redirects,
                );
                report(&verdict);
                verdict.allowed()
            })
            .map_err(|_| rustic_engine::NetworkFailure)?;
        drop(fetcher);
        let kind = match response.response_type() {
            rustic_net::fetch::ResponseType::Basic => "basic",
            rustic_net::fetch::ResponseType::Cors => "cors",
            rustic_net::fetch::ResponseType::Opaque => "opaque",
            rustic_net::fetch::ResponseType::OpaqueRedirect => "opaqueredirect",
        };
        let url = response.url().cloned();
        let redirected = response.redirected();
        let status = response.status();
        let status_text = response.status_message().to_vec();
        let headers: Vec<_> = response
            .headers()
            .iter()
            .map(|(name, value)| (name.to_owned(), value.to_vec()))
            .collect();
        let mut content_type = headers
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case("content-type"));
        let wasm = content_type
            .next()
            .is_some_and(|(_, value)| value.trim_ascii().eq_ignore_ascii_case(b"application/wasm"))
            && content_type.next().is_none();
        let in_flight = session.live_fetch_bodies.get();
        let (body, reader) =
            if wasm && matches!(kind, "basic" | "cors") && in_flight < MAX_STREAMED_FETCH_BODIES {
                session.live_fetch_bodies.set(in_flight + 1);
                let reader = WasmResponseReader {
                    response: RefCell::new(Some(response)),
                    live_bodies: Rc::clone(&session.live_fetch_bodies),
                };
                (
                    Vec::new(),
                    Some(Rc::new(reader) as Rc<dyn rustic_engine::ScriptBodyReader>),
                )
            } else {
                let body = response
                    .read_body(NETWORK_TIMEOUT)
                    .map_err(|_| rustic_engine::NetworkFailure)?;
                (body, None)
            };
        Ok(rustic_engine::ScriptResponse {
            kind,
            url,
            redirected,
            status,
            status_text,
            headers,
            body,
            reader,
        })
    }

    fn build_script_fetch_request(
        &self,
        request: rustic_engine::ScriptRequest,
    ) -> Result<(FetchRequest, HopAllowFn), rustic_engine::NetworkFailure> {
        let mut headers = rustic_net::Headers::new();
        for (name, value) in &request.headers {
            headers
                .append(name, value)
                .map_err(|_| rustic_engine::NetworkFailure)?;
        }
        let fetch_request = FetchRequest {
            method: request.method,
            headers,
            body: request.body.unwrap_or_default(),
            mode: match request.mode.as_str() {
                "same-origin" => RequestMode::SameOrigin,
                "no-cors" => RequestMode::NoCors,
                _ => RequestMode::Cors,
            },
            credentials: match request.credentials.as_str() {
                "omit" => CredentialsMode::Omit,
                "include" => CredentialsMode::Include,
                _ => CredentialsMode::SameOrigin,
            },
            redirect: match request.redirect.as_str() {
                "error" => rustic_net::redirect::RedirectMode::Error,
                "manual" => rustic_net::redirect::RedirectMode::Manual,
                _ => rustic_net::redirect::RedirectMode::Follow,
            },
            referrer: Some(self.document_url.clone()),
            referrer_policy: ReferrerPolicy::from_token(&request.referrer_policy)
                .unwrap_or(self.referrer_policy),
            destination: Destination::Empty,
            top_level_site: self.frame.as_ref().map(|(site, _)| site.clone()),
            site_for_cookies: self.frame.as_ref().map_or_else(
                || Some(self.origin.clone()),
                |(_, for_cookies)| Some(for_cookies.clone()),
            ),
            ..FetchRequest::new(request.url, self.origin.clone())
        };
        let secure = self.secure;
        let csp = self.csp.clone();
        let origin = self.origin.clone();
        let allow: HopAllowFn = Box::new(move |hop, redirects| {
            if mixed_content::check(hop, Destination::Empty, secure) != MixedContent::Allowed {
                eprintln!("rustic: mixed content: blocked an insecure fetch()");
                return false;
            }
            let verdict = csp.check_request(hop, FetchDirective::Connect, &origin, redirects);
            report(&verdict);
            verdict.allowed()
        });
        Ok((fetch_request, allow))
    }

    fn start_script_fetch_impl(
        &self,
        request: rustic_engine::ScriptRequest,
    ) -> Result<rustic_engine::AsyncFetchId, rustic_engine::NetworkFailure> {
        if self.cancellation.check().is_err() {
            return Err(rustic_engine::NetworkFailure);
        }
        {
            let state = self.async_script_fetches.borrow();
            if state.active.len() >= MAX_ASYNC_SCRIPT_FETCHES {
                return Err(rustic_engine::NetworkFailure);
            }
        }
        let (fetch_request, allow) = self.build_script_fetch_request(request)?;
        let mut pending = {
            let mut fetcher = self
                .fetcher
                .try_borrow_mut()
                .map_err(|_| rustic_engine::NetworkFailure)?;
            fetcher
                .begin_with(fetch_request, allow)
                .map_err(|_| rustic_engine::NetworkFailure)?
        };
        pending.attach(std::sync::Arc::clone(websocket_signal()));
        let mut state = self.async_script_fetches.borrow_mut();
        let id = state
            .next_id
            .checked_add(1)
            .ok_or(rustic_engine::NetworkFailure)?;
        state.next_id = id;
        state
            .active
            .insert(id, AsyncScriptStage::Head(Box::new(pending)));
        Ok(id)
    }

    fn advance_async_stage(&self, stage: AsyncScriptStage) -> AsyncScriptStage {
        if self.cancellation.check().is_err() {
            return AsyncScriptStage::Ready(Err(rustic_engine::NetworkFailure));
        }
        match stage {
            AsyncScriptStage::Ready(res) => AsyncScriptStage::Ready(res),
            AsyncScriptStage::Head(mut pending) => {
                let polled = match self.fetcher.try_borrow_mut() {
                    Ok(mut fetcher) => pending.poll(&mut fetcher),
                    Err(_) => return AsyncScriptStage::Head(pending),
                };
                match polled {
                    None => AsyncScriptStage::Head(pending),
                    Some(Err(_)) => AsyncScriptStage::Ready(Err(rustic_engine::NetworkFailure)),
                    Some(Ok(response)) => {
                        let kind = match response.response_type() {
                            rustic_net::fetch::ResponseType::Basic => "basic",
                            rustic_net::fetch::ResponseType::Cors => "cors",
                            rustic_net::fetch::ResponseType::Opaque => "opaque",
                            rustic_net::fetch::ResponseType::OpaqueRedirect => "opaqueredirect",
                        };
                        let url = response.url().cloned();
                        let redirected = response.redirected();
                        let status = response.status();
                        let status_text = response.status_message().to_vec();
                        let headers: Vec<_> = response
                            .headers()
                            .iter()
                            .map(|(name, value)| (name.to_owned(), value.to_vec()))
                            .collect();
                        let mut content_type = headers
                            .iter()
                            .filter(|(name, _)| name.eq_ignore_ascii_case("content-type"));
                        let wasm = content_type.next().is_some_and(|(_, value)| {
                            value.trim_ascii().eq_ignore_ascii_case(b"application/wasm")
                        }) && content_type.next().is_none();
                        let in_flight = self.live_fetch_bodies.get();
                        if wasm
                            && matches!(kind, "basic" | "cors")
                            && in_flight < MAX_STREAMED_FETCH_BODIES
                        {
                            self.live_fetch_bodies.set(in_flight + 1);
                            let reader = WasmResponseReader {
                                response: RefCell::new(Some(response)),
                                live_bodies: Rc::clone(&self.live_fetch_bodies),
                            };
                            return AsyncScriptStage::Ready(Ok(Box::new(
                                rustic_engine::ScriptResponse {
                                    kind,
                                    url,
                                    redirected,
                                    status,
                                    status_text,
                                    headers,
                                    body: Vec::new(),
                                    reader: Some(
                                        Rc::new(reader) as Rc<dyn rustic_engine::ScriptBodyReader>
                                    ),
                                },
                            )));
                        }
                        response.attach_body_signal(std::sync::Arc::clone(websocket_signal()));
                        let head = ScriptResponseHead {
                            kind,
                            url,
                            redirected,
                            status,
                            status_text,
                            headers,
                        };
                        self.advance_async_stage(AsyncScriptStage::Body(Box::new(
                            AsyncScriptBody {
                                head,
                                response,
                                body: Vec::new(),
                                deadline: std::time::Instant::now() + NETWORK_TIMEOUT,
                            },
                        )))
                    }
                }
            }
            AsyncScriptStage::Body(mut state) => loop {
                if std::time::Instant::now() >= state.deadline {
                    return AsyncScriptStage::Ready(Err(rustic_engine::NetworkFailure));
                }
                match state.response.poll_body_chunk() {
                    None => {
                        return AsyncScriptStage::Body(state);
                    }
                    Some(Ok(Some(chunk))) => {
                        let Some(next_len) = state.body.len().checked_add(chunk.len()) else {
                            return AsyncScriptStage::Ready(Err(rustic_engine::NetworkFailure));
                        };
                        if next_len > MAX_SCRIPT_FETCH_BODY_BYTES
                            || state.body.try_reserve(chunk.len()).is_err()
                        {
                            return AsyncScriptStage::Ready(Err(rustic_engine::NetworkFailure));
                        }
                        state.body.extend_from_slice(&chunk);
                    }
                    Some(Ok(None)) => {
                        return AsyncScriptStage::Ready(Ok(Box::new(
                            rustic_engine::ScriptResponse {
                                kind: state.head.kind,
                                url: state.head.url,
                                redirected: state.head.redirected,
                                status: state.head.status,
                                status_text: state.head.status_text,
                                headers: state.head.headers,
                                body: state.body,
                                reader: None,
                            },
                        )));
                    }
                    Some(Err(_)) => {
                        return AsyncScriptStage::Ready(Err(rustic_engine::NetworkFailure));
                    }
                }
            },
        }
    }

    fn poll_script_fetch_impl(
        &self,
        id: rustic_engine::AsyncFetchId,
    ) -> rustic_engine::AsyncFetchPoll {
        let Some(stage) = self.async_script_fetches.borrow_mut().active.remove(&id) else {
            return rustic_engine::AsyncFetchPoll::Ready(Err(rustic_engine::NetworkFailure));
        };
        match self.advance_async_stage(stage) {
            AsyncScriptStage::Ready(result) => rustic_engine::AsyncFetchPoll::Ready(result),
            other => {
                self.async_script_fetches
                    .borrow_mut()
                    .active
                    .insert(id, other);
                rustic_engine::AsyncFetchPoll::Pending
            }
        }
    }

    fn abort_script_fetch_impl(&self, id: rustic_engine::AsyncFetchId) {
        self.async_script_fetches.borrow_mut().active.remove(&id);
    }

    /// Advance all in-flight asynchronous script fetches without blocking and
    /// return `(has_any_active, any_ready)`.
    pub(crate) fn advance_async_script_fetches(&self) -> (bool, bool) {
        let ids: Vec<u64> = self
            .async_script_fetches
            .borrow()
            .active
            .keys()
            .copied()
            .collect();
        let has_any = !ids.is_empty();
        let mut any_ready = false;
        for id in ids {
            let Some(stage) = self.async_script_fetches.borrow_mut().active.remove(&id) else {
                continue;
            };
            let next = self.advance_async_stage(stage);
            if matches!(next, AsyncScriptStage::Ready(_)) {
                any_ready = true;
            }
            self.async_script_fetches
                .borrow_mut()
                .active
                .insert(id, next);
        }
        (has_any, any_ready)
    }
}

#[derive(Debug)]
struct WasmResponseReader {
    /// Taken when a helper thread reads the rest of the body.
    response: RefCell<Option<FetchResponse>>,
    live_bodies: Rc<Cell<usize>>,
}

/// A WebAssembly response body read on a compilation helper thread.
struct DetachedWasmResponse(FetchResponse);

impl rustic_engine::DetachedBodyReader for DetachedWasmResponse {
    fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, rustic_engine::NetworkFailure> {
        self.0
            .next_body_chunk(NETWORK_TIMEOUT)
            .map_err(|_| rustic_engine::NetworkFailure)
    }
}

impl Drop for WasmResponseReader {
    fn drop(&mut self) {
        self.live_bodies.set(self.live_bodies.get() - 1);
    }
}

impl rustic_engine::ScriptBodyReader for WasmResponseReader {
    fn next_chunk(&self) -> Result<Option<Vec<u8>>, rustic_engine::NetworkFailure> {
        self.response
            .borrow()
            .as_ref()
            .ok_or(rustic_engine::NetworkFailure)?
            .next_body_chunk(NETWORK_TIMEOUT)
            .map_err(|_| rustic_engine::NetworkFailure)
    }

    fn detach(&self) -> Option<Box<dyn rustic_engine::DetachedBodyReader>> {
        let response = self.response.borrow_mut().take()?;
        Some(Box::new(DetachedWasmResponse(response)))
    }
}

/// The document's CSP for inline `<style>` and `style` attributes.
#[derive(Debug)]
pub(crate) struct StylePolicy(pub(crate) Rc<dyn Session>);

impl rustic_style::InlineStylePolicy for StylePolicy {
    fn allows_style_element(&self, nonce: Option<&str>, text: &str) -> bool {
        let verdict =
            self.0
                .csp()
                .check_inline(rustic_net::csp::InlineKind::StyleElement, nonce, text);
        report(&verdict);
        verdict.allowed()
    }

    fn allows_style_attribute(&self, value: &str) -> bool {
        let verdict =
            self.0
                .csp()
                .check_inline(rustic_net::csp::InlineKind::StyleAttribute, None, value);
        report(&verdict);
        verdict.allowed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speculation_rules_name_list_urls_to_prefetch() {
        let base = Url::parse("https://a.test/dir/page.html", None).unwrap();
        let urls = |text: &str| -> Vec<String> {
            speculation_rule_urls(text, &base)
                .iter()
                .map(Url::serialize)
                .collect()
        };
        assert_eq!(
            urls(
                r#"{"prefetch": [{"source": "list", "urls": ["next.html", "/top", "next.html"]},
                                 {"urls": ["https://b.test/x"]},
                                 {"where": {"href_matches": "/*"}},
                                 {"source": "document", "urls": ["skipped"]},
                                 {"urls": ["/needs"], "requires": ["anonymous-client-ip-when-cross-origin"]}],
                    "prerender": [{"source": "list", "urls": ["/rendered"]}]}"#
            ),
            [
                "https://a.test/dir/next.html",
                "https://a.test/top",
                "https://b.test/x",
                "https://a.test/rendered",
            ]
        );
        assert!(urls("{not json").is_empty());
        assert!(urls(r#"{"prefetch": {"urls": ["/x"]}}"#).is_empty());
        assert!(urls(r#"[1, 2]"#).is_empty());
    }

    #[test]
    fn grants_need_http_origins_and_loopback_addresses() {
        assert!(parse_grant("http://a.test=127.0.0.1:8080").is_ok());
        assert!(parse_grant("https://a.test:8443=[::1]:8443").is_ok());
        assert!(parse_grant("http://a.test=192.0.2.1:80").is_err());
        assert!(parse_grant("ftp://a.test=127.0.0.1:21").is_err());
        assert!(parse_grant("http://a.test=localhost:80").is_err());
        // An origin alone resolves (TD-157).
        assert_eq!(parse_grant("https://a.test").unwrap().1, None);
        assert!(parse_grant("ftp://a.test").is_err());
        assert!(parse_grant("not a url").is_err());
    }

    #[test]
    fn network_arguments_are_http_urls() {
        assert!(is_network_argument(OsStr::new("http://a.test/")));
        assert!(is_network_argument(OsStr::new("HTTPS://a.test/")));
        assert!(!is_network_argument(OsStr::new("file:///a.html")));
        assert!(!is_network_argument(OsStr::new("page.html")));
    }

    #[test]
    fn script_and_style_mime_checks() {
        let script = ResourceKind::Script {
            nonce: None,
            parser_inserted: true,
            module: false,
        };
        let check = |kind, mime: Option<&str>, nosniff, same_origin| {
            let mime = mime.map(|input| MimeType::parse(input).unwrap());
            check_mime(kind, mime.as_ref(), nosniff, same_origin).is_ok()
        };
        assert!(check(&script, Some("text/javascript"), true, true));
        assert!(check(&script, Some("text/plain"), false, true));
        assert!(!check(&script, Some("text/plain"), true, true));
        assert!(!check(&script, Some("image/png"), false, true));
        assert!(!check(&script, None, true, true));
        let style = ResourceKind::Stylesheet { quirks: false };
        assert!(check(&style, Some("text/css; charset=utf-8"), false, true));
        assert!(!check(&style, Some("text/plain"), false, true));
        // Quirks mode takes a same-origin sheet of any type, unless
        // nosniff; a cross-origin one still needs text/css.
        let quirks = ResourceKind::Stylesheet { quirks: true };
        assert!(check(&quirks, Some("text/plain"), false, true));
        assert!(check(&quirks, None, false, true));
        assert!(!check(&quirks, Some("text/plain"), true, true));
        assert!(!check(&quirks, Some("text/plain"), false, false));
        assert!(check(&quirks, Some("text/css"), true, false));
        assert!(check(&ResourceKind::Image, None, true, true));
    }

    #[test]
    fn storage_host_partitions_cross_site_iframes() {
        let make_session = |doc_url: &str, top_level_url: Option<&str>| {
            let url = Url::parse(doc_url, None).unwrap();
            let origin = url.origin();
            let transport =
                Transport::new(NetworkPolicy::deny_all(), TransportLimits::default()).unwrap();
            let jar = CookieJar::new(PublicSuffixList::bundled(), CookieLimits::default());
            let fetcher = Fetcher::new(transport, jar, NETWORK_TIMEOUT);
            let mut session = NetworkSession::new(
                fetcher,
                url,
                origin,
                &PolicyContainer::default(),
                CancellationToken::default(),
            );
            if let Some(top) = top_level_url {
                let top_origin = Url::parse(top, None).unwrap().origin();
                let top_site = PublicSuffixList::bundled().site(&top_origin);
                session.frame = Some((top_site, top_origin));
            }
            session
        };

        let utf16 = |s: &str| -> Vec<u16> { s.encode_utf16().collect() };
        let key = utf16("partition-check-key");

        let top_b = make_session("https://b.test/page", None);
        let same_site_b = make_session("https://b.test/embed", Some("https://sub.b.test/"));
        let iframe_under_a = make_session("https://b.test/embed", Some("https://a.test/"));
        let iframe_under_c = make_session("https://b.test/embed", Some("https://c.test/"));

        let top_host = top_b.storage_host().unwrap().expect("tuple origin");
        let same_site_host = same_site_b.storage_host().unwrap().expect("tuple origin");
        let a_host = iframe_under_a
            .storage_host()
            .unwrap()
            .expect("tuple origin");
        let c_host = iframe_under_c
            .storage_host()
            .unwrap()
            .expect("tuple origin");

        // Clean any prior keys in case another test used the shared ephemeral profile.
        top_host.remove(rustic_engine::StorageKind::Local, &key);
        a_host.remove(rustic_engine::StorageKind::Local, &key);
        c_host.remove(rustic_engine::StorageKind::Local, &key);

        top_host
            .set(rustic_engine::StorageKind::Local, &key, &utf16("top"))
            .unwrap();
        // Same-site iframe shares the top-level partition for the same origin.
        assert_eq!(
            same_site_host.get(rustic_engine::StorageKind::Local, &key),
            Some(utf16("top"))
        );
        // Cross-site iframes of the same origin get isolated partitions.
        assert_eq!(a_host.get(rustic_engine::StorageKind::Local, &key), None);
        assert_eq!(c_host.get(rustic_engine::StorageKind::Local, &key), None);

        a_host
            .set(rustic_engine::StorageKind::Local, &key, &utf16("under-a"))
            .unwrap();
        assert_eq!(
            top_host.get(rustic_engine::StorageKind::Local, &key),
            Some(utf16("top"))
        );
        assert_eq!(
            a_host.get(rustic_engine::StorageKind::Local, &key),
            Some(utf16("under-a"))
        );
        assert_eq!(c_host.get(rustic_engine::StorageKind::Local, &key), None);

        // Opaque origin receives no Web Storage.
        let opaque = make_session("about:blank", None);
        assert!(opaque.storage_host().unwrap().is_none());
    }
}
