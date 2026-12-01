//! Integration tests for M10 `security.privacy`:
//! - Default `PrivacyPolicy` toggles
//! - Cross-site tracking query parameter stripping
//! - Bounce-tracking detection, user-interaction exemption, and clearance scheduling
//! - Global Privacy Control (`Sec-GPC: 1`) header injection
//! - Cross-site referrer trimming (`strict-origin-when-cross-origin`)

use std::time::{Duration, Instant};

use rustic_net::Headers;
use rustic_net::privacy::{
    BounceTracker, DEFAULT_BOUNCE_GRACE_PERIOD, PrivacyPolicy, TRACKING_PARAMETERS,
    apply_default_privacy_headers, is_tracking_parameter, strip_tracking_parameters,
    strip_tracking_parameters_with_policy, trim_cross_site_referrer,
};
use rustic_url::Url;

fn url(input: &str) -> Url {
    Url::parse(input, None).expect("valid test URL")
}

#[test]
fn privacy_policy_enables_all_defenses_by_default() {
    let policy = PrivacyPolicy::default();
    assert!(policy.strip_tracking_params);
    assert!(policy.bounce_tracking_mitigation);
    assert!(policy.global_privacy_control);
    assert!(policy.cross_site_referrer_trimming);
    assert!(policy.farbling_enabled);

    let off = PrivacyPolicy::disabled();
    assert!(!off.strip_tracking_params);
    assert!(!off.bounce_tracking_mitigation);
    assert!(!off.global_privacy_control);
    assert!(!off.cross_site_referrer_trimming);
    assert!(!off.farbling_enabled);
}

#[test]
fn strip_tracking_parameters_removes_all_known_trackers_and_preserves_order() {
    // Every declared tracking parameter is stripped (including uppercase variants).
    for &param in TRACKING_PARAMETERS {
        assert!(is_tracking_parameter(param));
        assert!(is_tracking_parameter(&param.to_ascii_uppercase()));
        let input = url(&format!(
            "https://shop.example/item?page=2&{param}=abc123&sort=price#details"
        ));
        let cleaned = strip_tracking_parameters(&input);
        assert_eq!(
            cleaned.serialize(),
            "https://shop.example/item?page=2&sort=price#details",
            "failed to strip {param}"
        );
    }

    // Multiple trackers interleaved with non-tracking parameters preserve exact order.
    let mixed = url(
        "https://news.example/article?id=42&fbclid=xyz&ref=home&gclid=999&FBCLID=dup&lang=en&ttclid=0#top",
    );
    assert_eq!(
        strip_tracking_parameters(&mixed).serialize(),
        "https://news.example/article?id=42&ref=home&lang=en#top"
    );

    // Stripping all query parameters removes the `?` cleanly while keeping fragment.
    let only_trackers = url("https://site.example/path?fbclid=1&mkt_tok=2#sec");
    assert_eq!(
        strip_tracking_parameters(&only_trackers).serialize(),
        "https://site.example/path#sec"
    );

    // Non-tracking parameters, no-query URLs, and non-HTTP(S) schemes are untouched.
    let clean = url("https://site.example/search?q=rust+browser&page=1");
    assert_eq!(strip_tracking_parameters(&clean), clean);
    let no_query = url("https://site.example/docs");
    assert_eq!(strip_tracking_parameters(&no_query), no_query);
    let data_url = url("data:text/plain,fbclid=1");
    assert_eq!(strip_tracking_parameters(&data_url), data_url);

    // Policy toggle respected.
    let disabled = PrivacyPolicy::disabled();
    assert_eq!(
        strip_tracking_parameters_with_policy(&only_trackers, &disabled),
        only_trackers
    );
}

