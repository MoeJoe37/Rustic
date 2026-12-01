//! Profiles: ephemeral, private and persistent browsing state.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::area::{StorageArea, StorageChange, StorageError, cost};
use crate::cache::{CacheEngine, CacheError, CacheRequest, CacheResponse};
use crate::file::{
    FileError, Reader, put_bytes, put_u32, put_utf8, put_utf16, read_versioned, write_atomic,
};
use crate::idb::{IdbEngine, IdbError, QuotaBudget, TransactionId};
use crate::key::StorageKey;
use crate::quota::{
    ClearSiteDataResult, EvictionReport, PersistenceMode, QuotaTracker, StorageEstimate,
    StorageUsageBreakdown,
};
use crate::sw::{RegistrationOptions, ServiceWorkerRegistration, ServiceWorkerStore, SwError};

const LOCK_FILE: &str = "LOCK";
const LOCAL_STORAGE_FILE: &str = "local-storage";
const RECORDS_FILE: &str = "records";
/// Longest name of a service record.
const MAX_RECORD_NAME_BYTES: usize = 64;

/// Byte limits for one profile. Usage counts two bytes per UTF-16 code
/// unit of Web Storage keys and values, service records, IndexedDB records,
/// Cache API entries, and Service Worker registrations.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Quotas {
    /// Most bytes one storage key's local or session storage may use (HTML
    /// suggests 5 MiB per origin; Firefox and Safari use 5 MiB).
    pub per_key_bytes: usize,
    /// Most bytes one storage key's IndexedDB + Cache API + Service Worker
    /// storage may use together.
    pub idb_cache_per_key_bytes: usize,
    /// Most bytes all of the profile's storage may use together.
    pub total_bytes: usize,
    /// Most storage keys with local storage.
    pub max_keys: usize,
}

impl Default for Quotas {
    fn default() -> Self {
        Self {
            per_key_bytes: 5 * 1024 * 1024,
            idb_cache_per_key_bytes: 64 * 1024 * 1024,
            total_bytes: 256 * 1024 * 1024,
            max_keys: 4096,
        }
    }
}

/// What kind of profile it is.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProfileKind {
    /// In memory only; dropped with the process.
    Ephemeral,
    /// In memory only, never written, and cleared when dropped (private
    /// browsing). Behaves like [`Self::Ephemeral`] to pages, except
    /// `persist()` always returns `false`.
    Private,
    /// Stored in a directory and written by [`Profile::flush`] (and WAL/atomic
    /// commits for IndexedDB, Cache API, and Service Workers).
    Persistent,
}

/// Why a profile could not be opened or written.
#[derive(Debug)]
pub enum ProfileError {
    /// Creating, locking, reading or writing the directory failed.
    Io(io::Error),
    /// Another process holds the profile's lock file.
    Locked,
    /// A newer build wrote a file; it is left untouched and the profile is
    /// not opened, so nothing overwrites it.
    NewerFormat(u32),
}

impl fmt::Display for ProfileError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "profile I/O failed: {error}"),
            Self::Locked => formatter.write_str("the profile is in use by another live process"),
            Self::NewerFormat(version) => write!(
                formatter,
                "the profile was written by a newer Rustic (format {version})"
            ),
        }
    }
}

impl std::error::Error for ProfileError {}

/// A file or directory that could not be trusted when the profile opened.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Recovery {
    /// The file's or subsystem entry's name in the profile.
    pub file: String,
    /// Why it was set aside or truncated.
    pub reason: String,
    /// Where it was moved (or the WAL path truncated in place).
    pub moved_to: PathBuf,
}

const LOCK_FORMAT_TAG: &str = "rustic-lock-v1";
const MAX_LOCK_FILE_BYTES: u64 = 256;
const MAX_LOCK_RECLAIM_ATTEMPTS: usize = 4;

/// An exclusive claim on a profile directory, released when dropped.
///
/// The claim is a `LOCK` file created exclusively (`create_new`), recording a
/// versioned format tag and the owning process ID. On open, if `LOCK` already
/// exists, the recorded PID is checked for liveness in safe Rust; stale locks
/// left behind by crashed processes or malformed lock files are reclaimed
/// atomically via `remove_file` + `create_new` retry.
#[derive(Debug)]
pub struct ProfileLock {
    path: PathBuf,
}

