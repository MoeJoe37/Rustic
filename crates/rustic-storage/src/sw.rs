//! W3C Service Workers §4 registration store, lifecycle state machine, and
//! longest-prefix scope matcher.
//!
//! Registrations are partitioned by [`StorageKey`] and keyed by their
//! normalized scope URL, with atomic `RUSTICPF` v1 persistence for persistent
//! profiles and zero-disk operation for ephemeral and private profiles.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use crate::file::{
    FileError, Reader, hex_hash, put_bool, put_bytes, put_u8, put_u32, put_u64, put_utf8,
    read_versioned, sync_dir, write_atomic,
};
use crate::idb::QuotaBudget;
use crate::key::StorageKey;
use crate::profile::{ProfileError, Quotas, Recovery, quarantine_path};

const REGISTRATIONS_FILE: &str = "registrations";
const MAX_REGISTRATIONS_PER_KEY: usize = 256;
const DEFAULT_PRELOAD_HEADER: &str = "true";

/// Why a Service Worker registration store operation failed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SwError {
    /// Origin mismatch, scope outside allowed path, or disallowed encoded slash
    /// (`SecurityError` in script).
    SecurityError(String),
    /// Invalid URL, scheme, or illegal worker state transition (`TypeError` /
    /// `InvalidStateError`).
    TypeError(String),
    /// Registration was not found for `(storage_key, scope_url)`.
    NotFound(String),
    /// The write would exceed per-key or total profile storage quotas
    /// (`QuotaExceededError` in script).
    QuotaExceeded,
    /// Underlying persistence I/O failed.
    Io(String),
}

impl fmt::Display for SwError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SecurityError(msg) => write!(f, "SecurityError: {msg}"),
            Self::TypeError(msg) => write!(f, "TypeError: {msg}"),
            Self::NotFound(msg) => write!(f, "NotFoundError: {msg}"),
            Self::QuotaExceeded => f.write_str("QuotaExceededError: storage quota exceeded"),
            Self::Io(msg) => write!(f, "Service Worker store I/O error: {msg}"),
        }
    }
}

impl std::error::Error for SwError {}

/// Service Workers §4.2 `ServiceWorkerUpdateViaCache`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum UpdateViaCacheMode {
    /// HTTP cache used for imported scripts, bypassed for main script (default).
    #[default]
    Imports,
    /// HTTP cache used for both main and imported scripts.
    All,
    /// HTTP cache bypassed for all service worker scripts.
    None,
}

impl UpdateViaCacheMode {
    fn to_u8(self) -> u8 {
        match self {
            Self::Imports => 0,
            Self::All => 1,
            Self::None => 2,
        }
    }

    fn from_u8(tag: u8) -> Result<Self, FileError> {
        match tag {
            0 => Ok(Self::Imports),
            1 => Ok(Self::All),
            2 => Ok(Self::None),
            _ => Err(FileError::Corrupt),
        }
    }
}

/// Worker script evaluation mode (`WorkerType`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum WorkerType {
    /// Classic script (`"classic"`).
    #[default]
    Classic,
    /// ECMAScript module (`"module"`).
    Module,
}

impl WorkerType {
    fn to_u8(self) -> u8 {
        match self {
            Self::Classic => 0,
            Self::Module => 1,
        }
    }

    fn from_u8(tag: u8) -> Result<Self, FileError> {
        match tag {
            0 => Ok(Self::Classic),
            1 => Ok(Self::Module),
            _ => Err(FileError::Corrupt),
        }
    }
}

/// Service Workers §4.1 `ServiceWorkerState`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ServiceWorkerState {
    /// Initial state before installation starts.
    Parsed,
    /// `install` event is running.
    Installing,
    /// Installation succeeded; worker is waiting to activate.
    Installed,
    /// `activate` event is running.
    Activating,
    /// Activation succeeded; worker controls matching clients.
    Activated,
    /// Worker was replaced, failed install/activate, or unregistered.
    Redundant,
}

impl ServiceWorkerState {
    fn to_u8(self) -> u8 {
        match self {
            Self::Parsed => 0,
            Self::Installing => 1,
            Self::Installed => 2,
            Self::Activating => 3,
            Self::Activated => 4,
            Self::Redundant => 5,
        }
    }

    fn from_u8(tag: u8) -> Result<Self, FileError> {
        match tag {
            0 => Ok(Self::Parsed),
            1 => Ok(Self::Installing),
            2 => Ok(Self::Installed),
            3 => Ok(Self::Activating),
            4 => Ok(Self::Activated),
            5 => Ok(Self::Redundant),
            _ => Err(FileError::Corrupt),
        }
    }
}

/// Metadata and optional cached script bytes for one Service Worker instance.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ServiceWorkerRecord {
    /// Monotonic identifier unique within the profile's SW store.
    pub id: u64,
    /// Normalized script URL.
    pub script_url: String,
    /// Classic or module worker script.
    pub script_type: WorkerType,
    /// Current lifecycle state.
    pub state: ServiceWorkerState,
    /// Optional cached script source bytes (charged against storage quota).
    pub script_source: Option<Vec<u8>>,
}

impl ServiceWorkerRecord {
    fn byte_cost(&self) -> usize {
        self.script_url
            .len()
            .saturating_add(self.script_source.as_ref().map_or(0, Vec::len))
    }
}

