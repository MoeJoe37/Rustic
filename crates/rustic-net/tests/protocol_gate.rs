//! Cross-version protocol conformance gate (network.protocols step 5):
//! deterministic loopback verification of mid-flight cancellation,
//! cross-origin redirects, CORS preflight/response checks, credential
//! stripping, and WebSocket cross-origin/cancellation/close semantics across
//! HTTP/1.1, HTTP/2, HTTP/3, and WebSocket (`wss`).

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use rustic_net::cookie::{CookieContext, CookieJar, CookieLimits, ThirdPartyCookies};
use rustic_net::cors::{CorsError, CredentialsMode};
use rustic_net::fetch::{
    FetchController, FetchRequest, Fetcher, NetworkError, RequestMode, ResponseType, read_all,
};
use rustic_net::fixture::{FixtureServer, H2Options, H3Options, RecordedRequest, Reply, WsScript};
use rustic_net::site::PublicSuffixList;
use rustic_net::tls::TlsConfig;
use rustic_net::websocket::{Message, WebSocketError, WebSocketEvent, WebSocketRequest};
use rustic_net::{
    HttpVersion, NetEvent, NetworkPolicy, Request, Transport, TransportError, TransportLimits,
};
use rustic_url::Url;

const CA: &[u8] = include_bytes!("fixtures/tls/ca.pem");
const TIMEOUT: Duration = Duration::from_secs(10);
const NOW: i64 = 1_700_000_000;

