//! Integration, negative, security, and budget tests for M11
//! `network.webtransport` (WebTransport over HTTP/3, RFC 9218 Fetch
//! Priorities, and RFC 8297 `103 Early Hints`).

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use rustic_net::csp::{CspList, Disposition, Policy};
use rustic_net::navigation::PolicyContainer;
use rustic_net::webtransport::{
    CLOSE_WEBTRANSPORT_SESSION_CAPSULE_TYPE, CongestionControl, DatagramDropPolicy, EarlyHintRel,
    EarlyHintsLimits, FetchPriority, HttpPriority, MAX_CERT_HASH_VALIDITY_SECS,
    MAX_CLOSE_REASON_BYTES, ResourceDestination, SETTINGS_ENABLE_WEBTRANSPORT,
    SETTINGS_H3_DATAGRAM, ServerCertificateHash, StreamDirection, WEBTRANSPORT_BIDI_STREAM_SIGNAL,
    WEBTRANSPORT_DRAFT_HEADER, WEBTRANSPORT_PROTOCOL, WEBTRANSPORT_UNI_STREAM_TYPE,
    WebTransportCloseInfo, WebTransportConfig, WebTransportError, WebTransportHandshakeResponse,
    WebTransportLimits, WebTransportPair, WebTransportSession, WebTransportState,
    check_csp_connect, check_origin_policy, decode_bidi_stream_header, decode_datagram,
    decode_uni_stream_header, encode_bidi_stream_header, encode_datagram, encode_uni_stream_header,
    encode_webtransport_settings_frame, encode_webtransport_settings_payload, ensure_csp_connect,
    format_priority_header, parse_early_hints, parse_priority_header,
    validate_webtransport_settings, validate_webtransport_url,
};
use rustic_net::{NetworkPolicy, PolicyError};
use rustic_url::Url;

fn url(input: &str) -> Url {
    Url::parse(input, None).expect("valid test URL")
}

fn csp_from_header(header: &str) -> CspList {
    let mut container = PolicyContainer::default();
    container.csp.push(header.to_owned());
    CspList::from_container(&container)
}

// ============================================================================
// WebTransport Handshake & Settings Tests
// ============================================================================

#[test]
fn handshake_settings_and_extended_connect_succeed() {
    let target = url("https://wt.example.test:4433/session?room=alpha");
    let mut client = WebTransportSession::new_client(target.clone(), WebTransportConfig::default())
        .expect("client creation");
    assert_eq!(*client.state(), WebTransportState::Connecting);

    let req = client
        .build_connect_request(Some("https://app.example.test"))
        .expect("build CONNECT request");
    assert!(
        req.headers
            .iter()
            .any(|(k, v)| k == ":method" && v == "CONNECT")
    );
    assert!(
        req.headers
            .iter()
            .any(|(k, v)| k == ":protocol" && v == WEBTRANSPORT_PROTOCOL)
    );
    assert!(
        req.headers
            .iter()
            .any(|(k, v)| k == WEBTRANSPORT_DRAFT_HEADER && v == "1")
    );
    assert!(
        req.headers
            .iter()
            .any(|(k, v)| k == "origin" && v == "https://app.example.test")
    );

    validate_webtransport_settings(&req.settings_payload, true).expect("valid client settings");
    assert!(!encode_webtransport_settings_frame().is_empty());

    let mut server =
        WebTransportSession::new_server(0, target, WebTransportConfig::default()).expect("server");
    let resp = server
        .accept_connect_request(&req)
        .expect("server accepts CONNECT");
    assert_eq!(resp.status, 200);
    assert_eq!(*server.state(), WebTransportState::Ready);

    client
        .accept_connect_response(&resp)
        .expect("client accepts response");
    assert_eq!(*client.state(), WebTransportState::Ready);
}

