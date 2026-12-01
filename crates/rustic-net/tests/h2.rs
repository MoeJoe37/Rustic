//! HTTP/2 over the transport (ADR 0098): ALPN, multiplexing on one pooled
//! connection, partitioning, flow-control backpressure, cancellation,
//! refused streams and GOAWAY, against the HTTP/2 fixture server.

use std::time::{Duration, Instant};

use rustic_net::fixture::{FixtureServer, H2Options, Reply};
use rustic_net::tls::TlsConfig;
use rustic_net::{
    HttpVersion, NetEvent, NetworkPolicy, ProtocolError, Request, TimeoutKind, Transport,
    TransportError, TransportLimits,
};
use rustic_url::Url;

const CA: &[u8] = include_bytes!("fixtures/tls/ca.pem");
const TIMEOUT: Duration = Duration::from_secs(10);

fn good() -> (Vec<u8>, Vec<u8>) {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/tls/");
    (
        std::fs::read(format!("{dir}good.pem")).unwrap(),
        std::fs::read(format!("{dir}good.key")).unwrap(),
    )
}

fn h2_server<'a>(
    routes: impl IntoIterator<Item = (&'a str, Reply)>,
    options: H2Options,
) -> FixtureServer {
    let (certificate, key) = good();
    FixtureServer::start_h2(routes, &certificate, &key, options).unwrap()
}

fn origin(server: &FixtureServer) -> String {
    format!("https://a.test:{}", server.address().port())
}

fn transport(server: &FixtureServer, limits: TransportLimits) -> Transport {
    let mut policy = NetworkPolicy::deny_all();
    policy
        .allow(
            &Url::parse(&origin(server), None).unwrap(),
            server.address(),
        )
        .unwrap();
    Transport::new(policy, limits)
        .unwrap()
        .with_tls(TlsConfig::with_roots_pem(CA).unwrap())
}

fn request(server: &FixtureServer, path: &str) -> Request {
    Request::get(Url::parse(&format!("{}{path}", origin(server)), None).unwrap()).unwrap()
}

fn text(body: &[u8]) -> Reply {
    Reply::response(200, &[("Content-Type", "text/plain")], body)
}

#[test]
fn alpn_selects_http2_and_exchanges_share_one_connection() {
    let server = h2_server(
        [("/a", text(b"first")), ("/b", text(b"second"))],
        H2Options::default(),
    );
    let transport = transport(&server, TransportLimits::default());
    let (head, body) = transport
        .start(request(&server, "/a"))
        .unwrap()
        .collect()
        .unwrap();
    assert_eq!(head.version(), HttpVersion::Http2);
    assert_eq!(head.status(), 200);
    assert_eq!(head.headers().get("content-type"), Some(&b"text/plain"[..]));
    assert_eq!(body, b"first");
    // Several exchanges at once, all on the same connection.
    let exchanges: Vec<_> = (0..8)
        .map(|index| {
            let path = if index % 2 == 0 { "/a" } else { "/b" };
            transport.start(request(&server, path)).unwrap()
        })
        .collect();
    for (index, exchange) in exchanges.into_iter().enumerate() {
        let (_, body) = exchange.collect().unwrap();
        assert_eq!(
            body,
            if index % 2 == 0 {
                &b"first"[..]
            } else {
                b"second"
            }
        );
    }
    assert_eq!(server.connections(), 1);
    assert_eq!(transport.pool().connections(), 1);
    let log = server.requests();
    assert_eq!(log.len(), 9);
    assert_eq!(
        log[0].header(":authority"),
        Some(&*format!("a.test:{}", server.address().port()))
    );
    assert_eq!(log[0].header(":scheme"), Some("https"));
    assert!(log[0].header("connection").is_none());
    // An HTTP/1.1-only TLS server still works with the same client.
    let (certificate, key) = good();
    let plain = FixtureServer::start_tls([("/", text(b"one"))], &certificate, &key).unwrap();
    let (head, _) = transport_for_h1(&plain)
        .start(request(&plain, "/"))
        .unwrap()
        .collect()
        .unwrap();
    assert_eq!(head.version(), HttpVersion::Http11);
}