fn tls_cert_and_key() -> (Vec<u8>, Vec<u8>) {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/tls/");
    (
        std::fs::read(format!("{dir}good.pem")).unwrap(),
        std::fs::read(format!("{dir}good.key")).unwrap(),
    )
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Proto {
    Http11,
    Http2,
    Http3,
}

impl Proto {
    const ALL: [Self; 3] = [Self::Http11, Self::Http2, Self::Http3];

    fn expected_version(self) -> HttpVersion {
        match self {
            Self::Http11 => HttpVersion::Http11,
            Self::Http2 => HttpVersion::Http2,
            Self::Http3 => HttpVersion::Http3,
        }
    }
}

fn start_proto_server<'a>(
    proto: Proto,
    routes: impl IntoIterator<Item = (&'a str, Reply)>,
) -> FixtureServer {
    let (cert, key) = tls_cert_and_key();
    match proto {
        Proto::Http11 => FixtureServer::start_tls(routes, &cert, &key).unwrap(),
        Proto::Http2 => FixtureServer::start_h2(routes, &cert, &key, H2Options::default()).unwrap(),
        Proto::Http3 => FixtureServer::start_h3(routes, &cert, &key, H3Options::default()).unwrap(),
    }
}

fn start_proto_handler(
    proto: Proto,
    handler: impl Fn(&RecordedRequest) -> Reply + Send + Sync + 'static,
) -> FixtureServer {
    let (cert, key) = tls_cert_and_key();
    match proto {
        Proto::Http11 => FixtureServer::start_tls_handler(handler, &cert, &key).unwrap(),
        Proto::Http2 => {
            FixtureServer::start_h2_handler(handler, &cert, &key, H2Options::default()).unwrap()
        }
        Proto::Http3 => {
            FixtureServer::start_h3_handler(handler, &cert, &key, H3Options::default()).unwrap()
        }
    }
}

fn https_url(host: &str, server: &FixtureServer, path: &str) -> Url {
    Url::parse(
        &format!("https://{host}:{}{path}", server.address().port()),
        None,
    )
    .unwrap()
}

fn https_origin_str(host: &str, server: &FixtureServer) -> String {
    format!("https://{host}:{}", server.address().port())
}

fn build_transport(servers: &[(&str, &FixtureServer)], limits: TransportLimits) -> Transport {
    let mut policy = NetworkPolicy::deny_all();
    for &(host, server) in servers {
        let origin_url = https_url(host, server, "/");
        policy.allow(&origin_url, server.address()).unwrap();
    }
    Transport::new(policy, limits)
        .unwrap()
        .with_tls(TlsConfig::with_roots_pem(CA).unwrap())
}

fn build_fetcher(servers: &[(&str, &FixtureServer)], limits: TransportLimits) -> Fetcher {
    let transport = build_transport(servers, limits);
    let suffixes = PublicSuffixList::parse("test\n").unwrap();
    let mut fetcher = Fetcher::new(
        transport,
        CookieJar::new(suffixes, CookieLimits::default()),
        TIMEOUT,
    );
    fetcher.set_clock(|| NOW);
    fetcher
}

/// For HTTP/3, issue one warmup GET in `top_site` so `Alt-Svc` promotes the
/// origin to HTTP/3 for subsequent requests in that partition.
fn warmup_h3_transport(proto: Proto, transport: &Transport, host: &str, server: &FixtureServer) {
    if proto != Proto::Http3 {
        return;
    }
    let req = Request::get(https_url(host, server, "/warmup")).unwrap();
    let (head, _) = transport.start(req).unwrap().collect().unwrap();
    assert_eq!(head.version(), HttpVersion::Http2);
    assert!(head.headers().get("alt-svc").is_some());
}

fn warmup_h3_fetcher(
    proto: Proto,
    fetcher: &mut Fetcher,
    host: &str,
    server: &FixtureServer,
    top_site: &rustic_net::site::Site,
) {
    if proto != Proto::Http3 {
        return;
    }
    let target = https_url(host, server, "/warmup");
    let req = FetchRequest {
        mode: RequestMode::NoCors,
        top_level_site: Some(top_site.clone()),
        ..FetchRequest::new(target.clone(), target.origin())
    };
    let resp = fetcher.fetch(req).unwrap().into_internal();
    assert_eq!(resp.head.version(), HttpVersion::Http2);
    assert!(resp.head.headers().get("alt-svc").is_some());
    let _ = read_all(&resp.exchange, TIMEOUT).unwrap();
}

#[test]
fn mid_flight_cancellation_across_http_versions() {
    for proto in Proto::ALL {
        let big = vec![b'x'; 2 * 1024 * 1024];
        let server = start_proto_server(
            proto,
            [
                ("/warmup", Reply::response(200, &[], b"warm")),
                ("/held", Reply::new().hold()),
                (
                    "/big",
                    Reply::response(200, &[("Content-Type", "application/octet-stream")], &big),
                ),
                (
                    "/ok",
                    Reply::response(200, &[("Content-Type", "text/plain")], b"alive"),
                ),
            ],
        );

        let limits = TransportLimits {
            buffer_window: 64 * 1024,
            ..TransportLimits::default()
        };

        // 1. Head-phase cancellation via FetchController: a held fetch does not block a concurrent
        // fetch, cancelling it drops it cleanly, and the pooled connection remains usable.
        let mut fetcher = build_fetcher(&[("a.test", &server)], limits.clone());
        let suffixes = PublicSuffixList::parse("test\n").unwrap();
        let site_a = suffixes.site(&https_url("a.test", &server, "/").origin());
        warmup_h3_fetcher(proto, &mut fetcher, "a.test", &server, &site_a);

        let mut controller = FetchController::default();
        let held_req = FetchRequest {
            mode: RequestMode::NoCors,
            top_level_site: Some(site_a.clone()),
            ..FetchRequest::new(
                https_url("a.test", &server, "/held"),
                https_url("a.test", &server, "/").origin(),
            )
        };
        let ok_req = FetchRequest {
            mode: RequestMode::NoCors,
            top_level_site: Some(site_a.clone()),
            ..FetchRequest::new(
                https_url("a.test", &server, "/ok"),
                https_url("a.test", &server, "/").origin(),
            )
        };
        let started = Instant::now();
        let held_id = controller
            .start(&mut fetcher, held_req, Box::new(|_: &Url, _: usize| true))
            .unwrap();
        let ok_id = controller
            .start(&mut fetcher, ok_req, Box::new(|_: &Url, _: usize| true))
            .unwrap();
        let completed =
            controller.wait(&mut fetcher, Some(Instant::now() + Duration::from_secs(2)));
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{proto:?}: concurrent ok fetch stalled behind held fetch ({:?})",
            started.elapsed()
        );
        assert_eq!(completed.len(), 1);
        assert_eq!(completed[0].0, ok_id);
        let ok_internal = completed
            .into_iter()
            .next()
            .unwrap()
            .1
            .unwrap()
            .into_internal();
        assert_eq!(ok_internal.head.version(), proto.expected_version());
        assert_eq!(read_all(&ok_internal.exchange, TIMEOUT).unwrap(), b"alive");

        let cancel_started = Instant::now();
        controller.cancel(held_id);
        assert!(controller.is_empty());
        assert!(
            controller
                .wait(
                    &mut fetcher,
                    Some(Instant::now() + Duration::from_millis(50))
                )
                .is_empty()
        );
        assert!(
            cancel_started.elapsed() < Duration::from_secs(2),
            "{proto:?}: controller head cancellation took {:?}",
            cancel_started.elapsed()
        );

        // 2. Direct Transport head-phase cancellation reports TransportError::Cancelled promptly.
        let transport = build_transport(&[("a.test", &server)], limits);
        warmup_h3_transport(proto, &transport, "a.test", &server);

        let held_ex = transport
            .start(Request::get(https_url("a.test", &server, "/held")).unwrap())
            .unwrap();
        std::thread::sleep(Duration::from_millis(40));
        let head_cancel_start = Instant::now();
        held_ex.cancel();
        assert_eq!(
            held_ex.next_event(Some(Duration::from_secs(2))),
            Some(NetEvent::Failed(TransportError::Cancelled)),
            "{proto:?}: expected Cancelled after head cancel"
        );
        assert!(
            head_cancel_start.elapsed() < Duration::from_secs(2),
            "{proto:?}: head cancellation took {:?}",
            head_cancel_start.elapsed()
        );
        assert_eq!(held_ex.next_event(Some(Duration::from_millis(50))), None);

        // 3. Body-phase mid-flight cancellation on Transport without stalling follow-up work.
        let big_ex = transport
            .start(Request::get(https_url("a.test", &server, "/big")).unwrap())
            .unwrap();
        match big_ex.next_event(Some(TIMEOUT)) {
            Some(NetEvent::Response(head)) => assert_eq!(head.version(), proto.expected_version()),
            other => panic!("{proto:?}: expected Response, got {other:?}"),
        }
        match big_ex.next_event(Some(TIMEOUT)) {
            Some(NetEvent::Body(chunk)) => assert!(!chunk.is_empty()),
            other => panic!("{proto:?}: expected first Body chunk, got {other:?}"),
        }
        let body_cancel_start = Instant::now();
        big_ex.cancel();
        let mut saw_terminal = false;
        while let Some(event) = big_ex.next_event(Some(Duration::from_secs(2))) {
            match event {
                NetEvent::Body(_) => {}
                NetEvent::Failed(TransportError::Cancelled) | NetEvent::Finished => {
                    saw_terminal = true;
                    break;
                }
                other => panic!("{proto:?}: unexpected event after body cancel: {other:?}"),
            }
        }
        assert!(
            body_cancel_start.elapsed() < Duration::from_secs(2),
            "{proto:?}: body cancellation took {:?}",
            body_cancel_start.elapsed()
        );
        assert!(
            saw_terminal || big_ex.next_event(Some(Duration::from_millis(50))).is_none(),
            "{proto:?}: cancelled body stream did not terminate"
        );

        // Subsequent request on the same transport/connection completes cleanly.
        let (head, body) = transport
            .start(Request::get(https_url("a.test", &server, "/ok")).unwrap())
            .unwrap()
            .collect()
            .unwrap();
        assert_eq!(head.version(), proto.expected_version());
        assert_eq!(body, b"alive");
    }
}

