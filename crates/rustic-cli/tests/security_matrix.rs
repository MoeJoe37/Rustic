//! M10 automated security & privacy matrix gate (`security.brave`,
//! `security.privacy`, `security.updates`).
//!
//! Verifies end-to-end M10 invariants across crates:
//! - Default privacy defenses: tracking-parameter stripping, bounce-tracking
//!   clearance and user-interaction exemption, `Sec-GPC: 1`, and cross-site
//!   referrer downgrade trimming (`rustic-net::privacy`).
//! - `Alt-Svc` origin pinning, top-level-site partition isolation, and
//!   `Alt-Svc: clear` reset (`rustic-net` HTTP/3 transport; `AltSvcCache`'s
//!   `RALTSVC1` binary snapshot round-trip and atomic corruption rejection are
//!   tested in `rustic-net`'s `h3::alt_svc` unit tests, `TD-262`).
//! - Authenticated Ed25519 updates: canonical manifest verification,
//!   anti-rollback, expiry, key rotation/revocation, and atomic rollback on
//!   failed smoke checks (`rustic-cli::updates`).
//! - `[SecureContext]` enforcement (including URL-Standard shorthand loopback
//!   forms via `rustic-url`, `TD-263`) and cross-site `StorageKey` partitioning
//!   across Service Workers and Cache Storage (`rustic-storage`).

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use rustic_cli::updates::{
    DEFAULT_BINARY_NAME, TrustStore, UPDATE_MANIFEST_FORMAT_VERSION, UpdateChannel, UpdateError,
    UpdateManifest, UpdateState, stage_and_apply_update, verify_update,
};
use rustic_net::crypto::{SigningKey, sha256};
use rustic_net::fixture::{FixtureServer, H3Options, Reply};
use rustic_net::mixed_content::is_secure_context;
use rustic_net::privacy::{
    BounceTracker, PrivacyPolicy, apply_default_privacy_headers, strip_tracking_parameters,
    strip_tracking_parameters_with_policy, trim_cross_site_referrer,
};
use rustic_net::tls::TlsConfig;
use rustic_net::{Headers, HttpVersion, NetworkPolicy, Request, Transport, TransportLimits};
use rustic_storage::cache::{CacheQueryOptions, CacheRequest, CacheResponse};
use rustic_storage::sw::{RegistrationOptions, SwError};
use rustic_storage::{Profile, Quotas, StorageKey};
use rustic_url::Url;

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "rustic-security-matrix-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn security_matrix_privacy_defaults_tracking_bounce_gpc_and_referrer() {
    let default_policy = PrivacyPolicy::default();
    assert!(default_policy.strip_tracking_params);
    assert!(default_policy.bounce_tracking_mitigation);
    assert!(default_policy.global_privacy_control);
    assert!(default_policy.cross_site_referrer_trimming);
    assert!(default_policy.farbling_enabled);

    let disabled_policy = PrivacyPolicy::disabled();
    assert!(!disabled_policy.strip_tracking_params);
    assert!(!disabled_policy.bounce_tracking_mitigation);
    assert!(!disabled_policy.global_privacy_control);
    assert!(!disabled_policy.cross_site_referrer_trimming);
    assert!(!disabled_policy.farbling_enabled);

    // Tracking query parameters are stripped case-insensitively while non-tracking
    // parameters, order, and fragments remain intact.
    let tracked = Url::parse(
        "https://shop.example/item?id=42&fbclid=abc123&FBCLID=dup&sort=asc&gclid=xyz&ttclid=9#reviews",
        None,
    )
    .unwrap();
    let stripped = strip_tracking_parameters(&tracked);
    assert_eq!(
        stripped.serialize(),
        "https://shop.example/item?id=42&sort=asc#reviews"
    );
    assert_eq!(
        strip_tracking_parameters_with_policy(&tracked, &disabled_policy).serialize(),
        tracked.serialize()
    );

    // Non-HTTP(S) URLs are untouched.
    let data_url = Url::parse("data:text/plain,fbclid=1", None).unwrap();
    assert_eq!(
        strip_tracking_parameters(&data_url).serialize(),
        data_url.serialize()
    );

    // BounceTracker flags stateful non-interactive redirect intermediaries and
    // exempts origins with user interaction (both before and after detection).
    let grace = Duration::from_secs(60);
    let mut tracker = BounceTracker::new(grace);
    let t0 = Instant::now();
    tracker.record_user_interaction("https://sso.example", t0);

    tracker.begin_navigation("https://news.example");
    tracker.note_redirect_hop("https://bounce.tracker.example", true);
    tracker.note_redirect_hop("https://sso.example", true);
    tracker.note_redirect_hop("https://stateless.example", false);
    tracker.commit_navigation("https://dest.example", t0);

    assert_eq!(tracker.pending_count(), 1);
    assert!(
        tracker
            .due_for_clearance(t0 + Duration::from_secs(30))
            .is_empty()
    );
    assert_eq!(
        tracker.drain_due_for_clearance(t0 + grace),
        vec!["https://bounce.tracker.example".to_owned()]
    );
    assert_eq!(tracker.pending_count(), 0);

    // Subsequent user interaction cancels a pending clearance flag.
    tracker.record_redirect_chain(
        &[
            ("https://news.example", false),
            ("https://late-interact.example", true),
            ("https://dest.example", false),
        ],
        t0,
    );
    assert_eq!(tracker.pending_count(), 1);
    tracker.record_user_interaction("https://late-interact.example", t0 + Duration::from_secs(5));
    assert_eq!(tracker.pending_count(), 0);
    assert!(tracker.due_for_clearance(t0 + grace).is_empty());

    // Sec-GPC: 1 is emitted without duplication when enabled, and omitted when disabled.
    let mut headers = Headers::new();
    apply_default_privacy_headers(&mut headers, &disabled_policy);
    assert_eq!(headers.get("Sec-GPC"), None);
    apply_default_privacy_headers(&mut headers, &default_policy);
    apply_default_privacy_headers(&mut headers, &default_policy);
    assert_eq!(headers.get_all("Sec-GPC").count(), 1);
    assert_eq!(headers.get("Sec-GPC"), Some(&b"1"[..]));

    // strict-origin-when-cross-origin trims cross-origin paths and strips HTTPS->HTTP.
    let from = Url::parse("https://app.example/private/path?secret=1#frag", None).unwrap();
    let same = Url::parse("https://app.example/other", None).unwrap();
    let cross_https = Url::parse("https://partner.example/landing", None).unwrap();
    let cross_http = Url::parse("http://insecure.example/landing", None).unwrap();
    assert_eq!(
        trim_cross_site_referrer(&from, &same).as_deref(),
        Some("https://app.example/private/path?secret=1")
    );
    assert_eq!(
        trim_cross_site_referrer(&from, &cross_https).as_deref(),
        Some("https://app.example/")
    );
    assert_eq!(trim_cross_site_referrer(&from, &cross_http), None);
}