impl ProfileLock {
    fn acquire(dir: &Path) -> Result<Self, ProfileError> {
        let path = dir.join(LOCK_FILE);
        for _ in 0..MAX_LOCK_RECLAIM_ATTEMPTS {
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(mut file) => {
                    let lock = Self { path };
                    let payload = format!("{LOCK_FORMAT_TAG}\npid={}\n", std::process::id());
                    file.write_all(payload.as_bytes())
                        .map_err(ProfileError::Io)?;
                    return Ok(lock);
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    match read_lock_pid(&path)? {
                        LockInspection::Vanished => continue,
                        LockInspection::LiveOwner => return Err(ProfileError::Locked),
                        LockInspection::StaleOrMalformed => match fs::remove_file(&path) {
                            Ok(()) => continue,
                            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                            Err(err) => return Err(ProfileError::Io(err)),
                        },
                    }
                }
                Err(error) => return Err(ProfileError::Io(error)),
            }
        }
        Err(ProfileError::Locked)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LockInspection {
    Vanished,
    LiveOwner,
    StaleOrMalformed,
}

fn read_lock_pid(path: &Path) -> Result<LockInspection, ProfileError> {
    use std::io::Read;

    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(LockInspection::Vanished),
        Err(err) => return Err(ProfileError::Io(err)),
    };
    let mut buf = Vec::new();
    file.take(MAX_LOCK_FILE_BYTES)
        .read_to_end(&mut buf)
        .map_err(ProfileError::Io)?;
    let Ok(text) = std::str::from_utf8(&buf) else {
        return Ok(LockInspection::StaleOrMalformed);
    };
    let Some(pid) = parse_lock_pid(text) else {
        return Ok(LockInspection::StaleOrMalformed);
    };
    if is_process_alive(pid) {
        Ok(LockInspection::LiveOwner)
    } else {
        Ok(LockInspection::StaleOrMalformed)
    }
}

/// Parse a PID from either the versioned lock format (`rustic-lock-v1\npid=<N>`)
/// or the legacy single-line `<N>` format. Rejects PID 0 and malformed input.
fn parse_lock_pid(text: &str) -> Option<u32> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut lines = trimmed.lines();
    let first = lines.next()?.trim();
    let pid_str = if first == LOCK_FORMAT_TAG {
        let second = lines.next()?.trim();
        if lines.next().is_some() {
            return None;
        }
        second.strip_prefix("pid=")?
    } else {
        if lines.next().is_some() {
            return None;
        }
        first
    };
    let pid = pid_str.parse::<u32>().ok()?;
    (pid != 0).then_some(pid)
}

/// Safe-Rust process liveness check without `unsafe`.
fn is_process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    if pid == std::process::id() {
        return true;
    }
    #[cfg(target_os = "linux")]
    {
        let proc_dir = PathBuf::from(format!("/proc/{pid}"));
        if !proc_dir.exists() {
            return false;
        }
        // Treat exited zombie ('Z') or dead ('X') processes as no longer alive.
        if let Ok(stat) = fs::read_to_string(proc_dir.join("stat")) {
            if let Some(after_comm) = stat.rfind(')') {
                if let Some(state) = stat[after_comm + 1..].trim_start().as_bytes().first() {
                    if *state == b'Z' || *state == b'X' {
                        return false;
                    }
                }
            }
        }
        true
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        if pid >= i32::MAX as u32 {
            return false;
        }
        // Safe-Rust liveness probe on macOS/BSD via `/bin/kill -0 <pid>`.
        match std::process::Command::new("/bin/kill")
            .args(["-0", &pid.to_string()])
            .output()
        {
            Ok(output) if output.status.success() => true,
            Ok(output) => {
                let stderr = String::from_utf8_lossy(&output.stderr);
                // EPERM ("Operation not permitted") means the process exists under another user;
                // ESRCH ("No such process") means the owner is dead.
                !stderr.contains("No such process")
            }
            Err(_) => pid <= 99_998,
        }
    }
    #[cfg(not(unix))]
    {
        // Without `unsafe` or `File::try_lock` (post-MSRV 1.85), reject
        // out-of-range sentinel PIDs and conservatively treat normal PIDs as live.
        pid <= 4_194_304
    }
}