#[test]
fn handshake_rejects_missing_webtransport_or_datagram_settings() {
    // Empty SETTINGS payload lacks SETTINGS_ENABLE_WEBTRANSPORT (0x2b603742).
    assert!(matches!(
        validate_webtransport_settings(&[], false),
        Err(WebTransportError::HandshakeFailed(_))
    ));

    // Peer enables WebTransport without SETTINGS_H3_DATAGRAM (0x33).
    // 0x2b603742 as 4-byte QUIC varint: 0x8000_0000 | 0x2b60_3742 = 0xab60_3742, value 1.
    let wt_only = [0xab, 0x60, 0x37, 0x42, 0x01];
    assert!(validate_webtransport_settings(&wt_only, false).is_ok());
    assert!(matches!(
        validate_webtransport_settings(&wt_only, true),
        Err(WebTransportError::HandshakeFailed(_))
    ));

    // Non-200 Extended CONNECT response transitions client to Failed.
    let cfg = WebTransportConfig {
        require_unreliable: true,
        ..WebTransportConfig::default()
    };
    let mut client =
        WebTransportSession::new_client(url("https://wt.example.test/"), cfg).expect("client");
    let err = client
        .accept_connect_response(&WebTransportHandshakeResponse {
            status: 403,
            settings_payload: encode_webtransport_settings_payload(),
            draft_version: None,
        })
        .unwrap_err();
    assert!(matches!(err, WebTransportError::HandshakeFailed(_)));
    assert!(matches!(client.state(), WebTransportState::Failed(_)));

    // Verify constants match RFC 9297 / draft-ietf-webtrans-http3.
    assert_eq!(SETTINGS_ENABLE_WEBTRANSPORT, 0x2b60_3742);
    assert_eq!(SETTINGS_H3_DATAGRAM, 0x33);
    assert_eq!(WEBTRANSPORT_BIDI_STREAM_SIGNAL, 0x41);
    assert_eq!(WEBTRANSPORT_UNI_STREAM_TYPE, 0x54);
    assert_eq!(CLOSE_WEBTRANSPORT_SESSION_CAPSULE_TYPE, 0x2843);
}

// ============================================================================
// Bidirectional & Unidirectional Streams + Flow Control Tests
// ============================================================================

#[test]
fn bidi_and_uni_streams_round_trip_over_loopback_pair() {
    let mut pair = WebTransportPair::connect_pair(
        url("https://wt.example.test/chat"),
        WebTransportConfig::default(),
        WebTransportConfig::default(),
    )
    .expect("connect pair");

    // Client-initiated bidirectional stream.
    let bidi_id = pair.open_client_bidi().expect("open bidi");
    assert_eq!(
        pair.client_mut()
            .bidi_stream_mut(bidi_id)
            .unwrap()
            .write(b"ping"),
        Ok(4)
    );
    assert_eq!(pair.pump_bidi_client_to_server(bidi_id), Ok(4));
    assert_eq!(
        pair.server()
            .bidi_stream(bidi_id)
            .unwrap()
            .buffered_recv_bytes(),
        4
    );
    assert_eq!(
        pair.server_mut().bidi_stream_mut(bidi_id).unwrap().read(16),
        Ok(b"ping".to_vec())
    );

    pair.server_mut()
        .bidi_stream_mut(bidi_id)
        .unwrap()
        .write(b"pong")
        .expect("server reply");
    pair.server_mut()
        .bidi_stream_mut(bidi_id)
        .unwrap()
        .finish_send();
    assert_eq!(pair.pump_bidi_server_to_client(bidi_id), Ok(4));
    assert_eq!(
        pair.client_mut().bidi_stream_mut(bidi_id).unwrap().read(16),
        Ok(b"pong".to_vec())
    );
    assert!(
        pair.client()
            .bidi_stream(bidi_id)
            .unwrap()
            .is_recv_finished()
    );

    // Client-initiated unidirectional stream.
    let uni_c = pair.open_client_uni().expect("open client uni");
    pair.client_mut()
        .outbound_uni_stream_mut(uni_c)
        .unwrap()
        .write(b"telemetry")
        .expect("write uni");
    pair.client_mut()
        .outbound_uni_stream_mut(uni_c)
        .unwrap()
        .finish();
    assert_eq!(pair.pump_uni_client_to_server(uni_c), Ok(9));
    assert_eq!(
        pair.server_mut()
            .inbound_uni_stream_mut(uni_c)
            .unwrap()
            .read(32),
        Ok(b"telemetry".to_vec())
    );
    assert!(
        pair.server()
            .inbound_uni_stream(uni_c)
            .unwrap()
            .is_finished()
    );

    // Server-initiated unidirectional stream.
    let uni_s = pair.open_server_uni().expect("open server uni");
    pair.server_mut()
        .outbound_uni_stream_mut(uni_s)
        .unwrap()
        .write(b"push-event")
        .expect("write server uni");
    assert_eq!(pair.pump_uni_server_to_client(uni_s), Ok(10));
    assert_eq!(
        pair.client_mut()
            .inbound_uni_stream_mut(uni_s)
            .unwrap()
            .read(32),
        Ok(b"push-event".to_vec())
    );

    // Direction enforcement on uni streams.
    assert!(matches!(
        pair.server_mut()
            .inbound_uni_stream_mut(uni_c)
            .unwrap()
            .write(b"nope"),
        Err(WebTransportError::StreamClosed(_))
    ));
    assert!(matches!(
        pair.client_mut()
            .outbound_uni_stream_mut(uni_c)
            .unwrap()
            .read(4),
        Err(WebTransportError::StreamClosed(_))
    ));
}

