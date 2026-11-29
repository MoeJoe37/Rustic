//! WebSockets (RFC 6455, ADR 0099) against the WebSocket fixture server:
//! the handshake and its failures, messages both ways, fragmentation,
//! pings, the closing handshake, protocol errors, limits, backpressure and
//! `wss` over the test CA.

use std::time::Duration;

use rustic_net::fixture::{FixtureServer, WsScript, server_frame};
use rustic_net::tls::TlsConfig;
use rustic_net::websocket::{
    Message, WebSocket, WebSocketError, WebSocketEvent, WebSocketRequest, WebSocketRequestError,
};
use rustic_net::{NetworkPolicy, Transport, TransportError, TransportLimits};
use rustic_url::Url;

const TIMEOUT: Duration = Duration::from_secs(10);
const CA: &[u8] = include_bytes!("fixtures/tls/ca.pem");

fn transport(server: &FixtureServer, origin: &str, limits: TransportLimits) -> Transport {
    let mut policy = NetworkPolicy::deny_all();
    policy
        .allow(&Url::parse(origin, None).unwrap(), server.address())
        .unwrap();
    Transport::new(policy, limits)
        .unwrap()
        .with_tls(TlsConfig::with_roots_pem(CA).unwrap())
}

fn open(server: &FixtureServer, protocols: &[&str], limits: TransportLimits) -> WebSocket {
    let url = server.url("/chat?room=1");
    let http = format!("http://{}", server.address());
    let transport = transport(server, &http, limits);
    let mut request = WebSocketRequest::new(url, protocols).unwrap();
    request.header("Origin", b"http://page.test").unwrap();
    transport.open_websocket(request).unwrap()
}

fn next(socket: &WebSocket) -> WebSocketEvent {
    socket
        .next_event(Some(TIMEOUT))
        .expect("an event before the timeout")
}