fn transport_for_h1(server: &FixtureServer) -> Transport {
    transport(server, TransportLimits::default())
}

#[test]
fn connections_are_not_shared_across_partitions() {
    let server = h2_server([("/", text(b"x"))], H2Options::default());
    let transport = transport(&server, TransportLimits::default());
    for site in ["https://one.test", "https://two.test", "https://one.test"] {
        let mut request = request(&server, "/");
        request.set_connection_partition(site);
        transport.start(request).unwrap().collect().unwrap();
    }
    assert_eq!(server.connections(), 2);
    assert_eq!(transport.pool().connections(), 2);
}

#[test]
fn request_bodies_and_content_codings() {
    let gzip_hello: &[u8] = &[
        0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03, 0xcb, 0x48, 0xcd, 0xc9, 0xc9,
        0x07, 0x00, 0x86, 0xa6, 0x10, 0x36, 0x05, 0x00, 0x00, 0x00,
    ];
    let server = h2_server(
        [
            ("/upload", text(b"stored")),
            (
                "/gz",
                Reply::response(200, &[("Content-Encoding", "gzip")], gzip_hello),
            ),
        ],
        H2Options::default(),
    );
    let transport = transport(&server, TransportLimits::default());
    let mut post = Request::new("POST", request(&server, "/upload").url().clone()).unwrap();
    post.set_body(vec![b'z'; 100_000]);
    let (_, body) = transport.start(post).unwrap().collect().unwrap();
    assert_eq!(body, b"stored");
    let log = server.requests();
    assert_eq!(log[0].method, "POST");
    assert_eq!(log[0].body.len(), 100_000);
    assert_eq!(log[0].header("content-length"), Some("100000"));
    let (_, body) = transport
        .start(request(&server, "/gz"))
        .unwrap()
        .collect()
        .unwrap();
    assert_eq!(body, b"hello");
}

