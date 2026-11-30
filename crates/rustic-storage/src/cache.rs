//! W3C Service Workers §5 Cache API storage engine (`CacheStorage` and `Cache`).
//!
//! Partitioned by [`StorageKey`] with exact quota accounting, `Vary` header and
//! [`CacheQueryOptions`] matching, atomic `RUSTICPF` v1 persistence for
//! persistent profiles, and zero-disk in-memory operation for ephemeral and
//! private profiles.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use crate::file::{
    FileError, Reader, hex_hash, put_bytes, put_u8, put_u16, put_u32, put_utf8, put_utf16,
    read_versioned, sync_dir, write_atomic,
};
use crate::idb::QuotaBudget;
use crate::key::StorageKey;
use crate::profile::{ProfileError, Quotas, Recovery, quarantine_path};

const CACHES_FILE: &str = "caches";
const MAX_CACHES_PER_KEY: usize = 256;

/// Why a Cache API operation failed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CacheError {
    /// Invalid request/response for Cache API (`TypeError` in script):
    /// unsupported URL scheme, non-GET method on `put`, status 206, or `Vary: *`.
    TypeError(String),
    /// Named cache does not exist.
    NotFound(String),
    /// The write would exceed per-key or total profile storage quotas
    /// (`QuotaExceededError` in script).
    QuotaExceeded,
    /// Underlying persistence I/O failed.
    Io(String),
}

impl fmt::Display for CacheError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TypeError(msg) => write!(f, "TypeError: {msg}"),
            Self::NotFound(msg) => write!(f, "NotFoundError: {msg}"),
            Self::QuotaExceeded => f.write_str("QuotaExceededError: storage quota exceeded"),
            Self::Io(msg) => write!(f, "Cache API I/O error: {msg}"),
        }
    }
}

impl std::error::Error for CacheError {}

/// Fetch response type stored in a [`CacheResponse`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CacheResponseType {
    /// Same-origin basic response.
    #[default]
    Basic,
    /// CORS-filtered response.
    Cors,
    /// Synthetic / default response (e.g. `new Response(...)`).
    Default,
    /// Network error response.
    Error,
    /// No-CORS opaque response.
    Opaque,
    /// Manual-redirect opaque-redirect response.
    OpaqueRedirect,
}

impl CacheResponseType {
    fn to_u8(self) -> u8 {
        match self {
            Self::Basic => 0,
            Self::Cors => 1,
            Self::Default => 2,
            Self::Error => 3,
            Self::Opaque => 4,
            Self::OpaqueRedirect => 5,
        }
    }

    fn from_u8(tag: u8) -> Result<Self, FileError> {
        match tag {
            0 => Ok(Self::Basic),
            1 => Ok(Self::Cors),
            2 => Ok(Self::Default),
            3 => Ok(Self::Error),
            4 => Ok(Self::Opaque),
            5 => Ok(Self::OpaqueRedirect),
            _ => Err(FileError::Corrupt),
        }
    }
}

/// Owned HTTP request record stored or queried in a [`CacheEngine`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CacheRequest {
    /// Serialized request URL.
    pub url: String,
    /// HTTP method (matched ASCII case-insensitively; default `"GET"`).
    pub method: String,
    /// Request header `(name, value)` pairs.
    pub headers: Vec<(String, String)>,
}

impl CacheRequest {
    /// Construct a `GET` request with no headers.
    pub fn get(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            method: "GET".to_owned(),
            headers: Vec::new(),
        }
    }

    /// Construct a request with an explicit method and headers.
    pub fn new(
        url: impl Into<String>,
        method: impl Into<String>,
        headers: Vec<(String, String)>,
    ) -> Self {
        Self {
            url: url.into(),
            method: method.into(),
            headers,
        }
    }
}

/// Owned HTTP response record stored in a [`CacheEngine`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CacheResponse {
    /// Serialized response URL (may be empty for synthetic responses).
    pub url: String,
    /// HTTP status code (e.g. `200`).
    pub status: u16,
    /// HTTP status reason phrase (e.g. `"OK"`).
    pub status_text: String,
    /// Response header `(name, value)` pairs.
    pub headers: Vec<(String, String)>,
    /// Response body bytes.
    pub body: Vec<u8>,
    /// Fetch response type.
    pub response_type: CacheResponseType,
}