/// One Service Worker registration keyed by `(storage_key, scope_url)`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ServiceWorkerRegistration {
    /// Owning storage key (origin + top-level site).
    pub storage_key: StorageKey,
    /// Normalized scope URL (prefix matched against client URLs).
    pub scope_url: String,
    /// HTTP cache policy for script updates.
    pub update_via_cache: UpdateViaCacheMode,
    /// Worker currently installing (`Parsed` or `Installing`).
    pub installing: Option<ServiceWorkerRecord>,
    /// Worker waiting to activate (`Installed`).
    pub waiting: Option<ServiceWorkerRecord>,
    /// Active worker (`Activating` or `Activated`).
    pub active: Option<ServiceWorkerRecord>,
    /// Whether `unregister()` was requested while clients still use this registration.
    pub unregistering: bool,
    /// Timestamp (ms since Unix epoch) of the last update check, if any.
    pub last_update_check_ms: Option<u64>,
    /// Whether navigation preload is enabled.
    pub navigation_preload_enabled: bool,
    /// Header value sent for `Service-Worker-Navigation-Preload`.
    pub navigation_preload_header: String,
}

impl ServiceWorkerRegistration {
    /// Return the newest worker (`installing`, else `waiting`, else `active`).
    pub fn newest_worker(&self) -> Option<&ServiceWorkerRecord> {
        self.installing
            .as_ref()
            .or(self.waiting.as_ref())
            .or(self.active.as_ref())
    }

    /// Exact quota byte cost of this registration.
    pub fn byte_cost(&self) -> usize {
        let mut total = self
            .scope_url
            .len()
            .saturating_add(self.navigation_preload_header.len());
        if let Some(w) = &self.installing {
            total = total.saturating_add(w.byte_cost());
        }
        if let Some(w) = &self.waiting {
            total = total.saturating_add(w.byte_cost());
        }
        if let Some(w) = &self.active {
            total = total.saturating_add(w.byte_cost());
        }
        total
    }
}

/// Options for [`ServiceWorkerStore::register`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RegistrationOptions {
    /// Explicit scope URL (defaults to the script's directory if `None`).
    pub scope_url: Option<String>,
    /// Script evaluation mode (`Classic` or `Module`).
    pub script_type: WorkerType,
    /// Update cache policy.
    pub update_via_cache: UpdateViaCacheMode,
    /// Optional `Service-Worker-Allowed` header value widening the max allowed scope.
    pub service_worker_allowed: Option<String>,
}