#[test]
fn security_matrix_alt_svc_persistence_and_origin_isolation() {
    let tls = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../rustic-net/tests/fixtures/tls/"
    );
    let cert = fs::read(format!("{tls}good.pem")).unwrap();
    let key = fs::read(format!("{tls}good.key")).unwrap();
    let ca = fs::read(format!("{tls}ca.pem")).unwrap();

    let server = FixtureServer::start_h3(
        [(
            "/ping",
            Reply::response(200, &[("Content-Type", "text/plain")], b"pong"),
        )],
        &cert,
        &key,
        H3Options::default(),
    )
    .unwrap();
    let origin = format!("https://a.test:{}", server.address().port());
    let mut policy = NetworkPolicy::deny_all();
    policy
        .allow(&Url::parse(&origin, None).unwrap(), server.address())
        .unwrap();
    let transport = Transport::new(policy, TransportLimits::default())
        .unwrap()
        .with_tls(TlsConfig::with_roots_pem(&ca).unwrap());

    let make_req = |partition: &str| {
        let mut req = Request::get(Url::parse(&format!("{origin}/ping"), None).unwrap()).unwrap();
        req.set_connection_partition(partition);
        req
    };

    // First request under site-a learns Alt-Svc over HTTP/2; second upgrades to HTTP/3.
    let (head1, body1) = transport
        .start(make_req("https://site-a.test"))
        .unwrap()
        .collect()
        .unwrap();
    assert_eq!(head1.version(), HttpVersion::Http2);
    assert_eq!(body1, b"pong");

    let (head2, body2) = transport
        .start(make_req("https://site-a.test"))
        .unwrap()
        .collect()
        .unwrap();
    assert_eq!(head2.version(), HttpVersion::Http3);
    assert_eq!(body2, b"pong");

    // A different top-level-site partition must not inherit site-a's Alt-Svc entry.
    let (head_other, _) = transport
        .start(make_req("https://site-b.test"))
        .unwrap()
        .collect()
        .unwrap();
    assert_eq!(head_other.version(), HttpVersion::Http2);

    // Cross-host Alt-Svc advertisements are ignored (origin-pinned).
    let cross_host = FixtureServer::start_h3(
        [(
            "/ping",
            Reply::response(200, &[("Content-Type", "text/plain")], b"pong"),
        )],
        &cert,
        &key,
        H3Options {
            alt_svc: Some("h3=\"evil.test:443\"".to_owned()),
            ..H3Options::default()
        },
    )
    .unwrap();
    let ch_origin = format!("https://a.test:{}", cross_host.address().port());
    let mut ch_policy = NetworkPolicy::deny_all();
    ch_policy
        .allow(&Url::parse(&ch_origin, None).unwrap(), cross_host.address())
        .unwrap();
    let ch_transport = Transport::new(ch_policy, TransportLimits::default())
        .unwrap()
        .with_tls(TlsConfig::with_roots_pem(&ca).unwrap());
    let ch_url = Url::parse(&format!("{ch_origin}/ping"), None).unwrap();
    let (h1, _) = ch_transport
        .start(Request::get(ch_url.clone()).unwrap())
        .unwrap()
        .collect()
        .unwrap();
    let (h2, _) = ch_transport
        .start(Request::get(ch_url).unwrap())
        .unwrap()
        .collect()
        .unwrap();
    assert_eq!(h1.version(), HttpVersion::Http2);
    assert_eq!(h2.version(), HttpVersion::Http2);

    // `Alt-Svc: clear` forgets the alternative and returns to HTTP/2.
    let clearing = FixtureServer::start_h3(
        [(
            "/ping",
            Reply::response(200, &[("Content-Type", "text/plain")], b"pong"),
        )],
        &cert,
        &key,
        H3Options {
            alt_svc: Some("clear".to_owned()),
            ..H3Options::default()
        },
    )
    .unwrap();
    let cl_origin = format!("https://a.test:{}", clearing.address().port());
    let mut cl_policy = NetworkPolicy::deny_all();
    cl_policy
        .allow(&Url::parse(&cl_origin, None).unwrap(), clearing.address())
        .unwrap();
    let cl_transport = Transport::new(cl_policy, TransportLimits::default())
        .unwrap()
        .with_tls(TlsConfig::with_roots_pem(&ca).unwrap());
    let cl_url = Url::parse(&format!("{cl_origin}/ping"), None).unwrap();
    let _ = cl_transport
        .start(Request::get(cl_url.clone()).unwrap())
        .unwrap()
        .collect()
        .unwrap();
    let (after_clear, _) = cl_transport
        .start(Request::get(cl_url).unwrap())
        .unwrap()
        .collect()
        .unwrap();
    assert_eq!(after_clear.version(), HttpVersion::Http2);
}