impl CacheResponse {
    /// Construct a `200 OK` basic response with the given body bytes.
    pub fn ok(body: Vec<u8>) -> Self {
        Self {
            url: String::new(),
            status: 200,
            status_text: "OK".to_owned(),
            headers: Vec::new(),
            body,
            response_type: CacheResponseType::Basic,
        }
    }
}

/// Service Workers §5.3/§5.4 `CacheQueryOptions` / `MultiCacheQueryOptions`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CacheQueryOptions {
    /// Ignore the URL `?query` string when matching requests.
    pub ignore_search: bool,
    /// Ignore the HTTP method when matching requests (otherwise non-GET never matches).
    pub ignore_method: bool,
    /// Ignore the cached response's `Vary` header when matching requests.
    pub ignore_vary: bool,
    /// Optional cache name filter for `CacheStorage.match` (UTF-16 DOMString).
    pub cache_name: Option<Vec<u16>>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct CacheEntry {
    request: CacheRequest,
    response: CacheResponse,
    bytes: usize,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct NamedCache {
    name: Vec<u16>,
    entries: Vec<CacheEntry>,
    bytes: usize,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct KeyCacheBucket {
    /// Caches in creation order (SW spec §5.5 `CacheStorage.keys` order).
    caches: Vec<NamedCache>,
    bytes: usize,
}

impl KeyCacheBucket {
    fn find(&self, name: &[u16]) -> Option<&NamedCache> {
        self.caches.iter().find(|c| c.name.as_slice() == name)
    }

    fn find_mut(&mut self, name: &[u16]) -> Option<&mut NamedCache> {
        self.caches.iter_mut().find(|c| c.name.as_slice() == name)
    }

    fn recount(&mut self) -> usize {
        let mut total = 0usize;
        for cache in &mut self.caches {
            let mut cache_bytes = cache.name.len().saturating_mul(2);
            for entry in &mut cache.entries {
                entry.bytes = entry_cost(&entry.request, &entry.response);
                cache_bytes = cache_bytes.saturating_add(entry.bytes);
            }
            cache.bytes = cache_bytes;
            total = total.saturating_add(cache_bytes);
        }
        self.bytes = total;
        total
    }
}

/// Exact quota byte cost of one cached `(request, response)` pair.
pub fn entry_cost(request: &CacheRequest, response: &CacheResponse) -> usize {
    let mut total = request.url.len().saturating_add(request.method.len());
    for (k, v) in &request.headers {
        total = total.saturating_add(k.len()).saturating_add(v.len());
    }
    total = total
        .saturating_add(response.url.len())
        .saturating_add(response.status_text.len())
        .saturating_add(response.body.len());
    for (k, v) in &response.headers {
        total = total.saturating_add(k.len()).saturating_add(v.len());
    }
    total
}

/// Partitioned Cache API storage engine (`CacheStorage` per [`StorageKey`]).
#[derive(Debug)]
pub struct CacheEngine {
    dir: Option<PathBuf>,
    buckets: BTreeMap<StorageKey, KeyCacheBucket>,
    total_bytes: usize,
}

impl Default for CacheEngine {
    fn default() -> Self {
        Self::new_in_memory()
    }
}

impl CacheEngine {
    /// Create a purely in-memory Cache API engine (used by ephemeral/private profiles).
    pub fn new_in_memory() -> Self {
        Self {
            dir: None,
            buckets: BTreeMap::new(),
            total_bytes: 0,
        }
    }

    /// Open and recover persistent caches under `<profile_dir>/cache`.
    pub(crate) fn open(
        profile_dir: &Path,
        quotas: Quotas,
    ) -> Result<(Self, Vec<Recovery>), ProfileError> {
        let cache_root = profile_dir.join("cache");
        let mut engine = Self {
            dir: Some(cache_root.clone()),
            buckets: BTreeMap::new(),
            total_bytes: 0,
        };
        let mut recoveries = Vec::new();
        if !cache_root.exists() {
            return Ok((engine, recoveries));
        }

        let mut key_dirs: Vec<PathBuf> = Vec::new();
        for entry in fs::read_dir(&cache_root).map_err(ProfileError::Io)? {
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
                .unwrap_or("cache")
                .to_owned();
            let file_path = key_dir.join(CACHES_FILE);
            let label = format!("cache/{dir_name}/{CACHES_FILE}");
            match read_versioned(&file_path, max_file) {
                Ok(None) => {
                    let _ = fs::remove_dir_all(&key_dir);
                }
                Ok(Some(payload)) => match decode_bucket(&payload) {
                    Ok((storage_key, mut bucket)) => {
                        let used = bucket.recount();
                        let next_total = engine.total_bytes.checked_add(used);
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
                                "Cache API store exceeds configured quota",
                            )?);
                        } else if !bucket.caches.is_empty() {
                            engine.total_bytes += used;
                            engine.buckets.insert(storage_key, bucket);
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

        Ok((engine, recoveries))
    }

    /// Bytes currently charged to Cache API for `key`.
    pub fn bytes_for(&self, key: &StorageKey) -> usize {
        self.buckets.get(key).map_or(0, |b| b.bytes)
    }

    /// Total bytes charged to Cache API across all storage keys.
    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    /// Storage keys currently holding at least one cache.
    pub fn storage_keys(&self) -> Vec<StorageKey> {
        self.buckets
            .iter()
            .filter(|(_, b)| !b.caches.is_empty())
            .map(|(k, _)| k.clone())
            .collect()
    }

    /// `CacheStorage.open(cacheName)`: open an existing cache or create a new one.
    pub fn open_cache(
        &mut self,
        key: &StorageKey,
        cache_name: Vec<u16>,
        budget: QuotaBudget,
    ) -> Result<(), CacheError> {
        let already_exists = self
            .buckets
            .get(key)
            .is_some_and(|b| b.find(&cache_name).is_some());
        if already_exists {
            return Ok(());
        }
        let cache_count = self.buckets.get(key).map_or(0, |b| b.caches.len());
        if cache_count >= MAX_CACHES_PER_KEY {
            return Err(CacheError::QuotaExceeded);
        }
        let name_cost = cache_name
            .len()
            .checked_mul(2)
            .ok_or(CacheError::QuotaExceeded)?;
        if name_cost > budget.per_key_room || name_cost > budget.total_room {
            return Err(CacheError::QuotaExceeded);
        }

        let bucket = self.buckets.entry(key.clone()).or_default();
        bucket.caches.push(NamedCache {
            name: cache_name,
            entries: Vec::new(),
            bytes: name_cost,
        });
        bucket.bytes = bucket.bytes.saturating_add(name_cost);
        self.total_bytes = self.total_bytes.saturating_add(name_cost);
        self.persist_key(key)?;
        Ok(())
    }

    /// `CacheStorage.has(cacheName)`: whether `cache_name` exists under `key`.
    pub fn has_cache(&self, key: &StorageKey, cache_name: &[u16]) -> bool {
        self.buckets
            .get(key)
            .is_some_and(|b| b.find(cache_name).is_some())
    }

    /// `CacheStorage.delete(cacheName)`: delete `cache_name` and return whether it existed.
    pub fn delete_cache(
        &mut self,
        key: &StorageKey,
        cache_name: &[u16],
    ) -> Result<bool, CacheError> {
        let Some(bucket) = self.buckets.get_mut(key) else {
            return Ok(false);
        };
        let Some(pos) = bucket
            .caches
            .iter()
            .position(|c| c.name.as_slice() == cache_name)
        else {
            return Ok(false);
        };
        let removed = bucket.caches.remove(pos);
        bucket.bytes = bucket.bytes.saturating_sub(removed.bytes);
        self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
        let empty = bucket.caches.is_empty();
        if empty {
            self.buckets.remove(key);
        }
        self.persist_key(key)?;
        Ok(true)
    }

    /// `CacheStorage.keys()`: cache names for `key` in creation order.
    pub fn list_caches(&self, key: &StorageKey) -> Vec<Vec<u16>> {
        self.buckets
            .get(key)
            .map(|b| b.caches.iter().map(|c| c.name.clone()).collect())
            .unwrap_or_default()
    }

    /// `CacheStorage.match(request, options)`: search `options.cache_name` (if set)
    /// or all caches for `key` in creation order and return the first matching response.
    pub fn match_storage(
        &self,
        key: &StorageKey,
        request: &CacheRequest,
        options: &CacheQueryOptions,
    ) -> Option<CacheResponse> {
        let bucket = self.buckets.get(key)?;
        if let Some(target_name) = &options.cache_name {
            let cache = bucket.find(target_name)?;
            return find_matching_response(cache, request, options);
        }
        for cache in &bucket.caches {
            if let Some(resp) = find_matching_response(cache, request, options) {
                return Some(resp);
            }
        }
        None
    }

    /// `Cache.match(request, options)`: return the first matching response in `cache_name`.
    pub fn cache_match(
        &self,
        key: &StorageKey,
        cache_name: &[u16],
        request: &CacheRequest,
        options: &CacheQueryOptions,
    ) -> Result<Option<CacheResponse>, CacheError> {
        let cache = self.get_cache(key, cache_name)?;
        Ok(find_matching_response(cache, request, options))
    }

    /// `Cache.matchAll(request?, options)`: return all matching responses in `cache_name`
    /// in insertion order (or all responses when `request` is `None`).
    pub fn cache_match_all(
        &self,
        key: &StorageKey,
        cache_name: &[u16],
        request: Option<&CacheRequest>,
        options: &CacheQueryOptions,
    ) -> Result<Vec<CacheResponse>, CacheError> {
        let cache = self.get_cache(key, cache_name)?;
        match request {
            None => Ok(cache.entries.iter().map(|e| e.response.clone()).collect()),
            Some(req) => {
                if !options.ignore_method && !req.method.eq_ignore_ascii_case("GET") {
                    return Ok(Vec::new());
                }
                Ok(cache
                    .entries
                    .iter()
                    .filter(|entry| request_matches_cached_item(req, entry, options))
                    .map(|entry| entry.response.clone())
                    .collect())
            }
        }
    }

    /// `Cache.keys(request?, options)`: return all matching requests in `cache_name`
    /// in insertion order (or all requests when `request` is `None`).
    pub fn cache_keys(
        &self,
        key: &StorageKey,
        cache_name: &[u16],
        request: Option<&CacheRequest>,
        options: &CacheQueryOptions,
    ) -> Result<Vec<CacheRequest>, CacheError> {
        let cache = self.get_cache(key, cache_name)?;
        match request {
            None => Ok(cache.entries.iter().map(|e| e.request.clone()).collect()),
            Some(req) => {
                if !options.ignore_method && !req.method.eq_ignore_ascii_case("GET") {
                    return Ok(Vec::new());
                }
                Ok(cache
                    .entries
                    .iter()
                    .filter(|entry| request_matches_cached_item(req, entry, options))
                    .map(|entry| entry.request.clone())
                    .collect())
            }
        }
    }

    /// `Cache.put(request, response)`: validate per Service Workers §5.4.4,
    /// check quota atomically before mutating, replace matching entries, and
    /// persist durably.
    pub fn cache_put(
        &mut self,
        key: &StorageKey,
        cache_name: &[u16],
        request: CacheRequest,
        response: CacheResponse,
        budget: QuotaBudget,
    ) -> Result<(), CacheError> {
        validate_put(&request, &response)?;

        let new_bytes = entry_cost(&request, &response);
        let default_opts = CacheQueryOptions::default();

        // Validate cache existence and calculate net byte delta before mutating anything.
        let freed_bytes = {
            let cache = self.get_cache(key, cache_name)?;
            let mut freed = 0usize;
            for existing in &cache.entries {
                if request_matches_cached_item(&request, existing, &default_opts) {
                    freed = freed.saturating_add(existing.bytes);
                }
            }
            freed
        };

        let net_increase = new_bytes.saturating_sub(freed_bytes);
        if net_increase > budget.per_key_room || net_increase > budget.total_room {
            return Err(CacheError::QuotaExceeded);
        }

        // Apply replacement atomically.
        let bucket = self
            .buckets
            .get_mut(key)
            .ok_or_else(|| CacheError::NotFound("cache does not exist".into()))?;
        let old_bucket_bytes = bucket.bytes;
        let cache = bucket
            .find_mut(cache_name)
            .ok_or_else(|| CacheError::NotFound("cache does not exist".into()))?;

        cache
            .entries
            .retain(|existing| !request_matches_cached_item(&request, existing, &default_opts));
        cache.entries.push(CacheEntry {
            request,
            response,
            bytes: new_bytes,
        });
        cache.bytes = cache
            .bytes
            .saturating_sub(freed_bytes)
            .saturating_add(new_bytes);
        bucket.bytes = bucket
            .bytes
            .saturating_sub(freed_bytes)
            .saturating_add(new_bytes);
        self.total_bytes = self
            .total_bytes
            .saturating_sub(old_bucket_bytes)
            .saturating_add(bucket.bytes);

        self.persist_key(key)?;
        Ok(())
    }

    /// `Cache.delete(request, options)`: remove all entries matching `request`
    /// under `options`, returning `true` if at least one entry was deleted.
    pub fn cache_delete(
        &mut self,
        key: &StorageKey,
        cache_name: &[u16],
        request: &CacheRequest,
        options: &CacheQueryOptions,
    ) -> Result<bool, CacheError> {
        if !options.ignore_method && !request.method.eq_ignore_ascii_case("GET") {
            let _ = self.get_cache(key, cache_name)?;
            return Ok(false);
        }

        let bucket = self
            .buckets
            .get_mut(key)
            .ok_or_else(|| CacheError::NotFound("cache does not exist".into()))?;
        let cache = bucket
            .find_mut(cache_name)
            .ok_or_else(|| CacheError::NotFound("cache does not exist".into()))?;

        let mut freed = 0usize;
        let before_len = cache.entries.len();
        cache.entries.retain(|existing| {
            if request_matches_cached_item(request, existing, options) {
                freed = freed.saturating_add(existing.bytes);
                false
            } else {
                true
            }
        });
        let deleted = cache.entries.len() < before_len;
        if deleted {
            cache.bytes = cache.bytes.saturating_sub(freed);
            bucket.bytes = bucket.bytes.saturating_sub(freed);
            self.total_bytes = self.total_bytes.saturating_sub(freed);
            self.persist_key(key)?;
        }
        Ok(deleted)
    }

    /// Purge all caches for `key`, returning whether anything existed.
    pub(crate) fn clear_storage_key(&mut self, key: &StorageKey) -> Result<bool, ProfileError> {
        let removed = self.buckets.remove(key);
        let had_data = removed.is_some();
        if let Some(bucket) = removed {
            self.total_bytes = self.total_bytes.saturating_sub(bucket.bytes);
        }
        if let Some(root) = &self.dir {
            let key_dir = key_dir_for(root, key);
            if key_dir.exists() {
                fs::remove_dir_all(&key_dir).map_err(ProfileError::Io)?;
                sync_dir(root);
            }
        }
        Ok(had_data)
    }

    fn get_cache(&self, key: &StorageKey, cache_name: &[u16]) -> Result<&NamedCache, CacheError> {
        self.buckets
            .get(key)
            .and_then(|b| b.find(cache_name))
            .ok_or_else(|| CacheError::NotFound("cache does not exist".into()))
    }

    fn persist_key(&self, key: &StorageKey) -> Result<(), CacheError> {
        let Some(root) = &self.dir else {
            return Ok(());
        };
        let key_dir = key_dir_for(root, key);
        match self.buckets.get(key) {
            Some(bucket) if !bucket.caches.is_empty() => {
                fs::create_dir_all(&key_dir).map_err(|e| CacheError::Io(e.to_string()))?;
                let payload = encode_bucket(key, bucket);
                write_atomic(&key_dir, CACHES_FILE, &payload)
                    .map_err(|e| CacheError::Io(e.to_string()))?;
            }
            _ => {
                if key_dir.exists() {
                    fs::remove_dir_all(&key_dir).map_err(|e| CacheError::Io(e.to_string()))?;
                    sync_dir(root);
                }
            }
        }
        Ok(())
    }
}

fn validate_put(request: &CacheRequest, response: &CacheResponse) -> Result<(), CacheError> {
    if !has_http_or_https_scheme(&request.url) {
        return Err(CacheError::TypeError(
            "Cache.put only supports http and https URLs".into(),
        ));
    }
    if !request.method.eq_ignore_ascii_case("GET") {
        return Err(CacheError::TypeError(
            "Cache.put only supports GET requests".into(),
        ));
    }
    if response.status == 206 {
        return Err(CacheError::TypeError(
            "Cache.put cannot store 206 Partial Content responses".into(),
        ));
    }
    if response_has_vary_wildcard(&response.headers) {
        return Err(CacheError::TypeError(
            "Cache.put cannot store responses with Vary: *".into(),
        ));
    }
    Ok(())
}

fn has_http_or_https_scheme(url: &str) -> bool {
    let lower_prefix = url.as_bytes();
    (lower_prefix.len() >= 7 && lower_prefix[..7].eq_ignore_ascii_case(b"http://"))
        || (lower_prefix.len() >= 8 && lower_prefix[..8].eq_ignore_ascii_case(b"https://"))
}

fn strip_url_for_match(url: &str, ignore_search: bool) -> &str {
    let no_fragment = match url.find('#') {
        Some(idx) => &url[..idx],
        None => url,
    };
    if ignore_search {
        match no_fragment.find('?') {
            Some(idx) => &no_fragment[..idx],
            None => no_fragment,
        }
    } else {
        no_fragment
    }
}

fn combine_header_value(headers: &[(String, String)], name: &str) -> Option<String> {
    let mut combined: Option<String> = None;
    for (k, v) in headers {
        if k.eq_ignore_ascii_case(name) {
            let trimmed = v.trim();
            match &mut combined {
                None => combined = Some(trimmed.to_owned()),
                Some(existing) => {
                    existing.push_str(", ");
                    existing.push_str(trimmed);
                }
            }
        }
    }
    combined
}

fn vary_field_names(headers: &[(String, String)]) -> Vec<&str> {
    let mut fields = Vec::new();
    for (k, v) in headers {
        if k.eq_ignore_ascii_case("vary") {
            for part in v.split(',') {
                let field = part.trim();
                if !field.is_empty() {
                    fields.push(field);
                }
            }
        }
    }
    fields
}

fn response_has_vary_wildcard(headers: &[(String, String)]) -> bool {
    vary_field_names(headers).contains(&"*")
}

/// Service Workers §5.4 "Request Matches Cached Item".
fn request_matches_cached_item(
    query: &CacheRequest,
    cached: &CacheEntry,
    options: &CacheQueryOptions,
) -> bool {
    if !options.ignore_method {
        if !query.method.eq_ignore_ascii_case("GET") {
            return false;
        }
        if !query.method.eq_ignore_ascii_case(&cached.request.method) {
            return false;
        }
    }

    let query_url = strip_url_for_match(&query.url, options.ignore_search);
    let cached_url = strip_url_for_match(&cached.request.url, options.ignore_search);
    if query_url != cached_url {
        return false;
    }

    if !options.ignore_vary {
        let vary_fields = vary_field_names(&cached.response.headers);
        for field in vary_fields {
            if field == "*" {
                return false;
            }
            let q_val = combine_header_value(&query.headers, field);
            let c_val = combine_header_value(&cached.request.headers, field);
            if q_val != c_val {
                return false;
            }
        }
    }

    true
}

fn find_matching_response(
    cache: &NamedCache,
    request: &CacheRequest,
    options: &CacheQueryOptions,
) -> Option<CacheResponse> {
    if !options.ignore_method && !request.method.eq_ignore_ascii_case("GET") {
        return None;
    }
    cache
        .entries
        .iter()
        .find(|entry| request_matches_cached_item(request, entry, options))
        .map(|entry| entry.response.clone())
}

fn key_dir_for(cache_root: &Path, key: &StorageKey) -> PathBuf {
    cache_root.join(hex_hash(key.encode().as_bytes()))
}

fn encode_headers(out: &mut Vec<u8>, headers: &[(String, String)]) {
    put_u32(out, headers.len());
    for (k, v) in headers {
        put_utf8(out, k);
        put_utf8(out, v);
    }
}

fn decode_headers(reader: &mut Reader<'_>) -> Result<Vec<(String, String)>, FileError> {
    let count = reader.count(8)?;
    let mut headers = Vec::with_capacity(count);
    for _ in 0..count {
        let k = reader.utf8()?.to_owned();
        let v = reader.utf8()?.to_owned();
        headers.push((k, v));
    }
    Ok(headers)
}

fn encode_bucket(key: &StorageKey, bucket: &KeyCacheBucket) -> Vec<u8> {
    let mut out = Vec::new();
    put_utf8(&mut out, &key.encode());
    put_u32(&mut out, bucket.caches.len());
    for cache in &bucket.caches {
        put_utf16(&mut out, &cache.name);
        put_u32(&mut out, cache.entries.len());
        for entry in &cache.entries {
            put_utf8(&mut out, &entry.request.url);
            put_utf8(&mut out, &entry.request.method);
            encode_headers(&mut out, &entry.request.headers);

            put_utf8(&mut out, &entry.response.url);
            put_u16(&mut out, entry.response.status);
            put_utf8(&mut out, &entry.response.status_text);
            encode_headers(&mut out, &entry.response.headers);
            put_bytes(&mut out, &entry.response.body);
            put_u8(&mut out, entry.response.response_type.to_u8());
        }
    }
    out
}

fn decode_bucket(bytes: &[u8]) -> Result<(StorageKey, KeyCacheBucket), FileError> {
    let mut reader = Reader::new(bytes);
    let storage_key = StorageKey::decode(reader.utf8()?).ok_or(FileError::Corrupt)?;
    let cache_count = reader.count(8)?;
    if cache_count > MAX_CACHES_PER_KEY {
        return Err(FileError::TooLarge);
    }
    let mut caches = Vec::with_capacity(cache_count);
    for _ in 0..cache_count {
        let name = reader.utf16()?;
        if caches.iter().any(|c: &NamedCache| c.name == name) {
            return Err(FileError::Corrupt);
        }
        let entry_count = reader.count(24)?;
        let mut entries = Vec::with_capacity(entry_count);
        for _ in 0..entry_count {
            let req_url = reader.utf8()?.to_owned();
            let req_method = reader.utf8()?.to_owned();
            let req_headers = decode_headers(&mut reader)?;

            let resp_url = reader.utf8()?.to_owned();
            let status = reader.u16()?;
            let status_text = reader.utf8()?.to_owned();
            let resp_headers = decode_headers(&mut reader)?;
            let body = reader.bytes()?.to_vec();
            let response_type = CacheResponseType::from_u8(reader.u8()?)?;

            let request = CacheRequest {
                url: req_url,
                method: req_method,
                headers: req_headers,
            };
            let response = CacheResponse {
                url: resp_url,
                status,
                status_text,
                headers: resp_headers,
                body,
                response_type,
            };
            let bytes = entry_cost(&request, &response);
            entries.push(CacheEntry {
                request,
                response,
                bytes,
            });
        }
        caches.push(NamedCache {
            name,
            entries,
            bytes: 0,
        });
    }
    if !reader.is_empty() {
        return Err(FileError::Corrupt);
    }
    let mut bucket = KeyCacheBucket { caches, bytes: 0 };
    bucket.recount();
    Ok((storage_key, bucket))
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