#[test]
fn stream_framing_headers_and_concurrency_limits() {
    let bidi_hdr = encode_bidi_stream_header(64).expect("encode bidi hdr");
    assert_eq!(
        decode_bidi_stream_header(&bidi_hdr),
        Ok((64, bidi_hdr.len()))
    );
    assert!(matches!(
        decode_bidi_stream_header(&[0x54, 0x00]),
        Err(WebTransportError::InvalidFrame(_))
    ));

    let uni_hdr = encode_uni_stream_header(128).expect("encode uni hdr");
    assert_eq!(decode_uni_stream_header(&uni_hdr), Ok((128, uni_hdr.len())));
    assert!(matches!(
        decode_uni_stream_header(&[0x41, 0x00]),
        Err(WebTransportError::InvalidFrame(_))
    ));

    // Invalid limits rejected.
    let invalid_limits = WebTransportLimits {
        max_concurrent_bidi_streams: 0,
        ..WebTransportLimits::default()
    };
    assert!(matches!(
        invalid_limits.validate(),
        Err(WebTransportError::InvalidConfig(_))
    ));
    let invalid_close_cap = WebTransportLimits {
        max_close_reason_bytes: MAX_CLOSE_REASON_BYTES + 1,
        ..WebTransportLimits::default()
    };
    assert!(matches!(
        invalid_close_cap.validate(),
        Err(WebTransportError::InvalidConfig(_))
    ));

    // Enforce stream concurrency limits and bounded buffer backpressure.
    let mut cfg = WebTransportConfig::default();
    cfg.limits.max_concurrent_bidi_streams = 2;
    cfg.limits.max_concurrent_uni_streams = 1;
    cfg.limits.max_stream_buffer_bytes = 8;

    let mut pair =
        WebTransportPair::connect_pair(url("https://wt.example.test/"), cfg.clone(), cfg)
            .expect("connect pair");

    let s1 = pair.open_client_bidi().expect("bidi 1");
    let _s2 = pair.open_client_bidi().expect("bidi 2");
    assert_eq!(
        pair.open_client_bidi(),
        Err(WebTransportError::StreamLimitExceeded {
            direction: StreamDirection::Bidirectional,
            limit: 2,
        })
    );

    let _u1 = pair.open_client_uni().expect("uni 1");
    assert_eq!(
        pair.open_client_uni(),
        Err(WebTransportError::StreamLimitExceeded {
            direction: StreamDirection::Unidirectional,
            limit: 1,
        })
    );

    // Flow-control / buffer backpressure is atomic on overflow.
    let stream = pair.client_mut().bidi_stream_mut(s1).unwrap();
    assert_eq!(stream.write(b"12345"), Ok(5));
    assert_eq!(
        stream.write(b"6789"),
        Err(WebTransportError::BufferFull {
            available: 3,
            attempted: 4,
        })
    );
    // Original 5 bytes untouched.
    assert_eq!(stream.buffered_send_bytes(), 5);
    assert_eq!(stream.write(b"678"), Ok(3));
    assert_eq!(stream.available_send_window(), 0);
}