impl Drop for ProfileLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// One user's browsing state: local storage, opaque service records,
/// IndexedDB databases, Cache API caches, Service Worker registrations,
/// and unified quota/eviction metadata.
#[derive(Debug)]
pub struct Profile {
    kind: ProfileKind,
    dir: Option<PathBuf>,
    quotas: Quotas,
    local: BTreeMap<StorageKey, StorageArea>,
    records: BTreeMap<String, Vec<u8>>,
    local_and_records_used: usize,
    idb: IdbEngine,
    caches: CacheEngine,
    sw: ServiceWorkerStore,
    quota: QuotaTracker,
    dirty: bool,
    // Dropped last, after any final state is gone.
    _lock: Option<ProfileLock>,
}

impl Profile {
    /// A profile kept in memory.
    pub fn ephemeral(quotas: Quotas) -> Self {
        Self::in_memory(ProfileKind::Ephemeral, quotas)
    }

    /// A private-browsing profile: in memory, never written.
    pub fn private(quotas: Quotas) -> Self {
        Self::in_memory(ProfileKind::Private, quotas)
    }

    fn in_memory(kind: ProfileKind, quotas: Quotas) -> Self {
        Self {
            kind,
            dir: None,
            quotas,
            local: BTreeMap::new(),
            records: BTreeMap::new(),
            local_and_records_used: 0,
            idb: IdbEngine::new_in_memory(),
            caches: CacheEngine::new_in_memory(),
            sw: ServiceWorkerStore::new_in_memory(),
            quota: QuotaTracker::new_in_memory(),
            dirty: false,
            _lock: None,
        }
    }

    /// Open (creating if needed) and lock the persistent profile in `dir`.
    /// Files that fail their checksum, are malformed or break the quotas
    /// are moved aside and listed; the profile starts without them.
    pub fn open(dir: &Path, quotas: Quotas) -> Result<(Self, Vec<Recovery>), ProfileError> {
        fs::create_dir_all(dir).map_err(ProfileError::Io)?;
        let lock = ProfileLock::acquire(dir)?;
        let mut profile = Self {
            kind: ProfileKind::Persistent,
            dir: Some(dir.to_owned()),
            quotas,
            local: BTreeMap::new(),
            records: BTreeMap::new(),
            local_and_records_used: 0,
            idb: IdbEngine::new_in_memory(),
            caches: CacheEngine::new_in_memory(),
            sw: ServiceWorkerStore::new_in_memory(),
            quota: QuotaTracker::new_in_memory(),
            dirty: false,
            _lock: Some(lock),
        };
        let mut recoveries = Vec::new();
        let max = quotas.total_bytes.saturating_mul(2);
        for name in [LOCAL_STORAGE_FILE, RECORDS_FILE] {
            let path = dir.join(name);
            let result = read_versioned(&path, max).and_then(|payload| match payload {
                None => Ok(()),
                Some(payload) if name == LOCAL_STORAGE_FILE => profile.load_local(&payload),
                Some(payload) => profile.load_records(&payload),
            });
            match result {
                Ok(()) => {}
                Err(FileError::NewerVersion(version)) => {
                    return Err(ProfileError::NewerFormat(version));
                }
                Err(error) => {
                    // Start this store empty, keeping the rest.
                    if name == LOCAL_STORAGE_FILE {
                        profile.local.clear();
                    } else {
                        profile.records.clear();
                    }
                    profile.local_and_records_used = profile.recount_local_and_records();
                    recoveries.push(quarantine_path(&path, name, &error.to_string())?);
                }
            }
        }

        let (quota_tracker, quota_rec) = QuotaTracker::open(dir, max)?;
        profile.quota = quota_tracker;
        if let Some(rec) = quota_rec {
            recoveries.push(rec);
        }

        let (idb, idb_rec) = IdbEngine::open(dir, quotas)?;
        profile.idb = idb;
        recoveries.extend(idb_rec);

        let (caches, cache_rec) = CacheEngine::open(dir, quotas)?;
        profile.caches = caches;
        recoveries.extend(cache_rec);

        let (sw, sw_rec) = ServiceWorkerStore::open(dir, quotas)?;
        profile.sw = sw;
        recoveries.extend(sw_rec);

        Ok((profile, recoveries))
    }