#[test]
fn cross_origin_redirects_strip_authorization_and_cookies_across_http_versions() {
    for proto in Proto::ALL {
        let dest_server = start_proto_handler(proto, |req: &RecordedRequest| {
            if req.target == "/warmup" {
                return Reply::response(200, &[("Access-Control-Allow-Origin", "*")], b"warm");
            }
            if req.target == "/dest" {
                return Reply::response(
                    200,
                    &[
                        ("Access-Control-Allow-Origin", "*"),
                        ("Content-Type", "text/plain"),
                    ],
                    b"reached-b",
                );
            }
            if req.target == "/dest-cred" {
                let origin = req.header("origin").unwrap_or("null");
                return Reply::response(
                    200,
                    &[
                        ("Access-Control-Allow-Origin", origin),
                        ("Access-Control-Allow-Credentials", "true"),
                        ("Content-Type", "text/plain"),
                    ],
                    b"reached-b-cred",
                );
            }
            if req.target == "/dest-star-cred" {
                return Reply::response(
                    200,
                    &[
                        ("Access-Control-Allow-Origin", "*"),
                        ("Access-Control-Allow-Credentials", "true"),
                    ],
                    b"should-fail",
                );
            }
            Reply::response(404, &[], b"not found")
        });

        let dest_url = https_url("localhost", &dest_server, "/dest").serialize();
        let dest_cred_url = https_url("localhost", &dest_server, "/dest-cred").serialize();
        let dest_star_cred_url =
            https_url("localhost", &dest_server, "/dest-star-cred").serialize();

        let src_server = start_proto_server(
            proto,
            [
                ("/warmup", Reply::response(200, &[], b"warm")),
                (
                    "/redirect",
                    Reply::response(302, &[("Location", &dest_url)], b""),
                ),
                (
                    "/redirect-cred",
                    Reply::response(302, &[("Location", &dest_cred_url)], b""),
                ),
                (
                    "/redirect-star-cred",
                    Reply::response(302, &[("Location", &dest_star_cred_url)], b""),
                ),
            ],
        );

        let mut fetcher = build_fetcher(
            &[("a.test", &src_server), ("localhost", &dest_server)],
            TransportLimits::default(),
        );
        let suffixes = PublicSuffixList::parse("test\n").unwrap();
        let origin_a = https_url("a.test", &src_server, "/");
        let origin_b = https_url("localhost", &dest_server, "/");
        let site_a = suffixes.site(&origin_a.origin());
        let site_b = suffixes.site(&origin_b.origin());

        warmup_h3_fetcher(proto, &mut fetcher, "a.test", &src_server, &site_a);
        warmup_h3_fetcher(proto, &mut fetcher, "localhost", &dest_server, &site_a);

        // Seed cookies on origin A and origin B (including Strict, Lax, unpartitioned None, and Partitioned).
        fetcher
            .cookies_mut()
            .set_cookie(
                "session=secretA; Path=/; Secure",
                &CookieContext::navigation(&origin_a, Some(site_a.clone())),
                NOW,
            )
            .unwrap();
        fetcher
            .cookies_mut()
            .set_cookie(
                "strictB=1; Path=/; Secure; SameSite=Strict",
                &CookieContext::navigation(&origin_b, Some(site_b.clone())),
                NOW,
            )
            .unwrap();
        fetcher
            .cookies_mut()
            .set_cookie(
                "laxB=1; Path=/; Secure; SameSite=Lax",
                &CookieContext::navigation(&origin_b, Some(site_b.clone())),
                NOW,
            )
            .unwrap();
        fetcher
            .cookies_mut()
            .set_cookie(
                "unpartB=1; Path=/; Secure; SameSite=None",
                &CookieContext::navigation(&origin_b, Some(site_b.clone())),
                NOW,
            )
            .unwrap();
        fetcher
            .cookies_mut()
            .set_cookie(
                "partB=1; Path=/; Secure; SameSite=None; Partitioned",
                &CookieContext {
                    url: &origin_b,
                    same_site: false,
                    top_level_navigation: false,
                    safe_method: true,
                    http_api: true,
                    top_level_site: Some(site_a.clone()),
                },
                NOW,
            )
            .unwrap();

        // 1. Cross-origin redirect with CredentialsMode::SameOrigin strips Authorization & cookies and taints Origin.
        let mut req = FetchRequest {
            mode: RequestMode::Cors,
            credentials: CredentialsMode::SameOrigin,
            top_level_site: Some(site_a.clone()),
            site_for_cookies: Some(origin_a.origin()),
            ..FetchRequest::new(
                https_url("a.test", &src_server, "/redirect"),
                origin_a.origin(),
            )
        };
        req.headers
            .append("Authorization", b"Bearer top-secret")
            .unwrap();
        let resp = fetcher.fetch(req).unwrap();
        assert_eq!(resp.response_type(), ResponseType::Cors);
        assert!(resp.redirected());
        let internal = resp.into_internal();
        assert_eq!(internal.head.version(), proto.expected_version());
        assert_eq!(read_all(&internal.exchange, TIMEOUT).unwrap(), b"reached-b");

        let src_log = src_server.requests();
        let hop1 = src_log.iter().find(|r| r.target == "/redirect").unwrap();
        assert_eq!(hop1.header("authorization"), Some("Bearer top-secret"));
        assert_eq!(hop1.header("cookie"), Some("session=secretA"));

        let origin_a_str = https_origin_str("a.test", &src_server);
        let dest_log = dest_server.requests();
        let hop2 = dest_log.iter().find(|r| r.target == "/dest").unwrap();
        assert_eq!(
            hop2.header("authorization"),
            None,
            "{proto:?}: Authorization leaked across cross-origin redirect"
        );
        assert_eq!(
            hop2.header("cookie"),
            None,
            "{proto:?}: Cookie leaked across cross-origin redirect with SameOrigin credentials"
        );
        assert_eq!(
            hop2.header("origin"),
            Some(origin_a_str.as_str()),
            "{proto:?}: first cross-origin hop from same-origin URL keeps initiator Origin"
        );

        // 2. Two cross-origin hops (A -> B -> C) taint Origin to "null" (Fetch §4.4 step 13).
        let final_server = start_proto_handler(proto, |req: &RecordedRequest| {
            if req.target == "/warmup" {
                return Reply::response(200, &[("Access-Control-Allow-Origin", "*")], b"warm");
            }
            if req.target == "/tainted" {
                return Reply::response(
                    200,
                    &[("Access-Control-Allow-Origin", "null")],
                    b"reached-c",
                );
            }
            Reply::response(404, &[], b"not found")
        });
        let tainted_url = https_url("127.0.0.1", &final_server, "/tainted").serialize();
        let hop_b_server = start_proto_handler(proto, move |req: &RecordedRequest| {
            if req.target == "/warmup" {
                return Reply::response(200, &[("Access-Control-Allow-Origin", "*")], b"warm");
            }
            if req.target == "/hop" {
                let origin = req.header("origin").unwrap_or("");
                return Reply::response(
                    302,
                    &[
                        ("Location", &tainted_url),
                        ("Access-Control-Allow-Origin", origin),
                    ],
                    b"",
                );
            }
            Reply::response(404, &[], b"not found")
        });
        let hop_b_url = https_url("localhost", &hop_b_server, "/hop").serialize();
        let chain_src = start_proto_server(
            proto,
            [
                ("/warmup", Reply::response(200, &[], b"warm")),
                (
                    "/chain",
                    Reply::response(302, &[("Location", &hop_b_url)], b""),
                ),
            ],
        );
        let mut chain_fetcher = build_fetcher(
            &[
                ("a.test", &chain_src),
                ("localhost", &hop_b_server),
                ("127.0.0.1", &final_server),
            ],
            TransportLimits::default(),
        );
        let chain_origin_a = https_url("a.test", &chain_src, "/");
        let chain_site_a = suffixes.site(&chain_origin_a.origin());
        warmup_h3_fetcher(
            proto,
            &mut chain_fetcher,
            "a.test",
            &chain_src,
            &chain_site_a,
        );
        warmup_h3_fetcher(
            proto,
            &mut chain_fetcher,
            "localhost",
            &hop_b_server,
            &chain_site_a,
        );
        warmup_h3_fetcher(
            proto,
            &mut chain_fetcher,
            "127.0.0.1",
            &final_server,
            &chain_site_a,
        );
        let mut chain_req = FetchRequest {
            mode: RequestMode::Cors,
            credentials: CredentialsMode::SameOrigin,
            top_level_site: Some(chain_site_a),
            ..FetchRequest::new(
                https_url("a.test", &chain_src, "/chain"),
                chain_origin_a.origin(),
            )
        };
        chain_req
            .headers
            .append("Authorization", b"Bearer chain-secret")
            .unwrap();
        let chain_resp = chain_fetcher.fetch(chain_req).unwrap().into_internal();
        assert_eq!(chain_resp.head.version(), proto.expected_version());
        assert_eq!(
            read_all(&chain_resp.exchange, TIMEOUT).unwrap(),
            b"reached-c"
        );
        let final_log = final_server.requests();
        let final_hit = final_log.iter().find(|r| r.target == "/tainted").unwrap();
        assert_eq!(final_hit.header("authorization"), None);
        assert_eq!(
            final_hit.header("origin"),
            Some("null"),
            "{proto:?}: second cross-origin hop must taint Origin to 'null'"
        );

        // 3. Cross-origin redirect with CredentialsMode::Include still strips Authorization,
        // blocks unpartitioned third-party cookies by default, and sends only the partitioned cookie.
        let mut cred_req = FetchRequest {
            mode: RequestMode::Cors,
            credentials: CredentialsMode::Include,
            top_level_site: Some(site_a.clone()),
            site_for_cookies: Some(origin_a.origin()),
            ..FetchRequest::new(
                https_url("a.test", &src_server, "/redirect-cred"),
                origin_a.origin(),
            )
        };
        cred_req
            .headers
            .append("Authorization", b"Bearer top-secret")
            .unwrap();
        let cred_resp = fetcher.fetch(cred_req).unwrap();
        assert_eq!(cred_resp.response_type(), ResponseType::Cors);
        let cred_internal = cred_resp.into_internal();
        assert_eq!(cred_internal.head.version(), proto.expected_version());
        assert_eq!(
            read_all(&cred_internal.exchange, TIMEOUT).unwrap(),
            b"reached-b-cred"
        );
        let dest_log = dest_server.requests();
        let hop_cred = dest_log.iter().find(|r| r.target == "/dest-cred").unwrap();
        assert_eq!(hop_cred.header("authorization"), None);
        assert_eq!(hop_cred.header("cookie"), Some("partB=1"));
        assert_eq!(hop_cred.header("origin"), Some(origin_a_str.as_str()));

        // 4. Cross-origin redirect with CredentialsMode::Include rejects `Access-Control-Allow-Origin: *`.
        let star_cred_req = FetchRequest {
            mode: RequestMode::Cors,
            credentials: CredentialsMode::Include,
            top_level_site: Some(site_a.clone()),
            site_for_cookies: Some(origin_a.origin()),
            ..FetchRequest::new(
                https_url("a.test", &src_server, "/redirect-star-cred"),
                origin_a.origin(),
            )
        };
        assert_eq!(
            fetcher.fetch(star_cred_req).unwrap_err(),
            NetworkError::Cors(CorsError::AllowOriginMismatch),
            "{proto:?}: credentialed wildcard ACAO must fail"
        );
    }
}