#[test]
fn security_matrix_signed_updates_and_anti_rollback() {
    let key_v1 = SigningKey::from_seed(&[0x11; 32]).unwrap();
    let key_v2 = SigningKey::from_seed(&[0x22; 32]).unwrap();
    let mut trust = TrustStore::new();
    trust
        .add_active_key("release-2026-v1", key_v1.public_key())
        .unwrap();

    let state = UpdateState {
        installed_version: "0.9.0-beta.1".to_owned(),
        installed_sequence: 10,
        channel: UpdateChannel::Beta,
        target: "x86_64-unknown-linux-gnu".to_owned(),
    };
    let now_unix = 1_796_000_000;
    let artifact = b"rustic-binary-payload-v0.10.0-beta.1";

    let build_manifest = |seq: u64, key_id: &str, signer: &SigningKey, expires: u64| {
        let mut manifest = UpdateManifest {
            format_version: UPDATE_MANIFEST_FORMAT_VERSION,
            version: "0.10.0-beta.1".to_owned(),
            sequence: seq,
            channel: UpdateChannel::Beta,
            target: "x86_64-unknown-linux-gnu".to_owned(),
            artifact_url: "https://releases.rustic.example/rustic-0.10.0-beta.1.bin".to_owned(),
            artifact_sha256: sha256(artifact),
            artifact_bytes: u64::try_from(artifact.len()).unwrap(),
            expires_unix: expires,
            release_notes_url: "https://releases.rustic.example/notes/0.10.0-beta.1".to_owned(),
            key_id: key_id.to_owned(),
            signature: [0u8; 64],
        };
        manifest.sign_with(signer);
        manifest
    };

    // Valid canonical manifest round-trips and verifies.
    let valid = build_manifest(11, "release-2026-v1", &key_v1, now_unix + 3600);
    let parsed = UpdateManifest::parse(&valid.to_canonical_string()).unwrap();
    let verified = verify_update(&parsed, artifact, &trust, &state, now_unix).unwrap();
    assert_eq!(verified.manifest().sequence, 11);

    // Tampered signature is rejected.
    let mut tampered = valid.clone();
    tampered.signature[0] ^= 0xFF;
    assert_eq!(
        verify_update(&tampered, artifact, &trust, &state, now_unix),
        Err(UpdateError::InvalidSignature)
    );

    // Anti-rollback rejects equal or lower sequence numbers.
    let rollback = build_manifest(10, "release-2026-v1", &key_v1, now_unix + 3600);
    assert_eq!(
        verify_update(&rollback, artifact, &trust, &state, now_unix),
        Err(UpdateError::RollbackDetected {
            manifest_sequence: 10,
            installed_sequence: 10,
        })
    );

    // Expired manifest is rejected.
    let expired = build_manifest(11, "release-2026-v1", &key_v1, now_unix - 1);
    assert_eq!(
        verify_update(&expired, artifact, &trust, &state, now_unix),
        Err(UpdateError::Expired {
            expires_unix: now_unix - 1,
            now_unix,
        })
    );

    // Key rotation (staged -> promoted) and permanent revocation of the old key.
    trust
        .add_staged_key("release-2026-v2", key_v2.public_key())
        .unwrap();
    trust.promote_staged_key("release-2026-v2").unwrap();
    trust.revoke_key("release-2026-v1");

    assert_eq!(
        verify_update(&valid, artifact, &trust, &state, now_unix),
        Err(UpdateError::RevokedKey("release-2026-v1".to_owned()))
    );
    let rotated = build_manifest(12, "release-2026-v2", &key_v2, now_unix + 3600);
    let verified_v2 = verify_update(&rotated, artifact, &trust, &state, now_unix).unwrap();

    // Atomic staged apply rolls back automatically when the post-install smoke check fails.
    let dir = TempDir::new("updates");
    let staging = dir.path().join("staging");
    let install = dir.path().join("install");
    fs::create_dir_all(&install).unwrap();
    let binary_path = install.join(DEFAULT_BINARY_NAME);
    let original_binary = b"rustic-binary-payload-v0.9.0-beta.1";
    fs::write(&binary_path, original_binary).unwrap();

    let failed = stage_and_apply_update(&staging, &install, &verified_v2, |_| {
        Err("smoke check exit 1".to_owned())
    });
    assert!(matches!(
        failed,
        Err(UpdateError::SmokeCheckFailed {
            rolled_back: true,
            ..
        })
    ));
    assert_eq!(fs::read(&binary_path).unwrap(), original_binary);

    // Passing smoke check commits the verified update atomically.
    let report = stage_and_apply_update(&staging, &install, &verified_v2, |installed| {
        let on_disk = fs::read(installed).map_err(|e| e.to_string())?;
        if on_disk == artifact {
            Ok(())
        } else {
            Err("unexpected installed bytes".to_owned())
        }
    })
    .unwrap();
    assert_eq!(report.sequence, 12);
    assert_eq!(fs::read(&binary_path).unwrap(), artifact);
}