/// Normalize an HTTP(S) URL for Service Worker scope/script matching:
/// lowercases scheme & host, strips default ports (`:80`/`:443`), strips
/// `#fragment`, resolves `.` and `..` path segments, and rejects control
/// characters or non-HTTP(S) schemes.
pub fn normalize_scope_url(url: &str) -> Result<String, SwError> {
    if url.is_empty() || url.chars().any(char::is_control) {
        return Err(SwError::TypeError("invalid Service Worker URL".into()));
    }
    let no_frag = match url.find('#') {
        Some(idx) => &url[..idx],
        None => url,
    };
    let (scheme, rest) = if no_frag.len() >= 8 && no_frag[..8].eq_ignore_ascii_case("https://") {
        ("https", &no_frag[8..])
    } else if no_frag.len() >= 7 && no_frag[..7].eq_ignore_ascii_case("http://") {
        ("http", &no_frag[7..])
    } else {
        return Err(SwError::TypeError(
            "Service Worker URLs must use http or https".into(),
        ));
    };

    let (authority, path_and_query) = match rest.find(['/', '?']) {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if authority.is_empty() || authority.contains('@') {
        return Err(SwError::TypeError(
            "Service Worker URL has empty or invalid authority".into(),
        ));
    }

    let normalized_authority = normalize_authority(scheme, authority)?;
    let (raw_path, query) = match path_and_query.find('?') {
        Some(idx) => {
            let p = if idx == 0 {
                "/"
            } else {
                &path_and_query[..idx]
            };
            (p, Some(&path_and_query[idx..]))
        }
        None => (path_and_query, None),
    };

    let normalized_path = normalize_path(raw_path);
    let mut out = format!("{scheme}://{normalized_authority}{normalized_path}");
    if let Some(q) = query {
        out.push_str(q);
    }
    Ok(out)
}

/// Compute the default scope URL for a Service Worker script URL (`./` resolved
/// against `script_url`, i.e., up to and including the last `/`, without query
/// or fragment).
pub fn default_scope_for_script(script_url: &str) -> Result<String, SwError> {
    let normalized = normalize_scope_url(script_url)?;
    let without_query = match normalized.find('?') {
        Some(idx) => &normalized[..idx],
        None => normalized.as_str(),
    };
    let scheme_end = without_query.find("://").map_or(0, |i| i + 3);
    let last_slash = without_query[scheme_end..]
        .rfind('/')
        .map(|rel| scheme_end + rel)
        .ok_or_else(|| SwError::TypeError("script URL missing path".into()))?;
    Ok(without_query[..=last_slash].to_owned())
}

fn url_origin(normalized_url: &str) -> Option<&str> {
    let scheme_end = normalized_url.find("://")? + 3;
    let path_start = normalized_url[scheme_end..]
        .find('/')
        .map(|rel| scheme_end + rel)?;
    Some(&normalized_url[..path_start])
}

/// Secure Contexts §3.1 "potentially trustworthy origin" for a normalized
/// `scheme://host[:port]` origin: `https`, or a loopback host (`127.0.0.0/8`,
/// `[::1]`, `localhost` and its subdomains).
fn is_potentially_trustworthy_origin(origin: &str) -> bool {
    let Some((scheme, authority)) = origin.split_once("://") else {
        return false;
    };
    if scheme == "https" {
        return true;
    }
    let host = if authority.starts_with('[') {
        authority.split_inclusive(']').next().unwrap_or(authority)
    } else {
        authority
            .rsplit_once(':')
            .map_or(authority, |(host, _)| host)
    };
    if host == "[::1]" {
        return true;
    }
    let host = host.strip_suffix('.').unwrap_or(host);
    if host == "localhost" || host.ends_with(".localhost") {
        return true;
    }
    let octets: Vec<&str> = host.split('.').collect();
    octets.len() == 4
        && octets[0] == "127"
        && octets
            .iter()
            .all(|o| !o.is_empty() && o.parse::<u8>().is_ok())
}

fn normalize_origin_str(origin: &str) -> Result<String, SwError> {
    let normalized = normalize_scope_url(origin)?;
    url_origin(&normalized)
        .map(str::to_owned)
        .ok_or_else(|| SwError::SecurityError("invalid origin".into()))
}

fn normalize_authority(scheme: &str, authority: &str) -> Result<String, SwError> {
    let lower = authority.to_ascii_lowercase();
    if lower.starts_with('[') {
        // IPv6 literal, optionally followed by :port.
        let close = lower
            .find(']')
            .ok_or_else(|| SwError::TypeError("unclosed IPv6 host".into()))?;
        let host = &lower[..=close];
        let tail = &lower[close + 1..];
        if tail.is_empty() {
            return Ok(host.to_owned());
        }
        let port_str = tail
            .strip_prefix(':')
            .ok_or_else(|| SwError::TypeError("invalid port in authority".into()))?;
        let port: u16 = port_str
            .parse()
            .map_err(|_| SwError::TypeError("invalid port number".into()))?;
        if (scheme == "http" && port == 80) || (scheme == "https" && port == 443) {
            return Ok(host.to_owned());
        }
        return Ok(format!("{host}:{port}"));
    }

    match lower.rsplit_once(':') {
        Some((host, port_str)) if !host.is_empty() => {
            let port: u16 = port_str
                .parse()
                .map_err(|_| SwError::TypeError("invalid port number".into()))?;
            if (scheme == "http" && port == 80) || (scheme == "https" && port == 443) {
                Ok(host.to_owned())
            } else {
                Ok(format!("{host}:{port}"))
            }
        }
        _ => Ok(lower),
    }
}

fn normalize_path(raw_path: &str) -> String {
    let trailing_slash = raw_path.ends_with('/')
        || raw_path.ends_with("/.")
        || raw_path.ends_with("/..")
        || raw_path == "."
        || raw_path == "..";
    let mut segments: Vec<&str> = Vec::new();
    for seg in raw_path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            other => segments.push(other),
        }
    }
    if segments.is_empty() {
        return "/".to_owned();
    }
    let mut out = String::new();
    for seg in segments {
        out.push('/');
        out.push_str(seg);
    }
    if trailing_slash {
        out.push('/');
    }
    out
}

fn contains_encoded_slash_or_backslash(url: &str) -> bool {
    let bytes = url.as_bytes();
    for window in bytes.windows(3) {
        if window[0] == b'%'
            && (window[1..].eq_ignore_ascii_case(b"2f") || window[1..].eq_ignore_ascii_case(b"5c"))
        {
            return true;
        }
    }
    false
}

/// Partitioned Service Worker registration store.
#[derive(Debug)]
pub struct ServiceWorkerStore {
    dir: Option<PathBuf>,
    /// `StorageKey -> (normalized_scope_url -> ServiceWorkerRegistration)`
    registrations: BTreeMap<StorageKey, BTreeMap<String, ServiceWorkerRegistration>>,
    key_bytes: BTreeMap<StorageKey, usize>,
    total_bytes: usize,
    next_worker_id: u64,
}

impl Default for ServiceWorkerStore {
    fn default() -> Self {
        Self::new_in_memory()
    }
}

impl ServiceWorkerStore {
    /// Create a purely in-memory Service Worker registration store (ephemeral/private).
    pub fn new_in_memory() -> Self {
        Self {
            dir: None,
            registrations: BTreeMap::new(),
            key_bytes: BTreeMap::new(),
            total_bytes: 0,
            next_worker_id: 1,
        }
    }

    /// Open and recover persistent registrations under `<profile_dir>/sw`.
    pub(crate) fn open(
        profile_dir: &Path,
        quotas: Quotas,
    ) -> Result<(Self, Vec<Recovery>), ProfileError> {
        let sw_root = profile_dir.join("sw");
        let mut store = Self {
            dir: Some(sw_root.clone()),
            registrations: BTreeMap::new(),
            key_bytes: BTreeMap::new(),
            total_bytes: 0,
            next_worker_id: 1,
        };
        let mut recoveries = Vec::new();
        if !sw_root.exists() {
            return Ok((store, recoveries));
        }

        let mut key_dirs: Vec<PathBuf> = Vec::new();
        for entry in fs::read_dir(&sw_root).map_err(ProfileError::Io)? {
            let entry = entry.map_err(ProfileError::Io)?;
            let path = entry.path();
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                if name.contains(".corrupt-") {
                    continue;
                }
            }
            if path.is_dir() {
                key_dirs.push(path);
            }
        }
        key_dirs.sort();