#[test]
fn cors_preflight_and_response_checks_across_http_versions() {
    for proto in Proto::ALL {
        let options_count = Arc::new(AtomicUsize::new(0));
        let delete_count = Arc::new(AtomicUsize::new(0));
        let options_counter = Arc::clone(&options_count);
        let delete_counter = Arc::clone(&delete_count);

        let api_server = start_proto_handler(proto, move |req: &RecordedRequest| {
            if req.target == "/warmup" {
                return Reply::response(200, &[("Access-Control-Allow-Origin", "*")], b"warm");
            }
            if req.method == "OPTIONS" {
                options_counter.fetch_add(1, Ordering::SeqCst);
                let origin = req.header("origin").unwrap_or("");
                if req.target == "/item" {
                    return Reply::response(
                        204,
                        &[
                            ("Access-Control-Allow-Origin", origin),
                            ("Access-Control-Allow-Methods", "PUT"),
                            ("Access-Control-Allow-Headers", "x-custom"),
                            ("Access-Control-Max-Age", "60"),
                        ],
                        b"",
                    );
                }
                if req.target == "/denied" {
                    return Reply::response(
                        204,
                        &[
                            ("Access-Control-Allow-Origin", origin),
                            ("Access-Control-Allow-Methods", "GET"),
                        ],
                        b"",
                    );
                }
            }
            if req.target == "/item" && req.method == "PUT" {
                let origin = req.header("origin").unwrap_or("");
                return Reply::response(
                    200,
                    &[
                        ("Access-Control-Allow-Origin", origin),
                        ("Access-Control-Expose-Headers", "X-Exposed"),
                        ("X-Exposed", "visible"),
                        ("X-Hidden", "secret"),
                        ("Content-Type", "text/plain"),
                    ],
                    b"updated",
                );
            }
            if req.target == "/denied" && req.method == "DELETE" {
                delete_counter.fetch_add(1, Ordering::SeqCst);
                return Reply::response(200, &[("Access-Control-Allow-Origin", "*")], b"deleted");
            }
            if req.target == "/no-acao" {
                return Reply::response(200, &[("Content-Type", "text/plain")], b"private");
            }
            if req.target == "/star-cred" {
                return Reply::response(
                    200,
                    &[
                        ("Access-Control-Allow-Origin", "*"),
                        ("Access-Control-Allow-Credentials", "true"),
                    ],
                    b"nope",
                );
            }
            Reply::response(404, &[], b"not found")
        });

        let mut fetcher = build_fetcher(&[("localhost", &api_server)], TransportLimits::default());
        let suffixes = PublicSuffixList::parse("test\n").unwrap();
        let page_origin = Url::parse("https://a.test:8443/", None).unwrap().origin();
        let site_a = suffixes.site(&page_origin);

        warmup_h3_fetcher(proto, &mut fetcher, "localhost", &api_server, &site_a);

        // 1. Non-safelisted PUT + custom header triggers preflight, then succeeds and filters headers.
        let make_put = || {
            let mut req = FetchRequest {
                method: "PUT".to_owned(),
                mode: RequestMode::Cors,
                top_level_site: Some(site_a.clone()),
                body: b"payload".to_vec(),
                ..FetchRequest::new(
                    https_url("localhost", &api_server, "/item"),
                    page_origin.clone(),
                )
            };
            req.headers.append("X-Custom", b"yes").unwrap();
            req
        };

        let resp = fetcher.fetch(make_put()).unwrap();
        assert_eq!(resp.response_type(), ResponseType::Cors);
        assert_eq!(resp.headers().get("x-exposed"), Some(&b"visible"[..]));
        assert_eq!(resp.headers().get("x-hidden"), None);
        let internal = resp.into_internal();
        assert_eq!(internal.head.version(), proto.expected_version());
        assert_eq!(read_all(&internal.exchange, TIMEOUT).unwrap(), b"updated");
        assert_eq!(options_count.load(Ordering::SeqCst), 1);

        // 2. Second PUT reuses the cached preflight grant (no second OPTIONS).
        let resp2 = fetcher.fetch(make_put()).unwrap().into_internal();
        assert_eq!(resp2.head.version(), proto.expected_version());
        assert_eq!(read_all(&resp2.exchange, TIMEOUT).unwrap(), b"updated");
        assert_eq!(options_count.load(Ordering::SeqCst), 1);

        // 3. Disallowed preflight method rejects before sending the actual DELETE request.
        let del_req = FetchRequest {
            method: "DELETE".to_owned(),
            mode: RequestMode::Cors,
            top_level_site: Some(site_a.clone()),
            ..FetchRequest::new(
                https_url("localhost", &api_server, "/denied"),
                page_origin.clone(),
            )
        };
        assert_eq!(
            fetcher.fetch(del_req).unwrap_err(),
            NetworkError::Preflight(CorsError::MethodNotAllowed),
            "{proto:?}: disallowed preflight method must fail"
        );
        assert_eq!(
            delete_count.load(Ordering::SeqCst),
            0,
            "{proto:?}: DELETE must not be sent after failed preflight"
        );

        // 4. Missing ACAO fails CORS check.
        let no_acao = FetchRequest {
            mode: RequestMode::Cors,
            top_level_site: Some(site_a.clone()),
            ..FetchRequest::new(
                https_url("localhost", &api_server, "/no-acao"),
                page_origin.clone(),
            )
        };
        assert_eq!(
            fetcher.fetch(no_acao).unwrap_err(),
            NetworkError::Cors(CorsError::MissingAllowOrigin),
            "{proto:?}: missing ACAO must fail"
        );

        // 5. Credentialed request rejects wildcard ACAO.
        let star_cred = FetchRequest {
            mode: RequestMode::Cors,
            credentials: CredentialsMode::Include,
            top_level_site: Some(site_a.clone()),
            ..FetchRequest::new(
                https_url("localhost", &api_server, "/star-cred"),
                page_origin.clone(),
            )
        };
        assert_eq!(
            fetcher.fetch(star_cred).unwrap_err(),
            NetworkError::Cors(CorsError::AllowOriginMismatch),
            "{proto:?}: wildcard ACAO with Include credentials must fail"
        );

        // Verify the preflight request carried the exact expected CORS headers.
        let log = api_server.requests();
        let preflight = log
            .iter()
            .find(|r| r.method == "OPTIONS" && r.target == "/item")
            .unwrap();
        assert_eq!(preflight.header("origin"), Some("https://a.test:8443"));
        assert_eq!(
            preflight.header("access-control-request-method"),
            Some("PUT")
        );
        assert_eq!(
            preflight.header("access-control-request-headers"),
            Some("x-custom")
        );
    }
}