#[test]
fn bounce_tracker_flags_stateful_intermediaries_and_exempts_interacted_origins() {
    let mut tracker = BounceTracker::default();
    assert_eq!(tracker.grace_period(), DEFAULT_BOUNCE_GRACE_PERIOD);
    let t0 = Instant::now();

    // User previously interacted with https://sso.example.
    tracker.record_user_interaction("https://sso.example/login", t0);
    assert!(tracker.has_user_interaction("https://sso.example"));

    // Navigation chain:
    //   news.example -> tracker.example (wrote cookie)
    //                -> stateless.example (no write)
    //                -> sso.example (wrote cookie, but user interacted!)
    //                -> dest.example (final destination, wrote cookie)
    tracker.begin_navigation("https://news.example/post");
    tracker.note_redirect_hop("https://tracker.example/bounce", true);
    tracker.note_redirect_hop("https://stateless.example/hop", false);
    tracker.note_redirect_hop("https://sso.example/auth", true);
    tracker.commit_navigation("https://dest.example/landing", t0);

    // Only tracker.example should be flagged.
    assert_eq!(tracker.pending_count(), 1);
    // Before grace period elapses, nothing is due.
    assert!(
        tracker
            .due_for_clearance(t0 + Duration::from_secs(60))
            .is_empty()
    );
    // At grace period boundary, tracker.example is due.
    let due = tracker.due_for_clearance(t0 + DEFAULT_BOUNCE_GRACE_PERIOD);
    assert_eq!(due, vec!["https://tracker.example".to_owned()]);

    // Draining clears it from the pending set.
    let drained = tracker.drain_due_for_clearance(t0 + DEFAULT_BOUNCE_GRACE_PERIOD);
    assert_eq!(drained, vec!["https://tracker.example".to_owned()]);
    assert_eq!(tracker.pending_count(), 0);
}

#[test]
fn bounce_tracker_subsequent_user_interaction_cancels_pending_clearance() {
    let mut tracker = BounceTracker::new(Duration::from_secs(300));
    let t0 = Instant::now();

    tracker.record_redirect_chain(
        &[
            ("https://a.example", false),
            ("https://bounce.example", true),
            ("https://b.example", true),
        ],
        t0,
    );
    assert_eq!(tracker.pending_count(), 1);

    // User visits and interacts with bounce.example before grace period expires.
    tracker.record_user_interaction("https://bounce.example", t0 + Duration::from_secs(10));
    assert_eq!(tracker.pending_count(), 0);
    assert!(
        tracker
            .due_for_clearance(t0 + Duration::from_secs(600))
            .is_empty()
    );

    // Short chains (< 3 hops) or opaque origins do not flag anything.
    tracker.record_redirect_chain(
        &[("https://a.example", true), ("https://b.example", true)],
        t0,
    );
    tracker.record_redirect_chain(
        &[
            ("https://a.example", false),
            ("about:blank", true),
            ("https://b.example", false),
        ],
        t0,
    );
    assert_eq!(tracker.pending_count(), 0);
}

#[test]
fn default_privacy_headers_emit_sec_gpc_and_referrer_trimming_enforces_strict_origin() {
    let mut headers = Headers::new();
    apply_default_privacy_headers(&mut headers, &PrivacyPolicy::default());
    assert_eq!(headers.get("sec-gpc"), Some(&b"1"[..]));

    // Calling twice does not duplicate Sec-GPC.
    apply_default_privacy_headers(&mut headers, &PrivacyPolicy::default());
    assert_eq!(headers.get_all("sec-gpc").count(), 1);

    // Disabled policy emits no Sec-GPC header.
    let mut disabled_headers = Headers::new();
    apply_default_privacy_headers(&mut disabled_headers, &PrivacyPolicy::disabled());
    assert_eq!(disabled_headers.get("sec-gpc"), None);

    // strict-origin-when-cross-origin trimming:
    let from = url("https://user:pass@app.example/private/path?token=secret#frag");
    let same_origin = url("https://app.example/api");
    let cross_https = url("https://third.example/widget");
    let downgrade_http = url("http://third.example/pixel");

    assert_eq!(
        trim_cross_site_referrer(&from, &same_origin).as_deref(),
        Some("https://app.example/private/path?token=secret")
    );
    assert_eq!(
        trim_cross_site_referrer(&from, &cross_https).as_deref(),
        Some("https://app.example/")
    );
    assert_eq!(trim_cross_site_referrer(&from, &downgrade_http), None);
}