        let max_file = quotas
            .idb_cache_per_key_bytes
            .min(quotas.total_bytes)
            .saturating_mul(2)
            .max(64 * 1024);

        for key_dir in key_dirs {
            remove_tmp_files(&key_dir);
            let dir_name = key_dir
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("sw")
                .to_owned();
            let file_path = key_dir.join(REGISTRATIONS_FILE);
            let label = format!("sw/{dir_name}/{REGISTRATIONS_FILE}");
            match read_versioned(&file_path, max_file) {
                Ok(None) => {
                    let _ = fs::remove_dir_all(&key_dir);
                }
                Ok(Some(payload)) => match decode_key_registrations(&payload) {
                    Ok((storage_key, regs)) => {
                        let mut used = 0usize;
                        let mut max_id = 0u64;
                        for reg in regs.values() {
                            used = used.saturating_add(reg.byte_cost());
                            for w in [&reg.installing, &reg.waiting, &reg.active]
                                .into_iter()
                                .flatten()
                            {
                                max_id = max_id.max(w.id);
                            }
                        }
                        let next_total = store.total_bytes.checked_add(used);
                        let over_quota = match next_total {
                            Some(t) => {
                                used > quotas.idb_cache_per_key_bytes || t > quotas.total_bytes
                            }
                            None => true,
                        };
                        if over_quota {
                            recoveries.push(quarantine_path(
                                &file_path,
                                &label,
                                "Service Worker store exceeds configured quota",
                            )?);
                        } else if !regs.is_empty() {
                            store.next_worker_id =
                                store.next_worker_id.max(max_id.saturating_add(1));
                            store.total_bytes += used;
                            store.key_bytes.insert(storage_key.clone(), used);
                            store.registrations.insert(storage_key, regs);
                        }
                    }
                    Err(err) => {
                        recoveries.push(quarantine_path(&file_path, &label, &err.to_string())?);
                    }
                },
                Err(FileError::NewerVersion(v)) => return Err(ProfileError::NewerFormat(v)),
                Err(FileError::Io(e)) => return Err(ProfileError::Io(e)),
                Err(err) => {
                    recoveries.push(quarantine_path(&file_path, &label, &err.to_string())?);
                }
            }
        }