#[test]
fn websocket_cross_origin_cookies_cancellation_and_close_semantics() {
    let (cert, key) = tls_cert_and_key();

    // 1. Cross-origin cookie isolation, Origin header, Set-Cookie storage, and clean close.
    let ws_server = FixtureServer::start_websocket_tls(
        WsScript {
            protocol: Some("proto.v1".to_owned()),
            headers: vec![
                (
                    "Set-Cookie".to_owned(),
                    "ws_lax=1; Path=/; Secure; SameSite=Lax".to_owned(),
                ),
                (
                    "Set-Cookie".to_owned(),
                    "ws_part=2; Path=/; Secure; SameSite=None; Partitioned".to_owned(),
                ),
            ],
            ..WsScript::default()
        },
        &cert,
        &key,
    )
    .unwrap();

    let mut fetcher = build_fetcher(&[("localhost", &ws_server)], TransportLimits::default());
    let suffixes = PublicSuffixList::parse("test\n").unwrap();
    let page_origin = Url::parse("https://a.test:8443/", None).unwrap().origin();
    let ws_http_url = https_url("localhost", &ws_server, "/chat");
    let ws_origin = ws_http_url.origin();
    let site_a = suffixes.site(&page_origin);
    let site_ws = suffixes.site(&ws_origin);

    // Seed cookies on the WebSocket origin: Strict, Lax, unpartitioned None, and CHIPS Partitioned.
    fetcher
        .cookies_mut()
        .set_cookie(
            "strict_c=1; Path=/; Secure; SameSite=Strict",
            &CookieContext::navigation(&ws_http_url, Some(site_ws.clone())),
            NOW,
        )
        .unwrap();
    fetcher
        .cookies_mut()
        .set_cookie(
            "lax_c=1; Path=/; Secure; SameSite=Lax",
            &CookieContext::navigation(&ws_http_url, Some(site_ws.clone())),
            NOW,
        )
        .unwrap();
    fetcher
        .cookies_mut()
        .set_cookie(
            "unpart_none=1; Path=/; Secure; SameSite=None",
            &CookieContext::navigation(&ws_http_url, Some(site_ws.clone())),
            NOW,
        )
        .unwrap();
    fetcher
        .cookies_mut()
        .set_cookie(
            "part_c=1; Path=/; Secure; SameSite=None; Partitioned",
            &CookieContext {
                url: &ws_http_url,
                same_site: false,
                top_level_navigation: false,
                safe_method: true,
                http_api: true,
                top_level_site: Some(site_a.clone()),
            },
            NOW,
        )
        .unwrap();

    let wss_url = Url::parse(
        &format!("wss://localhost:{}/chat", ws_server.address().port()),
        None,
    )
    .unwrap();

    // Cross-origin WebSocket from https://a.test:8443 with default ThirdPartyCookies::Block:
    // must send Origin: https://a.test:8443 and ONLY the partitioned cookie `part_c=1`.
    let ws_req = WebSocketRequest::new(wss_url.clone(), &["proto.v1"]).unwrap();
    let socket = fetcher
        .open_websocket(
            ws_req,
            &page_origin,
            Some(&page_origin),
            Some(site_a.clone()),
        )
        .unwrap();
    let open_headers = match socket.next_event(Some(TIMEOUT)) {
        Some(WebSocketEvent::Open {
            protocol, headers, ..
        }) => {
            assert_eq!(protocol, "proto.v1");
            headers
        }
        other => panic!("expected Open, got {other:?}"),
    };
    fetcher.store_websocket_cookies(
        &wss_url,
        &open_headers,
        Some(&page_origin),
        Some(site_a.clone()),
    );
    socket.send(Message::Text("ping-cross".to_owned()));
    assert_eq!(
        socket.next_event(Some(TIMEOUT)),
        Some(WebSocketEvent::Message(Message::Text(
            "ping-cross".to_owned()
        )))
    );
    assert_eq!(socket.buffered_amount(), 0);
    socket.close(Some(1000), "done");
    assert_eq!(
        socket.next_event(Some(TIMEOUT)),
        Some(WebSocketEvent::Closed {
            code: 1000,
            reason: String::new(),
            clean: true,
        })
    );
    assert_eq!(socket.next_event(Some(Duration::from_millis(50))), None);

    let log = ws_server.requests();
    assert_eq!(log[0].header("origin"), Some("https://a.test:8443"));
    assert_eq!(log[0].header("cookie"), Some("part_c=1"));

    // Verify Set-Cookie storage from cross-site WebSocket handshake:
    // `ws_lax` (SameSite=Lax) was rejected in cross-site context; `ws_part` (Partitioned) was stored.
    let cross_header = fetcher
        .cookies_mut()
        .cookie_header(
            &CookieContext {
                url: &ws_http_url,
                same_site: false,
                top_level_navigation: false,
                safe_method: true,
                http_api: true,
                top_level_site: Some(site_a.clone()),
            },
            NOW,
        )
        .unwrap_or_default();
    assert!(cross_header.contains("part_c=1"), "got {cross_header:?}");
    assert!(cross_header.contains("ws_part=2"), "got {cross_header:?}");
    assert!(!cross_header.contains("ws_lax"), "got {cross_header:?}");

    // Same-origin WebSocket sends unpartitioned same-site cookies and NOT the foreign partition's cookies.
    fetcher
        .cookies_mut()
        .set_third_party(ThirdPartyCookies::Block);
    let same_origin_str = https_origin_str("localhost", &ws_server);
    let ws_same_req = WebSocketRequest::new(wss_url.clone(), &["proto.v1"]).unwrap();
    let same_socket = fetcher
        .open_websocket(
            ws_same_req,
            &ws_origin,
            Some(&ws_origin),
            Some(site_ws.clone()),
        )
        .unwrap();
    assert!(matches!(
        same_socket.next_event(Some(TIMEOUT)),
        Some(WebSocketEvent::Open { .. })
    ));
    same_socket.close(Some(1000), "done");
    assert!(matches!(
        same_socket.next_event(Some(TIMEOUT)),
        Some(WebSocketEvent::Closed { clean: true, .. })
    ));
    let log = ws_server.requests();
    assert_eq!(log[1].header("origin"), Some(same_origin_str.as_str()));
    let same_cookies = log[1].header("cookie").unwrap_or("");
    assert!(same_cookies.contains("strict_c=1"), "got {same_cookies:?}");
    assert!(same_cookies.contains("lax_c=1"), "got {same_cookies:?}");
    assert!(
        same_cookies.contains("unpart_none=1"),
        "got {same_cookies:?}"
    );
    assert!(!same_cookies.contains("part_c=1"), "got {same_cookies:?}");
    assert!(!same_cookies.contains("ws_part=2"), "got {same_cookies:?}");

    // 2. Server rejecting cross-origin handshake with 403 reports Handshake failure without opening.
    let reject_server = FixtureServer::start_websocket_tls(
        WsScript {
            reject_status: Some(403),
            ..WsScript::default()
        },
        &cert,
        &key,
    )
    .unwrap();
    let mut reject_fetcher =
        build_fetcher(&[("localhost", &reject_server)], TransportLimits::default());
    let reject_url = Url::parse(
        &format!("wss://localhost:{}/denied", reject_server.address().port()),
        None,
    )
    .unwrap();
    let rejected = reject_fetcher
        .open_websocket(
            WebSocketRequest::new(reject_url, &[]).unwrap(),
            &page_origin,
            Some(&page_origin),
            Some(site_a.clone()),
        )
        .unwrap();
    assert_eq!(
        rejected.next_event(Some(TIMEOUT)),
        Some(WebSocketEvent::Failed(WebSocketError::Handshake))
    );
    assert_eq!(
        rejected.next_event(Some(TIMEOUT)),
        Some(WebSocketEvent::Closed {
            code: 1006,
            reason: String::new(),
            clean: false,
        })
    );
    assert_eq!(rejected.next_event(Some(Duration::from_millis(50))), None);

    // 3. Mid-handshake cancellation via `close()` and via `Drop` both terminate promptly without hanging.
    let hold_server = FixtureServer::start_websocket_tls(
        WsScript {
            hold_handshake: true,
            ..WsScript::default()
        },
        &cert,
        &key,
    )
    .unwrap();
    let mut hold_fetcher =
        build_fetcher(&[("localhost", &hold_server)], TransportLimits::default());
    let hold_url = Url::parse(
        &format!("wss://localhost:{}/stall", hold_server.address().port()),
        None,
    )
    .unwrap();

    // 3a. Close mid-handshake -> Cancelled promptly.
    let stalled = hold_fetcher
        .open_websocket(
            WebSocketRequest::new(hold_url.clone(), &[]).unwrap(),
            &page_origin,
            Some(&page_origin),
            Some(site_a.clone()),
        )
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while hold_server.requests().is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(hold_server.requests().len(), 1);
    let cancel_start = Instant::now();
    stalled.close(Some(1000), "abort-handshake");
    assert_eq!(
        stalled.next_event(Some(Duration::from_secs(2))),
        Some(WebSocketEvent::Failed(WebSocketError::Transport(
            TransportError::Cancelled
        )))
    );
    assert!(
        cancel_start.elapsed() < Duration::from_secs(2),
        "mid-handshake WebSocket cancel took {:?}",
        cancel_start.elapsed()
    );
    assert_eq!(
        stalled.next_event(Some(Duration::from_secs(2))),
        Some(WebSocketEvent::Closed {
            code: 1006,
            reason: String::new(),
            clean: false,
        })
    );
    assert_eq!(stalled.next_event(Some(Duration::from_millis(50))), None);

    // 3b. Drop mid-handshake -> releases connection without blocking or panicking.
    let dropped = hold_fetcher
        .open_websocket(
            WebSocketRequest::new(hold_url, &[]).unwrap(),
            &page_origin,
            Some(&page_origin),
            Some(site_a),
        )
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while hold_server.requests().len() < 2 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(hold_server.requests().len(), 2);
    drop(dropped);
    // Dropping hold_server after dropping the client verifies the server thread exits cleanly.
    drop(hold_server);
}