    fn recount_local_and_records(&self) -> usize {
        let local: usize = self.local.values().map(StorageArea::bytes).sum();
        let records: usize = self.records.values().map(Vec::len).sum();
        local.saturating_add(records)
    }

    fn load_local(&mut self, payload: &[u8]) -> Result<(), FileError> {
        let mut reader = Reader::new(payload);
        let areas = reader.count(8)?;
        if areas > self.quotas.max_keys {
            return Err(FileError::TooLarge);
        }
        for _ in 0..areas {
            let key = StorageKey::decode(reader.utf8()?).ok_or(FileError::Corrupt)?;
            let entries = reader.count(8)?;
            let mut area = StorageArea::new();
            for _ in 0..entries {
                let name = reader.utf16()?;
                let value = reader.utf16()?;
                area.insert_loaded(name, value);
            }
            if area.bytes() > self.quotas.per_key_bytes {
                return Err(FileError::TooLarge);
            }
            self.local_and_records_used = self
                .local_and_records_used
                .checked_add(area.bytes())
                .ok_or(FileError::TooLarge)?;
            if self.local.insert(key, area).is_some() {
                return Err(FileError::Corrupt);
            }
        }
        if !reader.is_empty() || self.local_and_records_used > self.quotas.total_bytes {
            return Err(FileError::Corrupt);
        }
        Ok(())
    }

    fn load_records(&mut self, payload: &[u8]) -> Result<(), FileError> {
        let mut reader = Reader::new(payload);
        let records = reader.count(8)?;
        for _ in 0..records {
            let name = reader.utf8()?.to_owned();
            let bytes = reader.bytes()?.to_vec();
            self.local_and_records_used = self
                .local_and_records_used
                .checked_add(bytes.len())
                .ok_or(FileError::TooLarge)?;
            if name.len() > MAX_RECORD_NAME_BYTES || self.records.insert(name, bytes).is_some() {
                return Err(FileError::Corrupt);
            }
        }
        if !reader.is_empty() || self.local_and_records_used > self.quotas.total_bytes {
            return Err(FileError::Corrupt);
        }
        Ok(())
    }

    /// The profile's kind.
    pub fn kind(&self) -> ProfileKind {
        self.kind
    }

    /// The quotas.
    pub fn quotas(&self) -> Quotas {
        self.quotas
    }

    /// Unified bytes used by all storage in the profile (`localStorage` +
    /// opaque service records + IndexedDB + Cache API + Service Workers).
    pub fn used_bytes(&self) -> usize {
        self.local_and_records_used
            .saturating_add(self.idb.total_bytes())
            .saturating_add(self.caches.total_bytes())
            .saturating_add(self.sw.total_bytes())
    }

    /// Whether there are `localStorage` or service record changes
    /// [`Self::flush`] has not written.
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// The local storage area of `key`, if it holds anything.
    pub fn local_storage(&self, key: &StorageKey) -> Option<&StorageArea> {
        self.local.get(key)
    }

    /// The storage keys with local storage.
    pub fn local_storage_keys(&self) -> impl Iterator<Item = &StorageKey> {
        self.local.keys()
    }

    /// All distinct storage keys holding data in any subsystem (`localStorage`,
    /// IndexedDB, Cache API, or Service Workers).
    pub fn all_storage_keys(&self) -> Vec<StorageKey> {
        let mut keys: BTreeSet<StorageKey> = self.local.keys().cloned().collect();
        keys.extend(self.idb.storage_keys());
        keys.extend(self.caches.storage_keys());
        keys.extend(self.sw.storage_keys());
        keys.into_iter().collect()
    }

    /// Record an access to `key` for deterministic best-effort LRU eviction.
    pub fn touch_storage_key(&mut self, key: &StorageKey) {
        self.quota.touch(key);
    }

    /// Access the profile's IndexedDB engine.
    pub fn idb(&self) -> &IdbEngine {
        &self.idb
    }

    /// Mutably access the profile's IndexedDB engine.
    pub fn idb_mut(&mut self) -> &mut IdbEngine {
        &mut self.idb
    }