        Ok((store, recoveries))
    }

    /// Bytes currently charged to Service Worker registrations for `key`.
    pub fn bytes_for(&self, key: &StorageKey) -> usize {
        self.key_bytes.get(key).copied().unwrap_or(0)
    }

    /// Total bytes charged to Service Worker registrations across all storage keys.
    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    /// Storage keys currently holding at least one registration.
    pub fn storage_keys(&self) -> Vec<StorageKey> {
        self.registrations
            .iter()
            .filter(|(_, regs)| !regs.is_empty())
            .map(|(k, _)| k.clone())
            .collect()
    }

    /// Register or update a Service Worker for `(key, scope)` per Service
    /// Workers §4.3.
    pub fn register(
        &mut self,
        key: &StorageKey,
        script_url: &str,
        options: RegistrationOptions,
        budget: QuotaBudget,
    ) -> Result<ServiceWorkerRegistration, SwError> {
        if contains_encoded_slash_or_backslash(script_url) {
            return Err(SwError::SecurityError(
                "Service Worker script URL cannot contain encoded '/' or '\\'".into(),
            ));
        }
        let norm_script = normalize_scope_url(script_url)?;
        let default_scope = default_scope_for_script(&norm_script)?;
        let norm_scope = match options.scope_url {
            Some(ref raw_scope) => {
                if contains_encoded_slash_or_backslash(raw_scope) {
                    return Err(SwError::SecurityError(
                        "Service Worker scope URL cannot contain encoded '/' or '\\'".into(),
                    ));
                }
                normalize_scope_url(raw_scope)?
            }
            None => default_scope.clone(),
        };

        // Origin checks: both script and scope must match storage_key's origin.
        let key_origin = normalize_origin_str(key.origin())?;
        let script_origin = url_origin(&norm_script)
            .ok_or_else(|| SwError::SecurityError("invalid script origin".into()))?;
        let scope_origin = url_origin(&norm_scope)
            .ok_or_else(|| SwError::SecurityError("invalid scope origin".into()))?;
        if script_origin != key_origin || scope_origin != key_origin {
            return Err(SwError::SecurityError(
                "Service Worker script and scope must share the storage key's origin".into(),
            ));
        }
        // Service Workers §4.2.1 [SecureContext], Register §3: a worker on a
        // plain `http:` origin would let a network attacker persist script
        // that intercepts the origin's later loads.
        if !is_potentially_trustworthy_origin(&key_origin) {
            return Err(SwError::SecurityError(
                "Service Workers need a secure context (https or localhost)".into(),
            ));
        }

        // Scope prefix check (respecting Service-Worker-Allowed when provided).
        let max_scope = match &options.service_worker_allowed {
            Some(allowed) => {
                let resolved = if allowed.starts_with('/') {
                    format!("{key_origin}{allowed}")
                } else {
                    allowed.clone()
                };
                let norm_allowed = normalize_scope_url(&resolved)?;
                if url_origin(&norm_allowed) != Some(key_origin.as_str()) {
                    return Err(SwError::SecurityError(
                        "Service-Worker-Allowed origin mismatch".into(),
                    ));
                }
                norm_allowed
            }
            None => default_scope,
        };
        if !norm_scope.starts_with(&max_scope) {
            return Err(SwError::SecurityError(format!(
                "scope '{norm_scope}' is outside allowed path '{max_scope}'"
            )));
        }

        let existing = self
            .registrations
            .get(key)
            .and_then(|regs| regs.get(&norm_scope))
            .cloned();

        // Check registration count cap for new registrations.
        if existing.is_none() {
            let count = self.registrations.get(key).map_or(0, BTreeMap::len);
            if count >= MAX_REGISTRATIONS_PER_KEY {
                return Err(SwError::QuotaExceeded);
            }
        }

        // If registration already exists with identical newest worker parameters
        // and is not unregistering, return it unchanged.
        if let Some(ref reg) = existing {
            let same_worker = reg.newest_worker().is_some_and(|w| {
                w.script_url == norm_script && w.script_type == options.script_type
            });
            if !reg.unregistering && same_worker && reg.update_via_cache == options.update_via_cache
            {
                return Ok(reg.clone());
            }
        }

        let old_cost = existing
            .as_ref()
            .map_or(0, ServiceWorkerRegistration::byte_cost);
        let worker_id = self.next_worker_id;
        let new_worker = ServiceWorkerRecord {
            id: worker_id,
            script_url: norm_script,
            script_type: options.script_type,
            state: ServiceWorkerState::Parsed,
            script_source: None,
        };

        let next_reg = match existing {
            Some(mut reg) => {
                reg.unregistering = false;
                reg.update_via_cache = options.update_via_cache;
                reg.installing = Some(new_worker);
                reg
            }
            None => ServiceWorkerRegistration {
                storage_key: key.clone(),
                scope_url: norm_scope.clone(),
                update_via_cache: options.update_via_cache,
                installing: Some(new_worker),
                waiting: None,
                active: None,
                unregistering: false,
                last_update_check_ms: None,
                navigation_preload_enabled: false,
                navigation_preload_header: DEFAULT_PRELOAD_HEADER.to_owned(),
            },
        };

        let new_cost = next_reg.byte_cost();
        let net_increase = new_cost.saturating_sub(old_cost);
        if net_increase > budget.per_key_room || net_increase > budget.total_room {
            return Err(SwError::QuotaExceeded);
        }

        self.next_worker_id = self.next_worker_id.saturating_add(1);
        self.apply_registration_update(key, norm_scope, Some(next_reg.clone()), old_cost)?;
        Ok(next_reg)
    }

    /// Transition the `installing` worker from `Parsed` to `Installing`,
    /// storing its fetched `script_source` (charging quota atomically).
    pub fn begin_install(
        &mut self,
        key: &StorageKey,
        scope_url: &str,
        script_source: Option<Vec<u8>>,
        budget: QuotaBudget,
    ) -> Result<ServiceWorkerRegistration, SwError> {
        let norm_scope = normalize_scope_url(scope_url)?;
        let mut reg = self.get_registration_cloned(key, &norm_scope)?;
        let old_cost = reg.byte_cost();
        let Some(worker) = reg.installing.as_mut() else {
            return Err(SwError::TypeError(
                "registration has no installing worker".into(),
            ));
        };
        if worker.state != ServiceWorkerState::Parsed {
            return Err(SwError::TypeError(
                "begin_install requires a worker in Parsed state".into(),
            ));
        }
        worker.state = ServiceWorkerState::Installing;
        worker.script_source = script_source;

        let new_cost = reg.byte_cost();
        let net_increase = new_cost.saturating_sub(old_cost);
        if net_increase > budget.per_key_room || net_increase > budget.total_room {
            return Err(SwError::QuotaExceeded);
        }

        self.apply_registration_update(key, norm_scope, Some(reg.clone()), old_cost)?;
        Ok(reg)
    }

    /// Complete installation of the `installing` worker.
    ///
    /// - If `succeeded` is `true`: transitions `Installing -> Installed` and
    ///   promotes it to `waiting` (replacing any previous waiting worker).
    /// - If `succeeded` is `false`: discards the failed worker (redundant) and
    ///   removes the registration if neither `waiting` nor `active` exists.
    ///   Returns `Ok(None)` if the registration was removed.
    pub fn finish_install(
        &mut self,
        key: &StorageKey,
        scope_url: &str,
        succeeded: bool,
    ) -> Result<Option<ServiceWorkerRegistration>, SwError> {
        let norm_scope = normalize_scope_url(scope_url)?;
        let mut reg = self.get_registration_cloned(key, &norm_scope)?;
        let old_cost = reg.byte_cost();
        let Some(mut worker) = reg.installing.take() else {
            return Err(SwError::TypeError(
                "registration has no installing worker".into(),
            ));
        };
        if worker.state != ServiceWorkerState::Installing {
            return Err(SwError::TypeError(
                "finish_install requires a worker in Installing state".into(),
            ));
        }

        if succeeded {
            worker.state = ServiceWorkerState::Installed;
            reg.waiting = Some(worker);
            self.apply_registration_update(key, norm_scope, Some(reg.clone()), old_cost)?;
            Ok(Some(reg))
        } else if reg.waiting.is_none() && reg.active.is_none() {
            self.apply_registration_update(key, norm_scope, None, old_cost)?;
            Ok(None)
        } else {
            self.apply_registration_update(key, norm_scope, Some(reg.clone()), old_cost)?;
            Ok(Some(reg))
        }
    }

    /// Transition the `waiting` worker from `Installed` to `Activating` and
    /// promote it into the `active` slot (replacing any prior active worker).
    pub fn begin_activate(
        &mut self,
        key: &StorageKey,
        scope_url: &str,
    ) -> Result<ServiceWorkerRegistration, SwError> {
        let norm_scope = normalize_scope_url(scope_url)?;
        let mut reg = self.get_registration_cloned(key, &norm_scope)?;
        let old_cost = reg.byte_cost();
        let Some(mut worker) = reg.waiting.take() else {
            return Err(SwError::TypeError(
                "registration has no waiting worker".into(),
            ));
        };
        if worker.state != ServiceWorkerState::Installed {
            return Err(SwError::TypeError(
                "begin_activate requires a worker in Installed state".into(),
            ));
        }
        worker.state = ServiceWorkerState::Activating;
        reg.active = Some(worker);
        self.apply_registration_update(key, norm_scope, Some(reg.clone()), old_cost)?;
        Ok(reg)
    }

    /// Complete activation of the `active` worker (`Activating -> Activated`).
    ///
    /// If `succeeded` is `false`, clears `active` and removes the registration
    /// if no other worker remains.
    pub fn finish_activate(
        &mut self,
        key: &StorageKey,
        scope_url: &str,
        succeeded: bool,
    ) -> Result<Option<ServiceWorkerRegistration>, SwError> {
        let norm_scope = normalize_scope_url(scope_url)?;
        let mut reg = self.get_registration_cloned(key, &norm_scope)?;
        let old_cost = reg.byte_cost();
        let Some(worker) = reg.active.as_mut() else {
            return Err(SwError::TypeError(
                "registration has no active worker".into(),
            ));
        };
        if worker.state != ServiceWorkerState::Activating {
            return Err(SwError::TypeError(
                "finish_activate requires a worker in Activating state".into(),
            ));
        }
        if succeeded {
            worker.state = ServiceWorkerState::Activated;
            self.apply_registration_update(key, norm_scope, Some(reg.clone()), old_cost)?;
            Ok(Some(reg))
        } else {
            reg.active = None;
            if reg.installing.is_none() && reg.waiting.is_none() {
                self.apply_registration_update(key, norm_scope, None, old_cost)?;
                Ok(None)
            } else {
                self.apply_registration_update(key, norm_scope, Some(reg.clone()), old_cost)?;
                Ok(Some(reg))
            }
        }
    }

    /// Perform an update check (`ServiceWorkerRegistration.update()`).
    ///
    /// Compares `fetched_script_source` byte-for-byte against the current newest
    /// worker's cached script source. Returns `(registration, updated)`:
    /// - `updated == false` when `fetched_script_source` matches byte-for-byte
    ///   (only `last_update_check_ms` is updated).
    /// - `updated == true` when the script changed (or no previous source was
    ///   cached), staging a new `Parsed` worker in `installing`.
    pub fn update(
        &mut self,
        key: &StorageKey,
        scope_url: &str,
        fetched_script_source: Option<Vec<u8>>,
        now_ms: u64,
        budget: QuotaBudget,
    ) -> Result<(ServiceWorkerRegistration, bool), SwError> {
        let norm_scope = normalize_scope_url(scope_url)?;
        let mut reg = self.get_registration_cloned(key, &norm_scope)?;
        let old_cost = reg.byte_cost();
        reg.last_update_check_ms = Some(now_ms);

        let Some(newest) = reg.newest_worker().cloned() else {
            return Err(SwError::TypeError(
                "cannot update registration with no worker".into(),
            ));
        };

        let byte_identical = match (&newest.script_source, &fetched_script_source) {
            (Some(old), Some(new)) => old == new,
            _ => false,
        };
        if byte_identical {
            self.apply_registration_update(key, norm_scope, Some(reg.clone()), old_cost)?;
            return Ok((reg, false));
        }

        let new_worker = ServiceWorkerRecord {
            id: self.next_worker_id,
            script_url: newest.script_url,
            script_type: newest.script_type,
            state: ServiceWorkerState::Parsed,
            script_source: fetched_script_source,
        };
        reg.installing = Some(new_worker);
        let new_cost = reg.byte_cost();
        let net_increase = new_cost.saturating_sub(old_cost);
        if net_increase > budget.per_key_room || net_increase > budget.total_room {
            return Err(SwError::QuotaExceeded);
        }

        self.next_worker_id = self.next_worker_id.saturating_add(1);
        self.apply_registration_update(key, norm_scope, Some(reg.clone()), old_cost)?;
        Ok((reg, true))
    }

    /// Update navigation preload settings on an existing registration.
    pub fn set_navigation_preload(
        &mut self,
        key: &StorageKey,
        scope_url: &str,
        enabled: bool,
        header_value: Option<String>,
        budget: QuotaBudget,
    ) -> Result<ServiceWorkerRegistration, SwError> {
        let norm_scope = normalize_scope_url(scope_url)?;
        let mut reg = self.get_registration_cloned(key, &norm_scope)?;
        let old_cost = reg.byte_cost();
        reg.navigation_preload_enabled = enabled;
        if let Some(header) = header_value {
            if header.chars().any(char::is_control) {
                return Err(SwError::TypeError(
                    "invalid NavigationPreload header value".into(),
                ));
            }
            reg.navigation_preload_header = header;
        }
        let new_cost = reg.byte_cost();
        let net_increase = new_cost.saturating_sub(old_cost);
        if net_increase > budget.per_key_room || net_increase > budget.total_room {
            return Err(SwError::QuotaExceeded);
        }
        self.apply_registration_update(key, norm_scope, Some(reg.clone()), old_cost)?;
        Ok(reg)
    }

    /// Mark a registration as `unregistering` (when controlled clients are still
    /// open). It will no longer match new clients in [`Self::match_registration`].
    pub fn mark_unregistering(
        &mut self,
        key: &StorageKey,
        scope_url: &str,
    ) -> Result<bool, SwError> {
        let norm_scope = normalize_scope_url(scope_url)?;
        let Ok(mut reg) = self.get_registration_cloned(key, &norm_scope) else {
            return Ok(false);
        };
        let old_cost = reg.byte_cost();
        reg.unregistering = true;
        self.apply_registration_update(key, norm_scope, Some(reg), old_cost)?;
        Ok(true)
    }

    /// Immediately unregister and remove a registration (`ServiceWorkerRegistration.unregister()`),
    /// returning `true` if a registration existed and was removed.
    pub fn unregister(&mut self, key: &StorageKey, scope_url: &str) -> Result<bool, SwError> {
        let norm_scope = normalize_scope_url(scope_url)?;
        let Ok(reg) = self.get_registration_cloned(key, &norm_scope) else {
            return Ok(false);
        };
        let old_cost = reg.byte_cost();
        self.apply_registration_update(key, norm_scope, None, old_cost)?;
        Ok(true)
    }

    /// Look up the registration with exact normalized scope URL under `key`.
    pub fn get_registration(
        &self,
        key: &StorageKey,
        scope_url: &str,
    ) -> Option<&ServiceWorkerRegistration> {
        let norm_scope = normalize_scope_url(scope_url).ok()?;
        self.registrations
            .get(key)
            .and_then(|regs| regs.get(&norm_scope))
    }

    /// Return all registrations for `key` (in deterministic scope URL order).
    pub fn get_registrations(&self, key: &StorageKey) -> Vec<&ServiceWorkerRegistration> {
        self.registrations
            .get(key)
            .map(|regs| regs.values().collect())
            .unwrap_or_default()
    }

    /// Service Workers §4.5 "Match Service Worker Registration":
    /// find the non-unregistering registration for `key` whose normalized
    /// `scope_url` is the longest string prefix of the normalized `client_url`.
    pub fn match_registration(
        &self,
        key: &StorageKey,
        client_url: &str,
    ) -> Option<&ServiceWorkerRegistration> {
        let norm_client = normalize_scope_url(client_url).ok()?;
        let regs = self.registrations.get(key)?;
        let mut best: Option<&ServiceWorkerRegistration> = None;
        for reg in regs.values() {
            if reg.unregistering {
                continue;
            }
            if norm_client.starts_with(&reg.scope_url) {
                let is_longer = best.is_none_or(|b| reg.scope_url.len() > b.scope_url.len());
                if is_longer {
                    best = Some(reg);
                }
            }
        }
        best
    }

    /// Purge all Service Worker registrations for `key`.
    pub(crate) fn clear_storage_key(&mut self, key: &StorageKey) -> Result<bool, ProfileError> {
        let had = self
            .registrations
            .remove(key)
            .is_some_and(|regs| !regs.is_empty());
        if let Some(freed) = self.key_bytes.remove(key) {
            self.total_bytes = self.total_bytes.saturating_sub(freed);
        }
        if let Some(root) = &self.dir {
            let key_dir = key_dir_for(root, key);
            if key_dir.exists() {
                fs::remove_dir_all(&key_dir).map_err(ProfileError::Io)?;
                sync_dir(root);
            }
        }
        Ok(had)
    }

    fn get_registration_cloned(
        &self,
        key: &StorageKey,
        norm_scope: &str,
    ) -> Result<ServiceWorkerRegistration, SwError> {
        self.registrations
            .get(key)
            .and_then(|regs| regs.get(norm_scope))
            .cloned()
            .ok_or_else(|| SwError::NotFound("Service Worker registration not found".into()))
    }

    fn apply_registration_update(
        &mut self,
        key: &StorageKey,
        norm_scope: String,
        updated: Option<ServiceWorkerRegistration>,
        old_cost: usize,
    ) -> Result<(), SwError> {
        let new_cost = updated
            .as_ref()
            .map_or(0, ServiceWorkerRegistration::byte_cost);
        match updated {
            Some(reg) => {
                self.registrations
                    .entry(key.clone())
                    .or_default()
                    .insert(norm_scope, reg);
            }
            None => {
                if let Some(regs) = self.registrations.get_mut(key) {
                    regs.remove(&norm_scope);
                    if regs.is_empty() {
                        self.registrations.remove(key);
                    }
                }
            }
        }

        let kb = self.key_bytes.entry(key.clone()).or_insert(0);
        *kb = kb.saturating_sub(old_cost).saturating_add(new_cost);
        if *kb == 0 {
            self.key_bytes.remove(key);
        }
        self.total_bytes = self
            .total_bytes
            .saturating_sub(old_cost)
            .saturating_add(new_cost);

        self.persist_key(key)?;
        Ok(())
    }

    fn persist_key(&self, key: &StorageKey) -> Result<(), SwError> {
        let Some(root) = &self.dir else {
            return Ok(());
        };
        let key_dir = key_dir_for(root, key);
        match self.registrations.get(key) {
            Some(regs) if !regs.is_empty() => {
                fs::create_dir_all(&key_dir).map_err(|e| SwError::Io(e.to_string()))?;
                let payload = encode_key_registrations(key, regs);
                write_atomic(&key_dir, REGISTRATIONS_FILE, &payload)
                    .map_err(|e| SwError::Io(e.to_string()))?;
            }
            _ => {
                if key_dir.exists() {
                    fs::remove_dir_all(&key_dir).map_err(|e| SwError::Io(e.to_string()))?;
                    sync_dir(root);
                }
            }
        }
        Ok(())
    }
}