#[test]
fn a_slow_consumer_bounds_buffered_bytes_without_stalling_other_streams() {
    let big = vec![b'b'; 2_000_000];
    let server = h2_server(
        [("/big", text(&big)), ("/small", text(b"small"))],
        H2Options::default(),
    );
    let limits = TransportLimits {
        buffer_window: 64 * 1024,
        ..TransportLimits::default()
    };
    let transport = transport(&server, limits);
    let slow = transport.start(request(&server, "/big")).unwrap();
    // Read the head only, then let the body pile up.
    assert!(matches!(
        slow.next_event(Some(TIMEOUT)),
        Some(NetEvent::Response(_))
    ));
    std::thread::sleep(Duration::from_millis(300));
    // Another stream on the same connection still completes.
    let (_, body) = transport
        .start(request(&server, "/small"))
        .unwrap()
        .collect()
        .unwrap();
    assert_eq!(body, b"small");
    // The stalled stream buffered at most its window plus one frame.
    let (buffered, peak) = slow.buffered_bytes();
    assert!(
        peak <= 64 * 1024 + 16 * 1024,
        "peak {peak}, buffered {buffered}"
    );
    let mut total = 0;
    loop {
        match slow.next_event(Some(TIMEOUT)) {
            Some(NetEvent::Body(bytes)) => total += bytes.len(),
            Some(NetEvent::Finished) => break,
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(total, big.len());
    assert_eq!(server.connections(), 1);
}

#[test]
fn cancellation_resets_only_that_stream() {
    let server = h2_server(
        [("/held", text(b"never").hold()), ("/ok", text(b"fine"))],
        H2Options::default(),
    );
    let transport = transport(&server, TransportLimits::default());
    let held = transport.start(request(&server, "/held")).unwrap();
    assert!(matches!(
        held.next_event(Some(TIMEOUT)),
        Some(NetEvent::Response(_))
    ));
    held.cancel();
    assert_eq!(
        held.next_event(Some(TIMEOUT)),
        Some(NetEvent::Failed(TransportError::Cancelled))
    );
    let (_, body) = transport
        .start(request(&server, "/ok"))
        .unwrap()
        .collect()
        .unwrap();
    assert_eq!(body, b"fine");
    assert_eq!(server.connections(), 1);
}

#[test]
fn idle_and_total_timeouts_apply_per_stream() {
    let server = h2_server([("/held", text(b"x").hold())], H2Options::default());
    let limits = TransportLimits {
        idle_timeout: Duration::from_millis(300),
        ..TransportLimits::default()
    };
    let transport = transport(&server, limits);
    let started = Instant::now();
    let result = transport
        .start(request(&server, "/held"))
        .unwrap()
        .collect();
    assert_eq!(
        result.unwrap_err(),
        TransportError::Timeout(TimeoutKind::Idle)
    );
    assert!(started.elapsed() < TIMEOUT);
    let limits = TransportLimits {
        total_timeout: Some(Duration::from_millis(400)),
        ..TransportLimits::default()
    };
    let transport = self::transport(&server, limits);
    let result = transport
        .start(request(&server, "/held"))
        .unwrap()
        .collect();
    assert_eq!(
        result.unwrap_err(),
        TransportError::Timeout(TimeoutKind::Total)
    );
}

#[test]
fn refused_streams_and_goaway_retry_on_a_new_connection() {
    let server = h2_server(
        [("/", text(b"ok"))],
        H2Options {
            refuse_streams: 1,
            ..H2Options::default()
        },
    );
    let transport = transport(&server, TransportLimits::default());
    let (_, body) = transport
        .start(request(&server, "/"))
        .unwrap()
        .collect()
        .unwrap();
    assert_eq!(body, b"ok");
    // The fixture refuses the first stream on each connection it serves
    // only once in total, so the retry succeeded on a second connection.
    assert_eq!(server.connections(), 2);

    let server = h2_server(
        [("/", text(b"ok"))],
        H2Options {
            goaway_after: Some(1),
            ..H2Options::default()
        },
    );
    let transport = self::transport(&server, TransportLimits::default());
    for _ in 0..3 {
        let (_, body) = transport
            .start(request(&server, "/"))
            .unwrap()
            .collect()
            .unwrap();
        assert_eq!(body, b"ok");
    }
    assert!(server.connections() >= 2);
    assert_eq!(server.requests().len(), 3);
}

#[test]
fn max_concurrent_streams_queues_exchanges() {
    let server = h2_server(
        [("/slow", text(b"s").pause(Duration::from_millis(100)))],
        H2Options {
            max_concurrent_streams: Some(1),
            ..H2Options::default()
        },
    );
    let transport = transport(&server, TransportLimits::default());
    let first = transport.start(request(&server, "/slow")).unwrap();
    assert!(matches!(
        first.next_event(Some(TIMEOUT)),
        Some(NetEvent::Response(_))
    ));
    let exchanges: Vec<_> = (0..3)
        .map(|_| transport.start(request(&server, "/slow")).unwrap())
        .collect();
    // The head was taken above; the rest of the first response follows.
    assert_eq!(
        first.next_event(Some(TIMEOUT)),
        Some(NetEvent::Body(b"s".to_vec()))
    );
    assert_eq!(first.next_event(Some(TIMEOUT)), Some(NetEvent::Finished));
    for exchange in exchanges {
        assert_eq!(exchange.collect().unwrap().1, b"s");
    }
    assert_eq!(server.connections(), 1);
}

#[test]
fn a_missing_route_and_protocol_errors_are_reported() {
    let server = h2_server([], H2Options::default());
    let transport = transport(&server, TransportLimits::default());
    let (head, _) = transport
        .start(request(&server, "/none"))
        .unwrap()
        .collect()
        .unwrap();
    assert_eq!(head.status(), 404);
    // A body over the limit fails that stream only.
    let server = h2_server([("/big", text(&[1; 5000]))], H2Options::default());
    let limits = TransportLimits {
        max_body_bytes: 1000,
        ..TransportLimits::default()
    };
    let transport = self::transport(&server, limits);
    assert_eq!(
        transport
            .start(request(&server, "/big"))
            .unwrap()
            .collect()
            .unwrap_err(),
        TransportError::Protocol(ProtocolError::BodyTooLarge)
    );
}