    /// Access the profile's Cache API engine.
    pub fn caches(&self) -> &CacheEngine {
        &self.caches
    }

    /// Mutably access the profile's Cache API engine.
    pub fn caches_mut(&mut self) -> &mut CacheEngine {
        &mut self.caches
    }

    /// Access the profile's Service Worker registration store.
    pub fn service_workers(&self) -> &ServiceWorkerStore {
        &self.sw
    }

    /// Mutably access the profile's Service Worker registration store.
    pub fn service_workers_mut(&mut self) -> &mut ServiceWorkerStore {
        &mut self.sw
    }

    /// Compute the exact remaining [`QuotaBudget`] for IndexedDB / Cache API /
    /// Service Worker writes under `key`.
    pub fn quota_budget_for(&self, key: &StorageKey) -> QuotaBudget {
        let key_used = self
            .idb
            .bytes_for(key)
            .saturating_add(self.caches.bytes_for(key))
            .saturating_add(self.sw.bytes_for(key));
        let per_key_room = self.quotas.idb_cache_per_key_bytes.saturating_sub(key_used);
        let total_room = self.quotas.total_bytes.saturating_sub(self.used_bytes());
        QuotaBudget {
            per_key_room,
            total_room,
        }
    }

    /// Commit an IndexedDB transaction using this profile's live unified quota
    /// budget, updating LRU access order on success.
    pub fn commit_idb_transaction(&mut self, tx_id: TransactionId) -> Result<(), IdbError> {
        let key = self.idb.tx_storage_key(tx_id)?;
        let budget = self.quota_budget_for(&key);
        self.idb.commit_transaction(tx_id, budget)?;
        self.quota.touch(&key);
        Ok(())
    }

    /// Open (or create) a Cache API cache using this profile's unified quota
    /// budget, updating LRU access order on success.
    pub fn open_cache(&mut self, key: &StorageKey, cache_name: Vec<u16>) -> Result<(), CacheError> {
        let budget = self.quota_budget_for(key);
        self.caches.open_cache(key, cache_name, budget)?;
        self.quota.touch(key);
        Ok(())
    }

    /// Put a `(request, response)` into a Cache API cache using this profile's
    /// unified quota budget, updating LRU access order on success.
    pub fn cache_put(
        &mut self,
        key: &StorageKey,
        cache_name: &[u16],
        request: CacheRequest,
        response: CacheResponse,
    ) -> Result<(), CacheError> {
        let budget = self.quota_budget_for(key);
        self.caches
            .cache_put(key, cache_name, request, response, budget)?;
        self.quota.touch(key);
        Ok(())
    }

    /// Register a Service Worker using this profile's unified quota budget.
    pub fn sw_register(
        &mut self,
        key: &StorageKey,
        script_url: &str,
        options: RegistrationOptions,
    ) -> Result<ServiceWorkerRegistration, SwError> {
        let budget = self.quota_budget_for(key);
        let reg = self.sw.register(key, script_url, options, budget)?;
        self.quota.touch(key);
        Ok(reg)
    }

    /// Begin installing a Service Worker using this profile's unified quota budget.
    pub fn sw_begin_install(
        &mut self,
        key: &StorageKey,
        scope_url: &str,
        script_source: Option<Vec<u8>>,
    ) -> Result<ServiceWorkerRegistration, SwError> {
        let budget = self.quota_budget_for(key);
        let reg = self
            .sw
            .begin_install(key, scope_url, script_source, budget)?;
        self.quota.touch(key);
        Ok(reg)
    }

    /// Run a Service Worker update check using this profile's unified quota budget.
    pub fn sw_update(
        &mut self,
        key: &StorageKey,
        scope_url: &str,
        fetched_script_source: Option<Vec<u8>>,
        now_ms: u64,
    ) -> Result<(ServiceWorkerRegistration, bool), SwError> {
        let budget = self.quota_budget_for(key);
        let res = self
            .sw
            .update(key, scope_url, fetched_script_source, now_ms, budget)?;
        self.quota.touch(key);
        Ok(res)
    }