// ============================================================================
// Datagram Framing, Oversize Rejection, and Bounded Queue Tests
// ============================================================================

#[test]
fn datagrams_round_trip_oversize_rejected_and_bounded_queues() {
    // Wire format check: session_id = 12 -> quarter_stream_id = 3.
    let frame = encode_datagram(12, b"hello", 64).expect("encode datagram");
    assert_eq!(frame[0], 3);
    assert_eq!(decode_datagram(&frame, 64), Ok((12, b"hello".to_vec())));

    // Oversize datagram rejected.
    assert!(matches!(
        encode_datagram(0, &[0u8; 20], 16),
        Err(WebTransportError::DatagramTooLarge {
            max_bytes: 16,
            actual_bytes: 21,
        })
    ));

    // DropOldest ring queue behavior.
    let mut cfg = WebTransportConfig::default();
    cfg.limits.max_datagram_size = 16;
    cfg.limits.max_buffered_datagrams = 2;
    cfg.limits.datagram_drop_policy = DatagramDropPolicy::DropOldest;

    let mut pair =
        WebTransportPair::connect_pair(url("https://wt.example.test/dgram"), cfg.clone(), cfg)
            .expect("connect");

    pair.send_datagram_client_to_server(b"d1").unwrap();
    pair.send_datagram_client_to_server(b"d2").unwrap();
    pair.send_datagram_client_to_server(b"d3").unwrap();
    assert_eq!(pair.server().dropped_datagrams(), 1);
    assert_eq!(pair.server_mut().poll_datagram(), Some(b"d2".to_vec()));
    assert_eq!(pair.server_mut().poll_datagram(), Some(b"d3".to_vec()));
    assert_eq!(pair.server_mut().poll_datagram(), None);

    // Reject policy refuses overflow without dropping existing items.
    let mut reject_cfg = WebTransportConfig::default();
    reject_cfg.limits.max_buffered_datagrams = 1;
    reject_cfg.limits.datagram_drop_policy = DatagramDropPolicy::Reject;
    let mut pair_reject = WebTransportPair::connect_pair(
        url("https://wt.example.test/dgram"),
        reject_cfg.clone(),
        reject_cfg,
    )
    .expect("connect reject");
    pair_reject
        .send_datagram_client_to_server(b"first")
        .unwrap();
    assert_eq!(
        pair_reject.send_datagram_client_to_server(b"second"),
        Err(WebTransportError::DatagramQueueFull { limit: 1 })
    );
    assert_eq!(
        pair_reject.server_mut().poll_datagram(),
        Some(b"first".to_vec())
    );
}

// ============================================================================
// Close Capsule & Reason Truncation / Limit Tests
// ============================================================================

#[test]
fn close_capsule_round_trip_limit_and_utf8_truncation() {
    let mut pair = WebTransportPair::connect_pair(
        url("https://wt.example.test/"),
        WebTransportConfig::default(),
        WebTransportConfig::default(),
    )
    .expect("connect");

    // Reason exceeding 1024 bytes fails atomically without transitioning state.
    let too_long = "a".repeat(MAX_CLOSE_REASON_BYTES + 1);
    assert_eq!(
        pair.client_mut().close(42, &too_long),
        Err(WebTransportError::CloseReasonTooLong {
            max_bytes: MAX_CLOSE_REASON_BYTES,
            actual_bytes: MAX_CLOSE_REASON_BYTES + 1,
        })
    );
    assert_eq!(*pair.client().state(), WebTransportState::Ready);

    // UTF-8 char-boundary truncation: 4-byte emoji repeated 300 times = 1200 bytes.
    let emoji_reason = "🦀".repeat(300);
    let truncated = WebTransportCloseInfo::new_truncated(7, &emoji_reason, MAX_CLOSE_REASON_BYTES);
    assert_eq!(truncated.reason.len(), 1024);
    assert!(truncated.reason.is_char_boundary(truncated.reason.len()));
    let capsule = truncated.encode_capsule().expect("encode capsule");
    let (decoded, consumed) = WebTransportCloseInfo::decode_capsule(&capsule).expect("decode");
    assert_eq!(consumed, capsule.len());
    assert_eq!(decoded, truncated);

    // Graceful close over pair.
    let closed_info = pair
        .close_from_client(0, "goodbye")
        .expect("graceful close");
    assert_eq!(
        closed_info,
        WebTransportCloseInfo {
            error_code: 0,
            reason: "goodbye".to_owned(),
        }
    );
    assert_eq!(
        *pair.client().state(),
        WebTransportState::Closed(closed_info.clone())
    );
    assert_eq!(
        *pair.server().state(),
        WebTransportState::Closed(closed_info)
    );
}