fn expect_open(socket: &WebSocket) -> String {
    match next(socket) {
        WebSocketEvent::Open {
            protocol,
            extensions,
            ..
        } => {
            assert_eq!(extensions, "");
            protocol
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_handshake_and_messages_both_ways() {
    let server = FixtureServer::start_websocket(WsScript {
        protocol: Some("chat".into()),
        headers: vec![("Set-Cookie".into(), "a=b".into())],
        ..WsScript::default()
    })
    .unwrap();
    let socket = open(&server, &["superchat", "chat"], TransportLimits::default());
    // Sent before the handshake completes: delivered after it.
    socket.send(Message::Text("hello".into()));
    match next(&socket) {
        WebSocketEvent::Open {
            protocol, headers, ..
        } => {
            assert_eq!(protocol, "chat");
            assert_eq!(headers.get("set-cookie"), Some(&b"a=b"[..]));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        next(&socket),
        WebSocketEvent::Message(Message::Text("hello".into()))
    );
    let binary: Vec<u8> = (0..=255).cycle().take(70_000).collect();
    socket.send(Message::Binary(binary.clone()));
    assert_eq!(
        next(&socket),
        WebSocketEvent::Message(Message::Binary(binary))
    );
    socket.send(Message::Text("é😀".into()));
    assert_eq!(
        next(&socket),
        WebSocketEvent::Message(Message::Text("é😀".into()))
    );
    assert_eq!(socket.buffered_amount(), 0);
    socket.close(Some(1000), "done");
    assert_eq!(
        next(&socket),
        WebSocketEvent::Closed {
            code: 1000,
            reason: String::new(),
            clean: true
        }
    );
    assert_eq!(socket.next_event(Some(Duration::from_millis(50))), None);
    let log = server.requests();
    let handshake = &log[0];
    assert_eq!(handshake.method, "GET");
    assert_eq!(handshake.target, "/chat?room=1");
    assert_eq!(handshake.header("upgrade"), Some("websocket"));
    assert_eq!(handshake.header("sec-websocket-version"), Some("13"));
    assert_eq!(
        handshake.header("sec-websocket-protocol"),
        Some("superchat, chat")
    );
    assert_eq!(handshake.header("origin"), Some("http://page.test"));
    assert_eq!(handshake.header("sec-websocket-key").unwrap().len(), 24);
}

#[test]
fn fragments_pings_and_a_server_close() {
    let server = FixtureServer::start_websocket(WsScript {
        fragment_echo: true,
        greeting: vec![server_frame(true, 0x9, b"hi")],
        ..WsScript::default()
    })
    .unwrap();
    let socket = open(&server, &[], TransportLimits::default());
    assert_eq!(expect_open(&socket), "");
    socket.send(Message::Text("abcdefghi".into()));
    assert_eq!(
        next(&socket),
        WebSocketEvent::Message(Message::Text("abcdefghi".into()))
    );
    socket.send(Message::Text("close-me".into()));
    assert_eq!(
        next(&socket),
        WebSocketEvent::Closed {
            code: 4000,
            reason: "bye".into(),
            clean: true
        }
    );
}

#[test]
fn handshake_failures_are_reported_without_opening() {
    let scripts = [
        WsScript {
            reject_status: Some(403),
            ..WsScript::default()
        },
        WsScript {
            bad_accept: true,
            ..WsScript::default()
        },
        // A protocol that was not offered.
        WsScript {
            protocol: Some("other".into()),
            ..WsScript::default()
        },
        // An extension that was not offered.
        WsScript {
            extensions: Some("permessage-deflate".into()),
            ..WsScript::default()
        },
    ];
    for script in scripts {
        let server = FixtureServer::start_websocket(script.clone()).unwrap();
        let socket = open(&server, &["chat"], TransportLimits::default());
        assert_eq!(
            next(&socket),
            WebSocketEvent::Failed(WebSocketError::Handshake),
            "{script:?}"
        );
        assert_eq!(
            next(&socket),
            WebSocketEvent::Closed {
                code: 1006,
                reason: String::new(),
                clean: false
            }
        );
    }
}

#[test]
fn protocol_violations_fail_the_connection() {
    let cases = [
        // A masked server frame.
        (
            {
                let mut bytes = Vec::new();
                bytes.extend_from_slice(&[0x81, 0x81, 1, 2, 3, 4, b'a' ^ 1]);
                bytes
            },
            WebSocketError::Protocol,
        ),
        // A continuation with nothing to continue.
        (server_frame(true, 0x0, b"x"), WebSocketError::Protocol),
        // Invalid UTF-8 in a text message.
        (
            server_frame(true, 0x1, &[0xff, 0xfe]),
            WebSocketError::InvalidText,
        ),
        // A one-byte Close payload.
        (server_frame(true, 0x8, &[3]), WebSocketError::Protocol),
        // A reserved close code.
        (
            server_frame(true, 0x8, &1005u16.to_be_bytes()),
            WebSocketError::Protocol,
        ),
    ];
    for (greeting, error) in cases {
        let server = FixtureServer::start_websocket(WsScript {
            greeting: vec![greeting],
            ..WsScript::default()
        })
        .unwrap();
        let socket = open(&server, &[], TransportLimits::default());
        expect_open(&socket);
        assert_eq!(next(&socket), WebSocketEvent::Failed(error));
        assert!(matches!(
            next(&socket),
            WebSocketEvent::Closed {
                code: 1006,
                clean: false,
                ..
            }
        ));
    }
    // A message over max_body_bytes.
    let server = FixtureServer::start_websocket(WsScript::default()).unwrap();
    let limits = TransportLimits {
        max_body_bytes: 100,
        ..TransportLimits::default()
    };
    let socket = open(&server, &[], limits);
    expect_open(&socket);
    socket.send(Message::Binary(vec![0; 101]));
    assert_eq!(
        next(&socket),
        WebSocketEvent::Failed(WebSocketError::MessageTooBig)
    );
}

#[test]
fn a_slow_consumer_stops_reading() {
    let server = FixtureServer::start_websocket(WsScript::default()).unwrap();
    let limits = TransportLimits {
        buffer_window: 10_000,
        ..TransportLimits::default()
    };
    let socket = open(&server, &[], limits);
    expect_open(&socket);
    for _ in 0..50 {
        socket.send(Message::Binary(vec![7; 5_000]));
    }
    std::thread::sleep(Duration::from_millis(300));
    let (_, peak) = socket.buffered_bytes();
    // At most one message past the window is held.
    assert!(peak <= 15_000, "peak {peak}");
    for _ in 0..50 {
        assert!(matches!(
            next(&socket),
            WebSocketEvent::Message(Message::Binary(_))
        ));
    }
}

#[test]
fn requests_and_policy_are_checked_before_connecting() {
    let url = |text: &str| Url::parse(text, None).unwrap();
    assert_eq!(
        WebSocketRequest::new(url("http://a.test/"), &[]).unwrap_err(),
        WebSocketRequestError::InvalidUrl
    );
    assert_eq!(
        WebSocketRequest::new(url("ws://a.test/#x"), &[]).unwrap_err(),
        WebSocketRequestError::InvalidUrl
    );
    assert_eq!(
        WebSocketRequest::new(url("ws://a.test/"), &["a", "a"]).unwrap_err(),
        WebSocketRequestError::InvalidProtocol
    );
    assert_eq!(
        WebSocketRequest::new(url("ws://a.test/"), &["a b"]).unwrap_err(),
        WebSocketRequestError::InvalidProtocol
    );
    let mut request = WebSocketRequest::new(url("ws://a.test/"), &[]).unwrap();
    assert_eq!(
        request.header("Sec-WebSocket-Key", b"x").unwrap_err(),
        WebSocketRequestError::InvalidHeader
    );
    let transport = Transport::new(NetworkPolicy::deny_all(), TransportLimits::default()).unwrap();
    assert_eq!(
        transport.open_websocket(request).unwrap_err(),
        TransportError::Blocked
    );
}

#[test]
fn secure_websockets_verify_the_certificate() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/tls/");
    let certificate = std::fs::read(format!("{dir}good.pem")).unwrap();
    let key = std::fs::read(format!("{dir}good.key")).unwrap();
    let server =
        FixtureServer::start_websocket_tls(WsScript::default(), &certificate, &key).unwrap();
    let origin = format!("https://a.test:{}", server.address().port());
    let transport = transport(&server, &origin, TransportLimits::default());
    let url = Url::parse(&format!("wss://a.test:{}/", server.address().port()), None).unwrap();
    let socket = transport
        .open_websocket(WebSocketRequest::new(url, &[]).unwrap())
        .unwrap();
    expect_open(&socket);
    socket.send(Message::Text("secure".into()));
    assert_eq!(
        next(&socket),
        WebSocketEvent::Message(Message::Text("secure".into()))
    );
    // The wrong host name fails the certificate check.
    let wrong = Url::parse(&format!("wss://b.test:{}/", server.address().port()), None).unwrap();
    let mut policy = NetworkPolicy::deny_all();
    policy
        .allow(
            &Url::parse(&format!("https://b.test:{}", server.address().port()), None).unwrap(),
            server.address(),
        )
        .unwrap();
    let transport = Transport::new(policy, TransportLimits::default())
        .unwrap()
        .with_tls(TlsConfig::with_roots_pem(CA).unwrap());
    let socket = transport
        .open_websocket(WebSocketRequest::new(wrong, &[]).unwrap())
        .unwrap();
    assert!(matches!(
        next(&socket),
        WebSocketEvent::Failed(WebSocketError::Transport(TransportError::Certificate(_)))
    ));
}