    /// `navigator.storage.estimate()` for `key`: unified usage, effective
    /// quota, and per-subsystem usage breakdown across `localStorage`,
    /// IndexedDB, Cache API, and Service Workers.
    pub fn estimate(&self, key: &StorageKey) -> StorageEstimate {
        let usage_details = StorageUsageBreakdown {
            local_storage: self.local.get(key).map_or(0, StorageArea::bytes),
            indexed_db: self.idb.bytes_for(key),
            caches: self.caches.bytes_for(key),
            service_workers: self.sw.bytes_for(key),
        };
        let effective_quota = self
            .quotas
            .per_key_bytes
            .saturating_add(self.quotas.idb_cache_per_key_bytes)
            .min(self.quotas.total_bytes);
        StorageEstimate {
            usage: usage_details.total() as u64,
            quota: effective_quota as u64,
            usage_details,
        }
    }

    /// `navigator.storage.persist()` for `key`.
    ///
    /// Returns `Ok(false)` in private browsing mode (private profiles never
    /// grant persistent storage). Otherwise marks `key` as
    /// [`PersistenceMode::Persistent`], exempting it from best-effort LRU
    /// eviction, and returns `Ok(true)`.
    pub fn persist(&mut self, key: &StorageKey) -> Result<bool, ProfileError> {
        if self.kind == ProfileKind::Private {
            return Ok(false);
        }
        self.quota.set_persisted(key, true)?;
        Ok(true)
    }

    /// `navigator.storage.persisted()` for `key`.
    pub fn persisted(&self, key: &StorageKey) -> bool {
        if self.kind == ProfileKind::Private {
            return false;
        }
        self.quota.is_persisted(key)
    }

    /// Current persistence mode (`BestEffort` or `Persistent`) for `key`.
    pub fn persistence_mode(&self, key: &StorageKey) -> PersistenceMode {
        if self.kind == ProfileKind::Private {
            return PersistenceMode::BestEffort;
        }
        self.quota.persistence_mode(key)
    }

    /// Perform best-effort LRU eviction under global storage pressure until at
    /// least `bytes_needed` bytes of total profile headroom are available, or
    /// no eligible storage keys remain.
    ///
    /// Eviction rules (WHATWG Storage Standard §4.3):
    /// - Keys granted [`PersistenceMode::Persistent`] are never evicted.
    /// - `protected_key` (typically the storage key requesting space) is never evicted.
    /// - Keys with active/queued IndexedDB transactions are skipped.
    /// - Eligible keys are evicted oldest-access first (deterministic logical clock),
    ///   and each evicted storage key is cleared atomically across all subsystems.
    pub fn evict_under_pressure(
        &mut self,
        bytes_needed: usize,
        protected_key: Option<&StorageKey>,
    ) -> Result<EvictionReport, ProfileError> {
        let mut report = EvictionReport::default();
        let current_room = self.quotas.total_bytes.saturating_sub(self.used_bytes());
        if current_room >= bytes_needed {
            return Ok(report);
        }

        let candidates: Vec<StorageKey> = self
            .all_storage_keys()
            .into_iter()
            .filter(|k| protected_key.is_none_or(|p| p != k))
            .filter(|k| !self.idb.has_active_transactions_for_key(k))
            .collect();
        let ranked = self.quota.rank_eviction_candidates(candidates);

        for victim in ranked {
            if self.quotas.total_bytes.saturating_sub(self.used_bytes()) >= bytes_needed {
                break;
            }
            let cleared = self.clear_storage_key(&victim)?;
            if cleared.cleared_keys > 0 {
                report.freed_bytes = report.freed_bytes.saturating_add(cleared.freed_bytes);
                report.evicted_keys.push(victim);
            }
        }
        Ok(report)
    }

    /// `localStorage.setItem` for `key`.
    pub fn set_local(
        &mut self,
        key: &StorageKey,
        name: &[u16],
        value: &[u16],
    ) -> Result<Option<StorageChange>, StorageError> {
        if !self.local.contains_key(key) && self.local.len() >= self.quotas.max_keys {
            return Err(StorageError::QuotaExceeded);
        }
        let room = self.quotas.total_bytes.saturating_sub(self.used_bytes());
        let area = self.local.entry(key.clone()).or_default();
        let before = area.bytes();
        let result = area.set(name, value, self.quotas.per_key_bytes, room);
        let after = area.bytes();
        if area.is_empty() {
            self.local.remove(key);
        }
        self.local_and_records_used = self.local_and_records_used - before + after;
        let change = result?;
        self.dirty |= change.is_some();
        self.quota.touch(key);
        Ok(change)
    }