// ============================================================================
// Security: URL Scheme, NetworkPolicy, CSP connect-src, Certificate Pinning
// ============================================================================

#[test]
fn security_url_scheme_policy_csp_and_cert_pinning() {
    // Reject non-HTTPS schemes and fragments.
    for bad in [
        "http://example.test/wt",
        "ws://example.test/wt",
        "wss://example.test/wt",
        "file:///etc/passwd",
        "https://example.test/wt#frag",
    ] {
        assert!(
            matches!(
                validate_webtransport_url(&url(bad)),
                Err(WebTransportError::InvalidUrl(_))
            ),
            "expected {bad} to be rejected"
        );
    }

    // NetworkPolicy allowlist check.
    let target = url("https://wt.example.test/endpoint");
    let mut policy = NetworkPolicy::deny_all();
    assert_eq!(
        check_origin_policy(&target, &policy, None),
        Err(WebTransportError::PolicyDenied(PolicyError::NotAllowed))
    );
    policy
        .allow(
            &target,
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 4433),
        )
        .expect("allow loopback");
    assert_eq!(check_origin_policy(&target, &policy, None), Ok(()));

    // CSP connect-src integration.
    let self_origin = url("https://app.example.test/").origin();
    let strict_csp = csp_from_header("connect-src 'self'");
    let verdict = check_csp_connect(&target, &strict_csp, &self_origin);
    assert!(verdict.blocked);
    assert_eq!(
        ensure_csp_connect(&target, &strict_csp, &self_origin),
        Err(WebTransportError::CspBlocked)
    );
    let allowed_csp = csp_from_header("connect-src https://wt.example.test");
    assert!(ensure_csp_connect(&target, &allowed_csp, &self_origin).is_ok());
    // Ensure Disposition / Policy imports are exercised cleanly.
    let parsed_policy = Policy::parse("connect-src https://wt.example.test", Disposition::Enforce);
    assert_eq!(parsed_policy.disposition(), Disposition::Enforce);

    // Server certificate SHA-256 pinning and 14-day validity policy.
    let fake_cert_der = b"DER-ENCODED-LEAF-CERT-BYTES";
    let valid_pin =
        ServerCertificateHash::from_cert_der(fake_cert_der, MAX_CERT_HASH_VALIDITY_SECS);
    assert!(valid_pin.validate().is_ok());

    let mut cfg = WebTransportConfig::default();
    cfg.server_certificate_hashes.push(valid_pin.clone());
    cfg.congestion_control = CongestionControl::LowLatency;
    assert_eq!(cfg.congestion_control.as_str(), "low-latency");
    assert_eq!(
        CongestionControl::parse("throughput"),
        Some(CongestionControl::Throughput)
    );
    let session = WebTransportSession::new_client(target.clone(), cfg).expect("pinned session");
    assert_eq!(session.verify_server_certificate(fake_cert_der), Ok(()));
    assert_eq!(
        session.verify_server_certificate(b"DIFFERENT-CERT"),
        Err(WebTransportError::CertificatePinMismatch)
    );

    // Validity > 14 days rejected.
    let too_long_pin =
        ServerCertificateHash::from_cert_der(fake_cert_der, MAX_CERT_HASH_VALIDITY_SECS + 1);
    assert!(matches!(
        too_long_pin.validate(),
        Err(WebTransportError::InvalidCertificateHash(_))
    ));

    // Non-SHA-256 algorithm rejected.
    let bad_alg = ServerCertificateHash {
        algorithm: "sha-1".to_owned(),
        value: [0u8; 32],
        validity_secs: 3600,
    };
    assert!(matches!(
        bad_alg.validate(),
        Err(WebTransportError::InvalidCertificateHash(_))
    ));

    // Pooling + server_certificate_hashes rejected per W3C WebTransport §5.2.
    let bad_cfg = WebTransportConfig {
        allow_pooling: true,
        server_certificate_hashes: vec![valid_pin],
        ..WebTransportConfig::default()
    };
    assert_eq!(
        bad_cfg.validate(),
        Err(WebTransportError::PoolingWithCertificateHashes)
    );
}

