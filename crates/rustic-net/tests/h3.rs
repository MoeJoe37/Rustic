//! HTTP/3 over the transport (ADR 0106): `Alt-Svc` discovery, QUIC with
//! QPACK on one pooled connection, partitioning, backpressure,
//! cancellation, refused requests, GOAWAY and the fallback to TCP when
//! QUIC cannot connect, against the HTTP/3 fixture server.

use std::time::{Duration, Instant};

use rustic_net::fixture::{FixtureServer, H3Options, Reply};
use rustic_net::tls::TlsConfig;
use rustic_net::{
    HttpVersion, NetEvent, NetworkPolicy, Request, Transport, TransportError, TransportLimits,
};
use rustic_url::Url;

const CA: &[u8] = include_bytes!("fixtures/tls/ca.pem");
const TIMEOUT: Duration = Duration::from_secs(10);

fn h3_server<'a>(
    routes: impl IntoIterator<Item = (&'a str, Reply)>,
    options: H3Options,
) -> FixtureServer {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/tls/");
    let certificate = std::fs::read(format!("{dir}good.pem")).unwrap();
    let key = std::fs::read(format!("{dir}good.key")).unwrap();
    FixtureServer::start_h3(routes, &certificate, &key, options).unwrap()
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

fn fetch(transport: &Transport, request: Request) -> (HttpVersion, u16, Vec<u8>) {
    let (head, body) = transport.start(request).unwrap().collect().unwrap();
    (head.version(), head.status(), body)
}

#[test]
fn alt_svc_moves_later_requests_to_http3_on_one_connection() {
    let server = h3_server(
        [("/a", text(b"first")), ("/b", text(b"second"))],
        H3Options::default(),
    );
    let transport = transport(&server, TransportLimits::default());
    // The first request learns the alternative over TCP.
    let (head, body) = transport
        .start(request(&server, "/a"))
        .unwrap()
        .collect()
        .unwrap();
    assert_eq!(head.version(), HttpVersion::Http2);
    assert!(head.headers().get("alt-svc").is_some());
    assert_eq!(body, b"first");
    assert_eq!(server.h3_connections(), 0);
    // Later ones use HTTP/3, several at once on one QUIC connection.
    let (version, status, body) = fetch(&transport, request(&server, "/b"));
    assert_eq!(
        (version, status, body.as_slice()),
        (HttpVersion::Http3, 200, &b"second"[..])
    );
    let exchanges: Vec<_> = (0..8)
        .map(|index| {
            let path = if index % 2 == 0 { "/a" } else { "/b" };
            transport.start(request(&server, path)).unwrap()
        })
        .collect();
    for (index, exchange) in exchanges.into_iter().enumerate() {
        let (head, body) = exchange.collect().unwrap();
        assert_eq!(head.version(), HttpVersion::Http3);
        assert_eq!(head.headers().get("content-type"), Some(&b"text/plain"[..]));
        let want: &[u8] = if index % 2 == 0 { b"first" } else { b"second" };
        assert_eq!(body, want);
    }
    assert_eq!(server.h3_connections(), 1);
    // The fixture saw HTTP/3 pseudo-header fields and no Host field.
    let log = server.requests();
    let last = log.last().unwrap();
    assert_eq!(last.method, "GET");
    assert_eq!(last.header(":scheme"), Some("https"));
    assert_eq!(
        last.header(":authority"),
        Some(format!("a.test:{}", server.address().port()).as_str())
    );
    assert_eq!(last.header("host"), None);
}

#[test]
fn request_bodies_content_codings_and_partitions() {
    let gzip_hello: &[u8] = &[
        0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03, 0xcb, 0x48, 0xcd, 0xc9, 0xc9,
        0x07, 0x00, 0x86, 0xa6, 0x10, 0x36, 0x05, 0x00, 0x00, 0x00,
    ];
    let server = h3_server(
        [
            ("/", text(b"x")),
            ("/upload", text(b"stored")),
            (
                "/gz",
                Reply::response(200, &[("Content-Encoding", "gzip")], gzip_hello),
            ),
            ("/none", Reply::response(204, &[], b"")),
        ],
        H3Options::default(),
    );
    let transport = transport(&server, TransportLimits::default());
    fetch(&transport, request(&server, "/"));
    let mut post = Request::new("POST", request(&server, "/upload").url().clone()).unwrap();
    post.set_body(vec![b'z'; 300_000]);
    let (version, _, body) = fetch(&transport, post);
    assert_eq!(
        (version, body.as_slice()),
        (HttpVersion::Http3, &b"stored"[..])
    );
    let log = server.requests();
    let upload = log.iter().find(|entry| entry.target == "/upload").unwrap();
    assert_eq!(upload.method, "POST");
    assert_eq!(upload.body.len(), 300_000);
    assert_eq!(upload.header("content-length"), Some("300000"));
    assert_eq!(fetch(&transport, request(&server, "/gz")).2, b"hello");
    let (version, status, body) = fetch(&transport, request(&server, "/none"));
    assert_eq!((version, status, body.len()), (HttpVersion::Http3, 204, 0));
    // Another top-level site has not learned the alternative.
    let mut other = request(&server, "/");
    other.set_connection_partition("https://other.test");
    assert_eq!(fetch(&transport, other).0, HttpVersion::Http2);
    assert_eq!(server.h3_connections(), 1);
}

#[test]
fn a_slow_consumer_bounds_buffered_bytes_and_cancelling_frees_the_stream() {
    let big = vec![b'b'; 2_000_000];
    let server = h3_server(
        [("/big", text(&big)), ("/small", text(b"small"))],
        H3Options::default(),
    );
    let limits = TransportLimits {
        buffer_window: 64 * 1024,
        ..TransportLimits::default()
    };
    let transport = transport(&server, limits);
    fetch(&transport, request(&server, "/small"));
    let slow = transport.start(request(&server, "/big")).unwrap();
    match slow.next_event(Some(TIMEOUT)) {
        Some(NetEvent::Response(head)) => assert_eq!(head.version(), HttpVersion::Http3),
        other => panic!("{other:?}"),
    }
    std::thread::sleep(Duration::from_millis(300));
    // Another stream on the same connection still completes.
    assert_eq!(fetch(&transport, request(&server, "/small")).2, b"small");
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
    // Dropping an exchange mid-body cancels only its stream.
    let dropped = transport.start(request(&server, "/big")).unwrap();
    assert!(matches!(
        dropped.next_event(Some(TIMEOUT)),
        Some(NetEvent::Response(_))
    ));
    drop(dropped);
    assert_eq!(
        fetch(&transport, request(&server, "/small")).0,
        HttpVersion::Http3
    );
    assert_eq!(server.h3_connections(), 1);
}

#[test]
fn refused_requests_and_goaway_fall_back_without_losing_requests() {
    let server = h3_server(
        [("/", text(b"ok"))],
        H3Options {
            refuse_streams: 1,
            goaway_after: Some(2),
            ..H3Options::default()
        },
    );
    let transport = transport(&server, TransportLimits::default());
    fetch(&transport, request(&server, "/"));
    // The refused request is retried over TCP and still succeeds.
    let (version, _, body) = fetch(&transport, request(&server, "/"));
    assert_eq!((version, body.as_slice()), (HttpVersion::Http2, &b"ok"[..]));
    // Then two answered over HTTP/3, after which the server sends GOAWAY;
    // every later request still completes.
    for _ in 0..6 {
        let (_, status, body) = fetch(&transport, request(&server, "/"));
        assert_eq!((status, body.as_slice()), (200, &b"ok"[..]));
    }
    assert!(server.h3_connections() >= 2);
}

#[test]
fn a_blackholed_alternative_falls_back_to_tcp_and_is_marked_broken() {
    let server = h3_server(
        [("/", text(b"ok"))],
        H3Options {
            silent: true,
            ..H3Options::default()
        },
    );
    let limits = TransportLimits {
        connect_timeout: Duration::from_millis(400),
        ..TransportLimits::default()
    };
    let transport = transport(&server, limits);
    fetch(&transport, request(&server, "/"));
    let started = Instant::now();
    let (version, _, body) = fetch(&transport, request(&server, "/"));
    assert_eq!((version, body.as_slice()), (HttpVersion::Http2, &b"ok"[..]));
    assert!(started.elapsed() >= Duration::from_millis(400));
    // Broken now: the next request goes straight to TCP.
    let started = Instant::now();
    assert_eq!(
        fetch(&transport, request(&server, "/")).0,
        HttpVersion::Http2
    );
    assert!(started.elapsed() < Duration::from_millis(400));
    assert_eq!(server.h3_connections(), 0);
}

#[test]
fn a_refused_port_falls_back_and_clear_forgets_the_alternative() {
    // Nothing listens on the advertised UDP port.
    let unused = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = unused.local_addr().unwrap().port();
    drop(unused);
    let server = h3_server(
        [("/", text(b"ok"))],
        H3Options {
            alt_svc: Some(format!("h3=\":{port}\"")),
            ..H3Options::default()
        },
    );
    let refused = transport(&server, TransportLimits::default());
    fetch(&refused, request(&server, "/"));
    let (version, _, body) = fetch(&refused, request(&server, "/"));
    assert_eq!((version, body.as_slice()), (HttpVersion::Http2, &b"ok"[..]));

    let server = h3_server([("/", text(b"ok"))], H3Options::default());
    let working = transport(&server, TransportLimits::default());
    fetch(&working, request(&server, "/"));
    assert_eq!(fetch(&working, request(&server, "/")).0, HttpVersion::Http3);
    // An HTTP/3 response saying `clear` sends the origin back to TCP.
    let clearing = h3_server(
        [("/", text(b"ok"))],
        H3Options {
            alt_svc: Some("clear".to_owned()),
            ..H3Options::default()
        },
    );
    let cleared = transport(&clearing, TransportLimits::default());
    fetch(&cleared, request(&clearing, "/"));
    assert_eq!(
        fetch(&cleared, request(&clearing, "/")).0,
        HttpVersion::Http2
    );
}

#[test]
fn cancelled_and_timed_out_requests_report_their_errors() {
    let server = h3_server(
        [
            ("/", text(b"ok")),
            (
                "/held",
                Reply::new()
                    .send(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n".to_vec())
                    .hold(),
            ),
        ],
        H3Options::default(),
    );
    let limits = TransportLimits {
        total_timeout: Some(Duration::from_millis(500)),
        ..TransportLimits::default()
    };
    let transport = transport(&server, limits);
    fetch(&transport, request(&server, "/"));
    let held = transport.start(request(&server, "/held")).unwrap();
    match held.next_event(Some(TIMEOUT)) {
        Some(NetEvent::Response(head)) => assert_eq!(head.version(), HttpVersion::Http3),
        other => panic!("{other:?}"),
    }
    assert_eq!(
        held.next_event(Some(TIMEOUT)),
        Some(NetEvent::Failed(TransportError::Timeout(
            rustic_net::TimeoutKind::Total
        )))
    );
    let cancelled = transport.start(request(&server, "/held")).unwrap();
    cancelled.cancel();
    let mut saw_cancel = false;
    while let Some(event) = cancelled.next_event(Some(TIMEOUT)) {
        if event == NetEvent::Failed(TransportError::Cancelled) {
            saw_cancel = true;
            break;
        }
    }
    assert!(saw_cancel);
}