    /// `localStorage.removeItem` for `key`.
    pub fn remove_local(&mut self, key: &StorageKey, name: &[u16]) -> Option<StorageChange> {
        let area = self.local.get_mut(key)?;
        let before = area.bytes();
        let change = area.remove(name)?;
        self.local_and_records_used -= before - area.bytes();
        if area.is_empty() {
            self.local.remove(key);
        }
        self.dirty = true;
        Some(change)
    }

    /// `localStorage.clear()` for `key`.
    pub fn clear_local(&mut self, key: &StorageKey) -> Option<StorageChange> {
        let mut area = self.local.remove(key)?;
        self.local_and_records_used -= area.bytes();
        self.dirty = true;
        area.clear()
    }

    /// Clear all storage subsystems (`localStorage`, IndexedDB, Cache API,
    /// Service Workers, and quota metadata) for one [`StorageKey`].
    pub fn clear_storage_key(
        &mut self,
        key: &StorageKey,
    ) -> Result<ClearSiteDataResult, ProfileError> {
        let before_bytes = self.estimate(key).usage as usize;
        let had_local = self.clear_local(key).is_some();
        let had_idb = self.idb.clear_storage_key(key)?;
        let had_cache = self.caches.clear_storage_key(key)?;
        let had_sw = self.sw.clear_storage_key(key)?;
        let had_meta = self.quota.remove_key(key);
        if had_meta {
            self.quota.flush()?;
        }
        let cleared = had_local || had_idb || had_cache || had_sw || had_meta;
        Ok(ClearSiteDataResult {
            cleared_keys: usize::from(cleared),
            freed_bytes: before_bytes,
        })
    }

    /// Remove every storage key of `origin` in every partition across all
    /// subsystems (`localStorage`, IndexedDB, Cache API, Service Workers), as
    /// `Clear-Site-Data: "storage"` does. Returns how many distinct keys were
    /// cleared.
    pub fn clear_origin(&mut self, origin: &str) -> usize {
        self.clear_origin_detailed(origin)
            .map_or(0, |result| result.cleared_keys)
    }

    /// Remove every storage key of `origin` across all partitions and
    /// subsystems, returning both cleared key count and freed bytes.
    pub fn clear_origin_detailed(
        &mut self,
        origin: &str,
    ) -> Result<ClearSiteDataResult, ProfileError> {
        let keys: Vec<StorageKey> = self
            .all_storage_keys()
            .into_iter()
            .filter(|key| key.origin() == origin)
            .collect();
        let mut total = ClearSiteDataResult::default();
        for key in &keys {
            let one = self.clear_storage_key(key)?;
            total.cleared_keys = total.cleared_keys.saturating_add(one.cleared_keys);
            total.freed_bytes = total.freed_bytes.saturating_add(one.freed_bytes);
        }
        Ok(total)
    }

    /// A service's opaque record, such as the serialized cookie jar.
    pub fn record(&self, name: &str) -> Option<&[u8]> {
        self.records.get(name).map(Vec::as_slice)
    }

    /// Replace a service's record, within the profile's total quota.
    pub fn set_record(&mut self, name: &str, bytes: Vec<u8>) -> Result<(), StorageError> {
        if name.is_empty() || name.len() > MAX_RECORD_NAME_BYTES {
            return Err(StorageError::QuotaExceeded);
        }
        let old = self.records.get(name).map_or(0, Vec::len);
        let after_total = self
            .used_bytes()
            .saturating_sub(old)
            .checked_add(bytes.len())
            .filter(|&after| after <= self.quotas.total_bytes)
            .ok_or(StorageError::QuotaExceeded)?;
        let _ = after_total;
        self.local_and_records_used = self
            .local_and_records_used
            .saturating_sub(old)
            .saturating_add(bytes.len());
        self.records.insert(name.to_owned(), bytes);
        self.dirty = true;
        Ok(())
    }