fn key_dir_for(sw_root: &Path, key: &StorageKey) -> PathBuf {
    sw_root.join(hex_hash(key.encode().as_bytes()))
}

fn encode_worker_opt(out: &mut Vec<u8>, worker: Option<&ServiceWorkerRecord>) {
    match worker {
        None => put_bool(out, false),
        Some(w) => {
            put_bool(out, true);
            put_u64(out, w.id);
            put_utf8(out, &w.script_url);
            put_u8(out, w.script_type.to_u8());
            put_u8(out, w.state.to_u8());
            match &w.script_source {
                None => put_bool(out, false),
                Some(src) => {
                    put_bool(out, true);
                    put_bytes(out, src);
                }
            }
        }
    }
}

fn decode_worker_opt(reader: &mut Reader<'_>) -> Result<Option<ServiceWorkerRecord>, FileError> {
    if !reader.bool()? {
        return Ok(None);
    }
    let id = reader.u64()?;
    let script_url = reader.utf8()?.to_owned();
    let script_type = WorkerType::from_u8(reader.u8()?)?;
    let state = ServiceWorkerState::from_u8(reader.u8()?)?;
    let script_source = if reader.bool()? {
        Some(reader.bytes()?.to_vec())
    } else {
        None
    };
    Ok(Some(ServiceWorkerRecord {
        id,
        script_url,
        script_type,
        state,
        script_source,
    }))
}