#[test]
fn security_matrix_storage_secure_context_and_partitioning() {
    // W3C Secure Contexts matrix including URL-Standard loopback forms (TD-263)
    // and ancestor secure-context propagation.
    let https_origin = Url::parse("https://app.example/", None).unwrap().origin();
    let localhost_origin = Url::parse("http://localhost:8080/", None).unwrap().origin();
    let ipv4_loopback = Url::parse("http://127.0.0.1/", None).unwrap().origin();
    let ipv4_shorthand = Url::parse("http://127.1/", None).unwrap().origin();
    let ipv6_loopback = Url::parse("http://[::1]:3000/", None).unwrap().origin();
    let insecure_origin = Url::parse("http://app.example/", None).unwrap().origin();

    assert!(is_secure_context(&https_origin, None));
    assert!(is_secure_context(&https_origin, Some(true)));
    assert!(!is_secure_context(&https_origin, Some(false)));
    assert!(is_secure_context(&localhost_origin, None));
    assert!(is_secure_context(&ipv4_loopback, None));
    assert!(is_secure_context(&ipv4_shorthand, None));
    assert!(is_secure_context(&ipv6_loopback, None));
    assert!(!is_secure_context(&insecure_origin, None));

    let mut profile = Profile::ephemeral(Quotas::default());

    // Service Worker registration accepts HTTPS and URL-Standard loopback forms,
    // and rejects non-secure HTTP origins with SecurityError.
    let loopback_key = StorageKey::new("http://127.0.0.1", "http://127.0.0.1").unwrap();
    let loopback_reg = profile
        .sw_register(
            &loopback_key,
            "http://127.1/app/sw.js",
            RegistrationOptions::default(),
        )
        .unwrap();
    assert_eq!(loopback_reg.scope_url, "http://127.0.0.1/app/");

    let insecure_key = StorageKey::new("http://app.example", "http://app.example").unwrap();
    let insecure_err = profile
        .sw_register(
            &insecure_key,
            "http://app.example/sw.js",
            RegistrationOptions::default(),
        )
        .unwrap_err();
    assert!(matches!(insecure_err, SwError::SecurityError(_)));

    // Cross-site StorageKey partitioning isolates both Service Worker registrations
    // and Cache Storage entries for the same embedded origin.
    let key_site_a = StorageKey::new("https://cdn.example", "https://site-a.test").unwrap();
    let key_site_b = StorageKey::new("https://cdn.example", "https://site-b.test").unwrap();

    profile
        .sw_register(
            &key_site_a,
            "https://cdn.example/sw.js",
            RegistrationOptions::default(),
        )
        .unwrap();
    assert_eq!(
        profile
            .service_workers()
            .get_registrations(&key_site_a)
            .len(),
        1
    );
    assert!(
        profile
            .service_workers()
            .get_registrations(&key_site_b)
            .is_empty()
    );

    let cache_name: Vec<u16> = "v1".encode_utf16().collect();
    profile.open_cache(&key_site_a, cache_name.clone()).unwrap();
    profile
        .cache_put(
            &key_site_a,
            &cache_name,
            CacheRequest::get("https://cdn.example/data.json"),
            CacheResponse::ok(b"{\"secret\":true}".to_vec()),
        )
        .unwrap();
    assert!(
        profile
            .caches()
            .match_storage(
                &key_site_a,
                &CacheRequest::get("https://cdn.example/data.json"),
                &CacheQueryOptions::default()
            )
            .is_some()
    );
    assert!(
        profile
            .caches()
            .match_storage(
                &key_site_b,
                &CacheRequest::get("https://cdn.example/data.json"),
                &CacheQueryOptions::default()
            )
            .is_none()
    );
}