    /// Write a persistent profile's pending `localStorage`, service record, and
    /// quota metadata changes atomically. Ephemeral and private profiles write
    /// nothing.
    pub fn flush(&mut self) -> Result<(), ProfileError> {
        self.quota.flush()?;
        let Some(dir) = self.dir.as_ref().filter(|_| self.dirty) else {
            return Ok(());
        };
        let mut local = Vec::new();
        put_u32(&mut local, self.local.len());
        for (key, area) in &self.local {
            put_utf8(&mut local, &key.encode());
            put_u32(&mut local, area.len());
            for (name, value) in area.entries() {
                put_utf16(&mut local, name);
                put_utf16(&mut local, value);
            }
        }
        let mut records = Vec::new();
        put_u32(&mut records, self.records.len());
        for (name, bytes) in &self.records {
            put_utf8(&mut records, name);
            put_bytes(&mut records, bytes);
        }
        write_atomic(dir, LOCAL_STORAGE_FILE, &local).map_err(ProfileError::Io)?;
        write_atomic(dir, RECORDS_FILE, &records).map_err(ProfileError::Io)?;
        self.dirty = false;
        Ok(())
    }
}

/// Move a corrupt or oversized file or directory aside inside its parent
/// directory and report a [`Recovery`] entry.
pub(crate) fn quarantine_path(
    path: &Path,
    name: &str,
    reason: &str,
) -> Result<Recovery, ProfileError> {
    let dir = path.parent().expect("profile files are in a directory");
    let leaf = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("corrupt");
    let mut attempt = 0u32;
    let moved_to = loop {
        let candidate = dir.join(format!("{leaf}.corrupt-{attempt}"));
        if !candidate.exists() {
            break candidate;
        }
        attempt = attempt.checked_add(1).ok_or(ProfileError::Locked)?;
    };
    fs::rename(path, &moved_to).map_err(ProfileError::Io)?;
    Ok(Recovery {
        file: name.to_owned(),
        reason: reason.to_owned(),
        moved_to,
    })
}

/// The `sessionStorage` areas of one top-level browsing session (HTML
/// §12.2.2): partitioned by storage key like local storage, kept only in
/// memory, and copied when a page opens an auxiliary browsing context.
#[derive(Clone, Debug, Default)]
pub struct SessionStorage {
    quotas: Quotas,
    areas: BTreeMap<StorageKey, StorageArea>,
    used: usize,
}

impl SessionStorage {
    /// An empty session.
    pub fn new(quotas: Quotas) -> Self {
        Self {
            quotas,
            areas: BTreeMap::new(),
            used: 0,
        }
    }

    /// The area of `key`, if it holds anything.
    pub fn area(&self, key: &StorageKey) -> Option<&StorageArea> {
        self.areas.get(key)
    }

    /// `sessionStorage.setItem` for `key`.
    pub fn set(
        &mut self,
        key: &StorageKey,
        name: &[u16],
        value: &[u16],
    ) -> Result<Option<StorageChange>, StorageError> {
        if !self.areas.contains_key(key) && self.areas.len() >= self.quotas.max_keys {
            return Err(StorageError::QuotaExceeded);
        }
        let room = self.quotas.total_bytes.saturating_sub(self.used);
        let area = self.areas.entry(key.clone()).or_default();
        let before = area.bytes();
        let result = area.set(name, value, self.quotas.per_key_bytes, room);
        self.used = self.used - before + area.bytes();
        if area.is_empty() {
            self.areas.remove(key);
        }
        result
    }

    /// `sessionStorage.removeItem` for `key`.
    pub fn remove(&mut self, key: &StorageKey, name: &[u16]) -> Option<StorageChange> {
        let area = self.areas.get_mut(key)?;
        let change = area.remove(name)?;
        self.used -= cost(name, change.old_value.as_deref().unwrap_or_default());
        if area.is_empty() {
            self.areas.remove(key);
        }
        Some(change)
    }

    /// `sessionStorage.clear()` for `key`.
    pub fn clear(&mut self, key: &StorageKey) -> Option<StorageChange> {
        let mut area = self.areas.remove(key)?;
        self.used -= area.bytes();
        area.clear()
    }
}