fn encode_key_registrations(
    key: &StorageKey,
    regs: &BTreeMap<String, ServiceWorkerRegistration>,
) -> Vec<u8> {
    let mut out = Vec::new();
    put_utf8(&mut out, &key.encode());
    put_u32(&mut out, regs.len());
    for reg in regs.values() {
        put_utf8(&mut out, &reg.scope_url);
        put_u8(&mut out, reg.update_via_cache.to_u8());
        encode_worker_opt(&mut out, reg.installing.as_ref());
        encode_worker_opt(&mut out, reg.waiting.as_ref());
        encode_worker_opt(&mut out, reg.active.as_ref());
        put_bool(&mut out, reg.unregistering);
        match reg.last_update_check_ms {
            None => put_bool(&mut out, false),
            Some(ms) => {
                put_bool(&mut out, true);
                put_u64(&mut out, ms);
            }
        }
        put_bool(&mut out, reg.navigation_preload_enabled);
        put_utf8(&mut out, &reg.navigation_preload_header);
    }
    out
}

fn decode_key_registrations(
    bytes: &[u8],
) -> Result<(StorageKey, BTreeMap<String, ServiceWorkerRegistration>), FileError> {
    let mut reader = Reader::new(bytes);
    let storage_key = StorageKey::decode(reader.utf8()?).ok_or(FileError::Corrupt)?;
    let count = reader.count(16)?;
    if count > MAX_REGISTRATIONS_PER_KEY {
        return Err(FileError::TooLarge);
    }
    let mut regs = BTreeMap::new();
    for _ in 0..count {
        let scope_url = reader.utf8()?.to_owned();
        let update_via_cache = UpdateViaCacheMode::from_u8(reader.u8()?)?;
        let installing = decode_worker_opt(&mut reader)?;
        let waiting = decode_worker_opt(&mut reader)?;
        let active = decode_worker_opt(&mut reader)?;
        let unregistering = reader.bool()?;
        let last_update_check_ms = if reader.bool()? {
            Some(reader.u64()?)
        } else {
            None
        };
        let navigation_preload_enabled = reader.bool()?;
        let navigation_preload_header = reader.utf8()?.to_owned();

        let reg = ServiceWorkerRegistration {
            storage_key: storage_key.clone(),
            scope_url: scope_url.clone(),
            update_via_cache,
            installing,
            waiting,
            active,
            unregistering,
            last_update_check_ms,
            navigation_preload_enabled,
            navigation_preload_header,
        };
        if regs.insert(scope_url, reg).is_some() {
            return Err(FileError::Corrupt);
        }
    }
    if !reader.is_empty() {
        return Err(FileError::Corrupt);
    }
    Ok((storage_key, regs))
}

fn remove_tmp_files(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() {
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                if name.ends_with(".tmp") {
                    let _ = fs::remove_file(&path);
                }
            }
        }
    }
}