// ============================================================================
// Fetch Priorities & RFC 9218 HTTP `Priority` Header Tests
// ============================================================================

#[test]
fn fetch_priorities_format_and_round_trip_all_destinations() {
    let destinations = [
        ResourceDestination::Document,
        ResourceDestination::Script,
        ResourceDestination::Style,
        ResourceDestination::Image,
        ResourceDestination::Font,
        ResourceDestination::Fetch,
        ResourceDestination::Media,
        ResourceDestination::Worker,
    ];
    let hints = [FetchPriority::High, FetchPriority::Auto, FetchPriority::Low];

    for dest in destinations {
        let high = HttpPriority::for_resource(dest, FetchPriority::High);
        let auto = HttpPriority::for_resource(dest, FetchPriority::Auto);
        let low = HttpPriority::for_resource(dest, FetchPriority::Low);

        // High urgency <= Auto urgency <= Low urgency (lower number = higher priority).
        assert!(high.urgency <= auto.urgency);
        assert!(auto.urgency <= low.urgency);
        assert!(low.urgency <= HttpPriority::MAX_URGENCY);

        for hint in hints {
            let p = HttpPriority::for_resource(dest, hint);
            let header = format_priority_header(p);
            let parsed = parse_priority_header(&header).expect("round-trip parse");
            assert_eq!(
                parsed, p,
                "round-trip failed for {dest:?}/{hint:?}: {header}"
            );
        }
    }

    // Clamping on construction and formatting.
    let clamped = HttpPriority::new(99, true);
    assert_eq!(clamped.urgency, 7);
    assert_eq!(format_priority_header(clamped), "u=7, i");

    // RFC 9218 parsing variations & negative cases.
    assert_eq!(
        parse_priority_header("i"),
        Ok(HttpPriority {
            urgency: 3,
            incremental: true,
        })
    );
    assert_eq!(
        parse_priority_header("u=1, i=?0, ext=42"),
        Ok(HttpPriority {
            urgency: 1,
            incremental: false,
        })
    );
    assert_eq!(
        parse_priority_header("u=5, i=?1"),
        Ok(HttpPriority {
            urgency: 5,
            incremental: true,
        })
    );
    assert!(matches!(
        parse_priority_header("u=8"),
        Err(WebTransportError::InvalidPriorityHeader(_))
    ));
    assert!(matches!(
        parse_priority_header("u=-1"),
        Err(WebTransportError::InvalidPriorityHeader(_))
    ));
    assert!(matches!(
        parse_priority_header("u=abc"),
        Err(WebTransportError::InvalidPriorityHeader(_))
    ));
    assert!(matches!(
        parse_priority_header("i=maybe"),
        Err(WebTransportError::InvalidPriorityHeader(_))
    ));
}

// ============================================================================
// HTTP `103 Early Hints` (RFC 8297) Tests
// ============================================================================

