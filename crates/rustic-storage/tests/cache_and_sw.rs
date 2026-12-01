//! Integration tests for the Cache API engine, Service Worker registration
//! store, and unified Quota Manager (estimate, persist/persisted, best-effort
//! LRU eviction, and Clear-Site-Data across localStorage/IDB/Cache/SW).

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use rustic_storage::cache::{
    CacheError, CacheQueryOptions, CacheRequest, CacheResponse, CacheResponseType, entry_cost,
};
use rustic_storage::idb::{IdbKey, ObjectStoreOptions, TransactionMode};
use rustic_storage::sw::{
    RegistrationOptions, ServiceWorkerState, SwError, UpdateViaCacheMode, WorkerType,
    default_scope_for_script, normalize_scope_url,
};
use rustic_storage::{PersistenceMode, Profile, ProfileError, Quotas, StorageKey, sha256};

fn u16s(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

fn skey(origin: &str, site: &str) -> StorageKey {
    StorageKey::new(origin, site).unwrap()
}

fn hex_hash(input: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = sha256(input);
    let mut out = String::with_capacity(32);
    for &byte in &digest[..16] {
        out.push(HEX[usize::from(byte >> 4)] as char);
        out.push(HEX[usize::from(byte & 0x0F)] as char);
    }
    out
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                0xEDB8_8320 ^ (crc >> 1)
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "rustic-cache-sw-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&path);
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn cache_storage_partitioning_ordering_and_query_options() {
    let mut profile = Profile::ephemeral(Quotas::default());
    let first = skey("https://cdn.example", "https://cdn.example");
    let third = skey("https://cdn.example", "https://embedder.test");
    let c1 = u16s("v1-assets");
    let c2 = u16s("v2-assets");

    // CacheStorage.open preserves creation order and partitions by StorageKey.
    profile.open_cache(&first, c2.clone()).unwrap();
    profile.open_cache(&first, c1.clone()).unwrap();
    profile.open_cache(&third, c1.clone()).unwrap();

    assert!(profile.caches().has_cache(&first, &c1));
    assert!(profile.caches().has_cache(&first, &c2));
    assert!(!profile.caches().has_cache(&third, &c2));
    assert_eq!(
        profile.caches().list_caches(&first),
        vec![c2.clone(), c1.clone()]
    );

    // Put overlapping URLs into c2 (older) and c1 (newer).
    profile
        .cache_put(
            &first,
            &c2,
            CacheRequest::get("https://cdn.example/app.js?v=2"),
            CacheResponse::ok(b"from-c2".to_vec()),
        )
        .unwrap();
    profile
        .cache_put(
            &first,
            &c1,
            CacheRequest::get("https://cdn.example/app.js?v=1"),
            CacheResponse::ok(b"from-c1-v1".to_vec()),
        )
        .unwrap();
    profile
        .cache_put(
            &first,
            &c1,
            CacheRequest::get("https://cdn.example/app.js?v=2"),
            CacheResponse::ok(b"from-c1-v2".to_vec()),
        )
        .unwrap();

    // Third-party partition cannot see first-party entries.
    assert!(
        profile
            .caches()
            .match_storage(
                &third,
                &CacheRequest::get("https://cdn.example/app.js?v=2"),
                &CacheQueryOptions::default()
            )
            .is_none()
    );

    // CacheStorage.match searches in creation order (c2 before c1).
    let matched = profile
        .caches()
        .match_storage(
            &first,
            &CacheRequest::get("https://cdn.example/app.js?v=2#section"),
            &CacheQueryOptions::default(),
        )
        .unwrap();
    assert_eq!(matched.body, b"from-c2");

    // Explicit cache_name selects c1 directly.
    let matched_c1 = profile
        .caches()
        .match_storage(
            &first,
            &CacheRequest::get("https://cdn.example/app.js?v=2"),
            &CacheQueryOptions {
                cache_name: Some(c1.clone()),
                ..CacheQueryOptions::default()
            },
        )
        .unwrap();
    assert_eq!(matched_c1.body, b"from-c1-v2");

    // ignoreSearch matches both ?v=1 and ?v=2 in insertion order.
    let all_ignore_search = profile
        .caches()
        .cache_match_all(
            &first,
            &c1,
            Some(&CacheRequest::get("https://cdn.example/app.js?other=9")),
            &CacheQueryOptions {
                ignore_search: true,
                ..CacheQueryOptions::default()
            },
        )
        .unwrap();
    assert_eq!(all_ignore_search.len(), 2);
    assert_eq!(all_ignore_search[0].body, b"from-c1-v1");
    assert_eq!(all_ignore_search[1].body, b"from-c1-v2");

    // Non-GET query fails to match unless ignoreMethod is true.
    let head_req = CacheRequest::new("https://cdn.example/app.js?v=1", "HEAD", Vec::new());
    assert!(
        profile
            .caches()
            .cache_match(&first, &c1, &head_req, &CacheQueryOptions::default())
            .unwrap()
            .is_none()
    );
    let matched_ignore_method = profile
        .caches()
        .cache_match(
            &first,
            &c1,
            &head_req,
            &CacheQueryOptions {
                ignore_method: true,
                ..CacheQueryOptions::default()
            },
        )
        .unwrap()
        .unwrap();
    assert_eq!(matched_ignore_method.body, b"from-c1-v1");

    // cache_keys(None) returns all requests; cache_delete with ignoreSearch deletes both.
    assert_eq!(
        profile
            .caches()
            .cache_keys(&first, &c1, None, &CacheQueryOptions::default())
            .unwrap()
            .len(),
        2
    );
    assert!(
        profile
            .caches_mut()
            .cache_delete(
                &first,
                &c1,
                &CacheRequest::get("https://cdn.example/app.js"),
                &CacheQueryOptions {
                    ignore_search: true,
                    ..CacheQueryOptions::default()
                },
            )
            .unwrap()
    );
    assert!(
        profile
            .caches()
            .cache_match_all(&first, &c1, None, &CacheQueryOptions::default())
            .unwrap()
            .is_empty()
    );

    assert!(profile.caches_mut().delete_cache(&first, &c1).unwrap());
    assert!(!profile.caches_mut().delete_cache(&first, &c1).unwrap());
    assert_eq!(profile.caches().list_caches(&first), vec![c2]);
}

#[test]
fn cache_vary_matching_and_put_validation() {
    let mut profile = Profile::ephemeral(Quotas::default());
    let key = skey("https://api.example", "https://api.example");
    let cache = u16s("api");
    profile.open_cache(&key, cache.clone()).unwrap();

    // Negative put validations per Service Workers §5.4.4.
    assert!(matches!(
        profile.cache_put(
            &key,
            &cache,
            CacheRequest::get("ftp://api.example/file"),
            CacheResponse::ok(b"x".to_vec()),
        ),
        Err(CacheError::TypeError(_))
    ));
    assert!(matches!(
        profile.cache_put(
            &key,
            &cache,
            CacheRequest::new("https://api.example/data", "POST", Vec::new()),
            CacheResponse::ok(b"x".to_vec()),
        ),
        Err(CacheError::TypeError(_))
    ));
    let mut partial = CacheResponse::ok(b"part".to_vec());
    partial.status = 206;
    assert!(matches!(
        profile.cache_put(
            &key,
            &cache,
            CacheRequest::get("https://api.example/r"),
            partial
        ),
        Err(CacheError::TypeError(_))
    ));
    let mut vary_star = CacheResponse::ok(b"star".to_vec());
    vary_star
        .headers
        .push(("Vary".to_owned(), "Accept-Encoding, *".to_owned()));
    assert!(matches!(
        profile.cache_put(
            &key,
            &cache,
            CacheRequest::get("https://api.example/v"),
            vary_star
        ),
        Err(CacheError::TypeError(_))
    ));

    // Store two variants of the same URL with Vary: Accept-Encoding, Accept-Language.
    let req_en_br = CacheRequest::new(
        "https://api.example/doc",
        "GET",
        vec![
            ("accept-encoding".to_owned(), "br".to_owned()),
            ("Accept-Language".to_owned(), "en-US".to_owned()),
            ("Accept-Language".to_owned(), "en".to_owned()),
        ],
    );
    let mut resp_en_br = CacheResponse::ok(b"english-brotli".to_vec());
    resp_en_br.headers.push((
        "vary".to_owned(),
        "Accept-Encoding, Accept-Language".to_owned(),
    ));
    profile
        .cache_put(&key, &cache, req_en_br, resp_en_br)
        .unwrap();

    let req_fr_gz = CacheRequest::new(
        "https://api.example/doc",
        "GET",
        vec![
            ("Accept-Encoding".to_owned(), "gzip".to_owned()),
            ("Accept-Language".to_owned(), "fr".to_owned()),
        ],
    );
    let mut resp_fr_gz = CacheResponse::ok(b"french-gzip".to_vec());
    resp_fr_gz
        .headers
        .push(("Vary".to_owned(), "Accept-Encoding".to_owned()));
    resp_fr_gz
        .headers
        .push(("Vary".to_owned(), "Accept-Language".to_owned()));
    profile
        .cache_put(&key, &cache, req_fr_gz, resp_fr_gz)
        .unwrap();

    // Exact combined header match selects the right variant.
    let query_en = CacheRequest::new(
        "https://api.example/doc",
        "GET",
        vec![
            ("ACCEPT-ENCODING".to_owned(), " br ".to_owned()),
            ("accept-language".to_owned(), "en-US, en".to_owned()),
        ],
    );
    assert_eq!(
        profile
            .caches()
            .cache_match(&key, &cache, &query_en, &CacheQueryOptions::default())
            .unwrap()
            .unwrap()
            .body,
        b"english-brotli"
    );

    // Mismatched or missing Vary header returns None.
    let query_miss = CacheRequest::new(
        "https://api.example/doc",
        "GET",
        vec![("Accept-Encoding".to_owned(), "br".to_owned())],
    );
    assert!(
        profile
            .caches()
            .cache_match(&key, &cache, &query_miss, &CacheQueryOptions::default())
            .unwrap()
            .is_none()
    );

    // ignoreVary matches both variants!
    let all_no_vary = profile
        .caches()
        .cache_match_all(
            &key,
            &cache,
            Some(&query_miss),
            &CacheQueryOptions {
                ignore_vary: true,
                ..CacheQueryOptions::default()
            },
        )
        .unwrap();
    assert_eq!(all_no_vary.len(), 2);

    // Putting an updated response for the en/br variant replaces ONLY en/br, keeping fr/gzip!
    let mut resp_en_v2 = CacheResponse::ok(b"english-brotli-v2".to_vec());
    resp_en_v2.headers.push((
        "Vary".to_owned(),
        "Accept-Encoding, Accept-Language".to_owned(),
    ));
    profile
        .cache_put(&key, &cache, query_en.clone(), resp_en_v2)
        .unwrap();
    assert_eq!(
        profile
            .caches()
            .cache_match(&key, &cache, &query_en, &CacheQueryOptions::default())
            .unwrap()
            .unwrap()
            .body,
        b"english-brotli-v2"
    );
    assert_eq!(
        profile
            .caches()
            .cache_keys(&key, &cache, None, &CacheQueryOptions::default())
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn cache_exact_quota_persistence_corruption_and_private_mode() {
    let dir = TempDir::new("cache-persist");
    let key = skey("https://cache.test", "https://cache.test");
    let mut cache_name = u16s("store");
    cache_name.push(0xD800); // lone surrogate UTF-16 preservation

    let req = CacheRequest::get("https://cache.test/a");
    let mut resp = CacheResponse::ok(vec![7u8; 32]);
    resp.url = "https://cache.test/a".to_owned();
    resp.response_type = CacheResponseType::Cors;
    resp.headers.push((
        "content-type".to_owned(),
        "application/octet-stream".to_owned(),
    ));

    let name_cost = cache_name.len() * 2;
    let exact_entry = entry_cost(&req, &resp);
    let exact_quota = name_cost + exact_entry;

    let quotas = Quotas {
        per_key_bytes: 1024,
        idb_cache_per_key_bytes: exact_quota,
        total_bytes: exact_quota,
        max_keys: 16,
    };

    {
        let (mut profile, recoveries) = Profile::open(&dir.0, quotas).unwrap();
        assert!(recoveries.is_empty());
        profile.open_cache(&key, cache_name.clone()).unwrap();
        profile
            .cache_put(&key, &cache_name, req.clone(), resp.clone())
            .unwrap();
        assert_eq!(profile.caches().bytes_for(&key), exact_quota);

        // 1 byte over fails atomically and leaves stored response unchanged.
        let mut too_big = resp.clone();
        too_big.body.push(9);
        assert_eq!(
            profile.cache_put(&key, &cache_name, req.clone(), too_big),
            Err(CacheError::QuotaExceeded)
        );
        assert_eq!(
            profile
                .caches()
                .cache_match(&key, &cache_name, &req, &CacheQueryOptions::default())
                .unwrap(),
            Some(resp.clone())
        );
    }

    // Reopen verifies full persistence including lone surrogate name and response metadata.
    {
        let (profile, recoveries) = Profile::open(&dir.0, quotas).unwrap();
        assert!(recoveries.is_empty());
        assert_eq!(profile.caches().list_caches(&key), vec![cache_name.clone()]);
        assert_eq!(
            profile
                .caches()
                .cache_match(&key, &cache_name, &req, &CacheQueryOptions::default())
                .unwrap(),
            Some(resp)
        );
    }

    // Corrupting the cache file quarantines it and reports a Recovery.
    let encoded_key = format!("{} {}", key.origin(), key.top_level_site());
    let cache_file = dir
        .0
        .join("cache")
        .join(hex_hash(encoded_key.as_bytes()))
        .join("caches");
    let mut raw = fs::read(&cache_file).unwrap();
    let idx = raw.len() - 6;
    raw[idx] ^= 0x11;
    fs::write(&cache_file, &raw).unwrap();
    {
        let (profile, recoveries) = Profile::open(&dir.0, quotas).unwrap();
        assert_eq!(recoveries.len(), 1);
        assert!(recoveries[0].moved_to.exists());
        assert!(profile.caches().list_caches(&key).is_empty());
    }

    // Newer format version is refused untouched.
    let mut newer = b"RUSTICPF".to_vec();
    newer.extend_from_slice(&5u32.to_le_bytes());
    newer.extend_from_slice(&0u64.to_le_bytes());
    let crc = crc32(&newer);
    newer.extend_from_slice(&crc.to_le_bytes());
    fs::write(&cache_file, &newer).unwrap();
    assert!(matches!(
        Profile::open(&dir.0, quotas),
        Err(ProfileError::NewerFormat(5))
    ));

    // Private profile keeps data in memory and never touches disk.
    let mut priv_profile = Profile::private(Quotas::default());
    priv_profile.open_cache(&key, u16s("p")).unwrap();
    priv_profile
        .cache_put(&key, &u16s("p"), req, CacheResponse::ok(b"secret".to_vec()))
        .unwrap();
    priv_profile.flush().unwrap();
}

#[test]
fn sw_scope_normalization_security_and_longest_prefix_matching() {
    assert_eq!(
        normalize_scope_url("HTTPS://Example.COM:443/a/b/../c/#frag").unwrap(),
        "https://example.com/a/c/"
    );
    assert_eq!(
        normalize_scope_url("http://example.com:80").unwrap(),
        "http://example.com/"
    );
    assert_eq!(
        default_scope_for_script("https://example.com/app/sw.js?v=1").unwrap(),
        "https://example.com/app/"
    );
    assert!(matches!(
        normalize_scope_url("file:///sw.js"),
        Err(SwError::TypeError(_))
    ));

    let mut profile = Profile::ephemeral(Quotas::default());
    let k1 = skey("https://example.com", "https://example.com");
    let k1_embedded = skey("https://example.com", "https://other.site");

    // Cross-origin script or scope rejected with SecurityError.
    assert!(matches!(
        profile.sw_register(
            &k1,
            "https://evil.com/sw.js",
            RegistrationOptions::default()
        ),
        Err(SwError::SecurityError(_))
    ));
    assert!(matches!(
        profile.sw_register(
            &k1,
            "https://example.com/app/sw.js",
            RegistrationOptions {
                scope_url: Some("https://example.com/".to_owned()),
                ..RegistrationOptions::default()
            }
        ),
        Err(SwError::SecurityError(_))
    ));
    // Only secure contexts register: plain http is refused, loopback is not.
    for (origin, allowed) in [
        ("http://example.com", false),
        ("http://127.0.0.1:8080", true),
        ("http://127.1", true),
        ("http://127.0.1:8080", true),
        ("http://localhost", true),
        ("http://localhost.", true),
        ("http://app.localhost:3000", true),
        ("http://[::1]:8000", true),
        ("http://[0:0:0:0:0:0:0:1]:8000", true),
        ("http://127.example.com", false),
    ] {
        let key = skey(origin, origin);
        let result = profile.sw_register(
            &key,
            &format!("{origin}/sw.js"),
            RegistrationOptions::default(),
        );
        if allowed {
            assert!(result.is_ok(), "{origin}: {result:?}");
        } else {
            assert!(
                matches!(result, Err(SwError::SecurityError(_))),
                "{origin}: {result:?}"
            );
        }
    }
    // Encoded slash rejected.
    assert!(matches!(
        profile.sw_register(
            &k1,
            "https://example.com/app%2fsw.js",
            RegistrationOptions::default()
        ),
        Err(SwError::SecurityError(_))
    ));

    // Service-Worker-Allowed widens scope cleanly.
    profile
        .sw_register(
            &k1,
            "https://example.com/static/sw-root.js",
            RegistrationOptions {
                scope_url: Some("https://example.com/".to_owned()),
                service_worker_allowed: Some("/".to_owned()),
                ..RegistrationOptions::default()
            },
        )
        .unwrap();
    profile
        .sw_register(
            &k1,
            "https://example.com/app/sw.js",
            RegistrationOptions::default(),
        )
        .unwrap();
    profile
        .sw_register(
            &k1,
            "https://example.com/app/admin/sw.js",
            RegistrationOptions {
                script_type: WorkerType::Module,
                update_via_cache: UpdateViaCacheMode::None,
                ..RegistrationOptions::default()
            },
        )
        .unwrap();

    // Longest-prefix matching chooses the deepest matching scope.
    assert_eq!(
        profile
            .service_workers()
            .match_registration(&k1, "https://example.com/home")
            .unwrap()
            .scope_url,
        "https://example.com/"
    );
    assert_eq!(
        profile
            .service_workers()
            .match_registration(&k1, "https://example.com/app/page?x=1#top")
            .unwrap()
            .scope_url,
        "https://example.com/app/"
    );
    assert_eq!(
        profile
            .service_workers()
            .match_registration(&k1, "https://example.com/app/admin/users")
            .unwrap()
            .scope_url,
        "https://example.com/app/admin/"
    );
    // Prefix match is strict: "/app2" must match "/", NOT "/app/".
    assert_eq!(
        profile
            .service_workers()
            .match_registration(&k1, "https://example.com/app2/index.html")
            .unwrap()
            .scope_url,
        "https://example.com/"
    );
    // Third-party partition is isolated.
    assert!(
        profile
            .service_workers()
            .match_registration(&k1_embedded, "https://example.com/app/page")
            .is_none()
    );
}

#[test]
fn sw_lifecycle_update_unregister_and_persistence() {
    let dir = TempDir::new("sw-persist");
    let key = skey("https://pwa.example", "https://pwa.example");
    let scope = "https://pwa.example/app/";
    let script_v1 = b"self.addEventListener('fetch', () => {});".to_vec();
    let script_v2 =
        b"self.addEventListener('fetch', (e) => e.respondWith(fetch(e.request)));".to_vec();

    {
        let (mut profile, recoveries) = Profile::open(&dir.0, Quotas::default()).unwrap();
        assert!(recoveries.is_empty());

        let reg = profile
            .sw_register(
                &key,
                "https://pwa.example/app/sw.js",
                RegistrationOptions {
                    script_type: WorkerType::Module,
                    update_via_cache: UpdateViaCacheMode::All,
                    ..RegistrationOptions::default()
                },
            )
            .unwrap();
        assert_eq!(
            reg.installing.as_ref().unwrap().state,
            ServiceWorkerState::Parsed
        );

        // Cannot skip directly to finish_install before begin_install.
        assert!(matches!(
            profile
                .service_workers_mut()
                .finish_install(&key, scope, true),
            Err(SwError::TypeError(_))
        ));

        // Full lifecycle: Parsed -> Installing -> Installed (waiting) -> Activating -> Activated.
        let reg = profile
            .sw_begin_install(&key, scope, Some(script_v1.clone()))
            .unwrap();
        assert_eq!(
            reg.installing.as_ref().unwrap().state,
            ServiceWorkerState::Installing
        );

        let reg = profile
            .service_workers_mut()
            .finish_install(&key, scope, true)
            .unwrap()
            .unwrap();
        assert!(reg.installing.is_none());
        assert_eq!(
            reg.waiting.as_ref().unwrap().state,
            ServiceWorkerState::Installed
        );

        let reg = profile
            .service_workers_mut()
            .begin_activate(&key, scope)
            .unwrap();
        assert!(reg.waiting.is_none());
        assert_eq!(
            reg.active.as_ref().unwrap().state,
            ServiceWorkerState::Activating
        );

        let reg = profile
            .service_workers_mut()
            .finish_activate(&key, scope, true)
            .unwrap()
            .unwrap();
        assert_eq!(
            reg.active.as_ref().unwrap().state,
            ServiceWorkerState::Activated
        );

        // Byte-identical update check is a no-op (updates last_update_check_ms only).
        let (reg_same, changed) = profile
            .sw_update(&key, scope, Some(script_v1.clone()), 1_700_000_000_000)
            .unwrap();
        assert!(!changed);
        assert!(reg_same.installing.is_none());
        assert_eq!(reg_same.last_update_check_ms, Some(1_700_000_000_000));

        // Changed script stages a new Parsed worker in installing while active keeps running.
        let (reg_new, changed) = profile
            .sw_update(&key, scope, Some(script_v2.clone()), 1_700_000_060_000)
            .unwrap();
        assert!(changed);
        assert_eq!(
            reg_new.installing.as_ref().unwrap().state,
            ServiceWorkerState::Parsed
        );
        assert_eq!(
            reg_new.active.as_ref().unwrap().state,
            ServiceWorkerState::Activated
        );

        // If the new worker fails install, the active worker remains intact!
        profile
            .sw_begin_install(&key, scope, Some(script_v2))
            .unwrap();
        let after_fail = profile
            .service_workers_mut()
            .finish_install(&key, scope, false)
            .unwrap()
            .unwrap();
        assert!(after_fail.installing.is_none());
        assert_eq!(
            after_fail.active.as_ref().unwrap().state,
            ServiceWorkerState::Activated
        );
    }

    // Reopen verifies active worker & metadata persisted durably.
    {
        let (mut profile, recoveries) = Profile::open(&dir.0, Quotas::default()).unwrap();
        assert!(recoveries.is_empty());
        let reg = profile
            .service_workers()
            .match_registration(&key, "https://pwa.example/app/index.html")
            .unwrap();
        assert_eq!(reg.update_via_cache, UpdateViaCacheMode::All);
        assert_eq!(reg.last_update_check_ms, Some(1_700_000_060_000));
        let active = reg.active.as_ref().unwrap();
        assert_eq!(active.state, ServiceWorkerState::Activated);
        assert_eq!(active.script_type, WorkerType::Module);
        assert_eq!(active.script_source.as_deref(), Some(script_v1.as_slice()));

        // mark_unregistering stops matching new clients; unregister removes completely.
        assert!(
            profile
                .service_workers_mut()
                .mark_unregistering(&key, scope)
                .unwrap()
        );
        assert!(
            profile
                .service_workers()
                .match_registration(&key, "https://pwa.example/app/index.html")
                .is_none()
        );
        assert!(
            profile
                .service_workers_mut()
                .unregister(&key, scope)
                .unwrap()
        );
        assert_eq!(profile.service_workers().bytes_for(&key), 0);
    }

    // Reopen confirms unregistration persisted.
    let (profile, recoveries) = Profile::open(&dir.0, Quotas::default()).unwrap();
    assert!(recoveries.is_empty());
    assert!(profile.service_workers().get_registrations(&key).is_empty());
}

#[test]
fn unified_quota_estimate_persist_lru_eviction_and_clear_site_data() {
    let dir = TempDir::new("unified-quota");
    let k_persisted = skey("https://keep.example", "https://keep.example");
    let k_active_tx = skey("https://busy.example", "https://busy.example");
    let k_lru = skey("https://old.example", "https://old.example");
    let k_mru = skey("https://recent.example", "https://recent.example");
    let k_third_party = skey("https://recent.example", "https://third.site");

    let quotas = Quotas {
        per_key_bytes: 1024,
        idb_cache_per_key_bytes: 4096,
        total_bytes: 2048,
        max_keys: 32,
    };

    // Private profile never grants persist().
    let mut priv_profile = Profile::private(quotas);
    assert!(!priv_profile.persist(&k_persisted).unwrap());
    assert!(!priv_profile.persisted(&k_persisted));
    assert_eq!(
        priv_profile.persistence_mode(&k_persisted),
        PersistenceMode::BestEffort
    );

    {
        let (mut profile, recoveries) = Profile::open(&dir.0, quotas).unwrap();
        assert!(recoveries.is_empty());

        // Populate k_persisted first (oldest LRU), then mark persistent!
        profile
            .set_local(&k_persisted, &u16s("a"), &u16s("1234567890"))
            .unwrap();
        assert!(profile.persist(&k_persisted).unwrap());
        assert!(profile.persisted(&k_persisted));
        assert_eq!(
            profile.persistence_mode(&k_persisted),
            PersistenceMode::Persistent
        );

        // Populate k_active_tx second (will hold an open IDB tx during eviction).
        let open_busy = profile
            .idb_mut()
            .open_database(&k_active_tx, u16s("db"), Some(1))
            .unwrap();
        let tx_b = open_busy.upgrade_tx.unwrap();
        profile
            .idb_mut()
            .create_object_store(tx_b, u16s("s"), ObjectStoreOptions::default())
            .unwrap();
        profile
            .idb_mut()
            .put(
                tx_b,
                &u16s("s"),
                Some(IdbKey::number(1.0).unwrap()),
                vec![1u8; 100],
                BTreeMap::new(),
            )
            .unwrap();
        profile.commit_idb_transaction(tx_b).unwrap();

        // Populate k_lru across ALL FOUR subsystems (localStorage + IDB + Cache + SW)!
        profile
            .set_local(&k_lru, &u16s("lk"), &u16s("local-val"))
            .unwrap();
        let open_lru = profile
            .idb_mut()
            .open_database(&k_lru, u16s("db"), Some(1))
            .unwrap();
        let tx_l = open_lru.upgrade_tx.unwrap();
        profile
            .idb_mut()
            .create_object_store(tx_l, u16s("s"), ObjectStoreOptions::default())
            .unwrap();
        profile
            .idb_mut()
            .put(
                tx_l,
                &u16s("s"),
                Some(IdbKey::from_utf8("k")),
                vec![2u8; 120],
                BTreeMap::new(),
            )
            .unwrap();
        profile.commit_idb_transaction(tx_l).unwrap();
        profile.open_cache(&k_lru, u16s("c")).unwrap();
        profile
            .cache_put(
                &k_lru,
                &u16s("c"),
                CacheRequest::get("https://old.example/x"),
                CacheResponse::ok(vec![3u8; 80]),
            )
            .unwrap();
        profile
            .sw_register(
                &k_lru,
                "https://old.example/sw.js",
                RegistrationOptions::default(),
            )
            .unwrap();
        profile
            .sw_begin_install(&k_lru, "https://old.example/", Some(vec![4u8; 60]))
            .unwrap();

        // Check unified StorageEstimate breakdown for k_lru!
        let est = profile.estimate(&k_lru);
        assert!(est.usage_details.local_storage > 0);
        assert!(est.usage_details.indexed_db > 0);
        assert!(est.usage_details.caches > 0);
        assert!(est.usage_details.service_workers > 0);
        assert_eq!(est.usage as usize, est.usage_details.total());
        assert_eq!(est.quota as usize, quotas.total_bytes);

        // Populate k_mru and k_third_party most recently.
        profile
            .set_local(&k_mru, &u16s("rk"), &u16s("recent"))
            .unwrap();
        profile.open_cache(&k_mru, u16s("rc")).unwrap();
        profile
            .cache_put(
                &k_mru,
                &u16s("rc"),
                CacheRequest::get("https://recent.example/a"),
                CacheResponse::ok(vec![5u8; 100]),
            )
            .unwrap();
        profile
            .set_local(&k_third_party, &u16s("tp"), &u16s("embedded"))
            .unwrap();

        // Open an active ReadOnly transaction on k_active_tx so it is protected from eviction.
        let active_ro = profile
            .idb_mut()
            .begin_transaction(
                &k_active_tx,
                &u16s("db"),
                vec![u16s("s")],
                TransactionMode::ReadOnly,
            )
            .unwrap();

        // Trigger global storage pressure needing room that evicting k_lru alone satisfies.
        let used_before = profile.used_bytes();
        let lru_usage = profile.estimate(&k_lru).usage as usize;
        let current_room = quotas.total_bytes - used_before;
        let needed = current_room + lru_usage / 2;

        let report = profile
            .evict_under_pressure(needed, Some(&k_third_party))
            .unwrap();
        assert_eq!(report.evicted_keys, vec![k_lru.clone()]);
        assert_eq!(report.freed_bytes, lru_usage);

        // k_lru was cleared atomically across ALL 4 subsystems.
        assert_eq!(profile.estimate(&k_lru).usage, 0);
        assert!(profile.local_storage(&k_lru).is_none());
        assert!(profile.idb().list_databases(&k_lru).is_empty());
        assert!(profile.caches().list_caches(&k_lru).is_empty());
        assert!(
            profile
                .service_workers()
                .get_registrations(&k_lru)
                .is_empty()
        );

        // k_persisted, k_active_tx, k_mru, and k_third_party all survived!
        assert!(profile.local_storage(&k_persisted).is_some());
        assert!(!profile.idb().list_databases(&k_active_tx).is_empty());
        assert!(profile.local_storage(&k_mru).is_some());
        assert!(profile.local_storage(&k_third_party).is_some());

        profile.commit_idb_transaction(active_ro).unwrap();

        // Clear-Site-Data for origin "https://recent.example" clears BOTH k_mru and k_third_party!
        let cleared = profile
            .clear_origin_detailed("https://recent.example")
            .unwrap();
        assert_eq!(cleared.cleared_keys, 2);
        assert!(cleared.freed_bytes > 0);
        assert_eq!(profile.estimate(&k_mru).usage, 0);
        assert_eq!(profile.estimate(&k_third_party).usage, 0);
        // Other origins untouched.
        assert!(profile.local_storage(&k_persisted).is_some());

        profile.flush().unwrap();
    }

    // Reopen verifies persisted() grant and post-eviction/clear state survived on disk!
    let (profile, recoveries) = Profile::open(&dir.0, quotas).unwrap();
    assert!(recoveries.is_empty());
    assert!(profile.persisted(&k_persisted));
    assert_eq!(profile.estimate(&k_lru).usage, 0);
    assert_eq!(profile.estimate(&k_mru).usage, 0);
    assert_eq!(profile.estimate(&k_third_party).usage, 0);
    assert!(profile.local_storage(&k_persisted).is_some());
    assert!(!profile.idb().list_databases(&k_active_tx).is_empty());
}