#[test]
fn early_hints_parses_multiple_links_quoted_params_and_relative_urls() {
    let base = url("https://cdn.example.test/app/index.html");
    let headers = vec![
        (
            "Link".to_owned(),
            r#"</styles/main.css>; rel=preload; as=style; fetchpriority=high, <https://fonts.example.test>; rel="preconnect"; crossorigin"#.to_owned(),
        ),
        (
            "link".to_owned(),
            r#"<../js/app.mjs>; rel="modulepreload"; integrity="sha384-abc,def"; type="text/javascript"; crossorigin="use-credentials", <https://api.example.test>; rel=dns-prefetch"#.to_owned(),
        ),
        (
            "Link".to_owned(),
            r#"</ignored>; rel=canonical"#.to_owned(),
        ),
    ];

    let hints =
        parse_early_hints(103, &headers, &base, &EarlyHintsLimits::default()).expect("parse 103");
    assert_eq!(hints.len(), 4);

    assert_eq!(hints[0].rel, EarlyHintRel::Preload);
    assert_eq!(
        hints[0].href.serialize(),
        "https://cdn.example.test/styles/main.css"
    );
    assert_eq!(hints[0].as_dest, Some(ResourceDestination::Style));
    assert_eq!(hints[0].fetch_priority, FetchPriority::High);

    assert_eq!(hints[1].rel, EarlyHintRel::Preconnect);
    assert_eq!(hints[1].href.serialize(), "https://fonts.example.test/");
    assert_eq!(hints[1].crossorigin.as_deref(), Some("anonymous"));

    assert_eq!(hints[2].rel, EarlyHintRel::ModulePreload);
    assert_eq!(
        hints[2].href.serialize(),
        "https://cdn.example.test/js/app.mjs"
    );
    assert_eq!(hints[2].integrity.as_deref(), Some("sha384-abc,def"));
    assert_eq!(hints[2].type_attr.as_deref(), Some("text/javascript"));
    assert_eq!(hints[2].crossorigin.as_deref(), Some("use-credentials"));

    assert_eq!(hints[3].rel, EarlyHintRel::DnsPrefetch);
    assert_eq!(hints[3].href.serialize(), "https://api.example.test/");
}

#[test]
fn early_hints_rejects_non_103_unsafe_schemes_and_exceeded_budgets() {
    let base = url("https://example.test/");
    let limits = EarlyHintsLimits::default();

    // Non-103 status rejected.
    assert_eq!(
        parse_early_hints(200, &[], &base, &limits),
        Err(WebTransportError::UnexpectedStatus(200))
    );

    // Unsafe schemes rejected (`javascript:`, `data:`, `file:`).
    for bad_link in [
        "<javascript:alert(1)>; rel=preload; as=script",
        "<data:text/css,body{}>; rel=preconnect",
        "<file:///etc/hosts>; rel=preload; as=fetch",
    ] {
        let headers = vec![("Link".to_owned(), bad_link.to_owned())];
        assert!(
            matches!(
                parse_early_hints(103, &headers, &base, &limits),
                Err(WebTransportError::UnsafeEarlyHintScheme(_))
            ),
            "expected unsafe scheme rejection for {bad_link}"
        );
    }

    // max_hints budget enforced.
    let tiny_limits = EarlyHintsLimits {
        max_hints: 2,
        max_header_bytes: 1024,
        max_params_per_link: 8,
    };
    let three_links = vec![(
        "Link".to_owned(),
        "</a.js>; rel=preload, </b.js>; rel=preload, </c.js>; rel=preload".to_owned(),
    )];
    assert_eq!(
        parse_early_hints(103, &three_links, &base, &tiny_limits),
        Err(WebTransportError::TooManyEarlyHints { limit: 2 })
    );

    // max_header_bytes budget enforced.
    let small_bytes = EarlyHintsLimits {
        max_hints: 16,
        max_header_bytes: 10,
        max_params_per_link: 8,
    };
    assert_eq!(
        parse_early_hints(103, &three_links, &base, &small_bytes),
        Err(WebTransportError::EarlyHintsHeaderTooLarge { limit: 10 })
    );

    // Invalid config limits rejected.
    let zero_limits = EarlyHintsLimits {
        max_hints: 0,
        ..EarlyHintsLimits::default()
    };
    assert!(matches!(
        parse_early_hints(103, &[], &base, &zero_limits),
        Err(WebTransportError::InvalidConfig(_))
    ));
}
