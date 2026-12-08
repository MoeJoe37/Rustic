//! Integration tests for P1 capabilities:
//! - `resilience.errors_named`: real engine/renderer failure causes preserved
//!   across IPC (never collapsed to "IPC protocol error") and rendered on a
//!   page-level error view.
//! - `web.errors`: dedicated, accessible, CSP-safe HTML error pages for DNS,
//!   TLS, Offline, Timeout, and Connection Refused failures with HTML-escaped
//!   URLs and Retry controls.
//! - `web.network_default`: interactive browser window reaches the public web
//!   out of the box without `--allow-origin` while preserving loopback/private
//!   SSRF isolation, `--offline` / explicit `--allow-origin` overrides, and
//!   per-site Shields/host controls.

use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::process::Command;
use std::sync::Arc;

use rustic_base::CancellationToken;
use rustic_block::dynamic::DynamicRules;
use rustic_block::engine::BlockEngine;
use rustic_block::lists::{ListLimits, compile};
use rustic_cli::chrome;
use rustic_cli::error_pages::{
    NetworkErrorPageKind, PageError, PageErrorKind, classify_network_error, decode_renderer_error,
    error_page_hit, error_retry_rect, render_error_page, render_network_error_page,
};
use rustic_cli::loader::LoadError;
use rustic_cli::network::{DefaultWebAccessPolicy, NetworkLoadError, NetworkSession};
use rustic_cli::tool_pages;
use rustic_harness::tokens::{Theme, ThemeName};
use rustic_net::fetch::NetworkError;
use rustic_net::fixture::{FixtureServer, Reply};
use rustic_net::navigation::NavigationError;
use rustic_net::site::PublicSuffixList;
use rustic_net::tls::CertificateError;
use rustic_net::{PolicyError, Resolver, TimeoutKind, TransportError};
use rustic_url::Url;

fn light_theme() -> Theme {
    Theme::get(ThemeName::Light)
}

fn assert_paints_cleanly(html: String) {
    let surface = chrome::paint_trusted(html, 800, 500, 1.0)
        .expect("error page HTML must lay out, paint, and rasterize cleanly");
    assert_eq!(surface.width(), 800);
    assert_eq!(surface.height(), 500);
    assert!(!surface.premultiplied().is_empty());
}

// ---------------------------------------------------------------------------
// 1. resilience.errors_named
// ---------------------------------------------------------------------------

#[test]
fn unsupported_engine_and_budget_errors_preserve_real_cause_and_paint() {
    let theme = light_theme();

    let unsupported_paint = PageError::new(
        PageErrorKind::UnsupportedPaint,
        "unsupported paint feature: perspective-3d",
    );
    assert_eq!(unsupported_paint.code, "ERR_UNSUPPORTED_PAINT");
    assert!(
        !unsupported_paint
            .cause
            .to_ascii_lowercase()
            .contains("ipc protocol")
    );

    let unsupported_flow = PageError::from_load_error(&LoadError::Formatting(
        rustic_layout::FormattingError::Unsupported { source: 7 },
    ));
    assert_eq!(unsupported_flow.kind, PageErrorKind::UnsupportedFlow);
    assert_eq!(unsupported_flow.code, "ERR_UNSUPPORTED_FLOW");
    assert!(unsupported_flow.cause.contains("principal box 7"));
    assert!(
        !unsupported_flow
            .cause
            .to_ascii_lowercase()
            .contains("ipc protocol")
    );

    let budget_err = PageError::from_load_error(&LoadError::FileTooLarge { limit: 1024 });
    assert_eq!(budget_err.kind, PageErrorKind::BudgetExceeded);
    assert_eq!(budget_err.code, "ERR_BUDGET_EXCEEDED");
    assert!(budget_err.cause.contains("1024"));

    let script_err = PageError::from_load_error(&LoadError::ScriptTurnLimit);
    assert_eq!(script_err.kind, PageErrorKind::ScriptError);
    assert_eq!(script_err.code, "ERR_SCRIPT_FAILED");
    assert!(script_err.cause.contains("timer-turn"));

    let hostile_url = "https://app.example/view?q=<script>alert(1)</script>&x=\"1\"";
    let html = tool_pages::render_error_page(hostile_url, &unsupported_paint, 800.0, 500.0, &theme);
    assert!(html.contains("Unsupported page feature"));
    assert!(html.contains("ERR_UNSUPPORTED_PAINT"));
    assert!(html.contains("unsupported paint feature: perspective-3d"));
    assert!(!html.contains("IPC protocol error"));
    assert!(!html.contains("<script>"));
    assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
    assert!(html.contains("href=\"rustic://retry\""));

    let (l, t, w, h) = error_retry_rect(800.0);
    assert!(error_page_hit(800.0, l + w / 2.0, t + h / 2.0));
    assert!(!error_page_hit(800.0, 2.0, 2.0));

    assert_paints_cleanly(html);
    assert_paints_cleanly(render_error_page(
        "https://app.example/grid",
        &unsupported_flow,
        800.0,
        500.0,
        &theme,
    ));
    assert_paints_cleanly(render_error_page(
        "https://app.example/huge",
        &budget_err,
        800.0,
        500.0,
        &theme,
    ));
    assert_paints_cleanly(render_error_page(
        "https://app.example/script",
        &script_err,
        800.0,
        500.0,
        &theme,
    ));
}

#[test]
fn live_renderer_failure_names_real_cause_instead_of_ipc_protocol_error() {
    let dir = std::env::temp_dir().join(format!("rustic-errors-named-live-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let page = dir.join("script_budget.html");
    // Trigger a deterministic script execution budget failure inside the live
    // renderer process so the broker must propagate the real cause instead of
    // reporting an IPC protocol error or restarting 3 times.
    std::fs::write(
        &page,
        "<!doctype html><body><script>while (true) {}</script></body>",
    )
    .unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_rustic"))
        .args(["drive", "--window", "320x200", "--input", "frame"])
        .arg(&page)
        .output()
        .expect("run rustic drive");
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("ERR_SCRIPT_FAILED") || stderr.to_ascii_lowercase().contains("limit"),
        "expected real script budget cause on stderr, got: {stderr}"
    );
    assert!(
        !stderr.contains("broke the IPC protocol"),
        "renderer failure must not collapse into IPC protocol error: {stderr}"
    );
    assert!(
        !stderr.contains("replaced 3 times"),
        "deterministic engine failure must not restart the renderer 3 times: {stderr}"
    );
}

#[test]
fn invalid_renderer_error_envelopes_are_rejected() {
    assert_eq!(decode_renderer_error(b""), None);
    assert_eq!(decode_renderer_error(b"plain stdout"), None);
    assert_eq!(
        decode_renderer_error(b"\x00RUSTIC_ERR_V1\nunknown_tag\ncause"),
        None
    );
    assert_eq!(
        decode_renderer_error(b"\x00RUSTIC_ERR_V1\nunsupported_paint\n   "),
        None
    );
    let oversized = vec![b'a'; 5000];
    assert_eq!(decode_renderer_error(&oversized), None);
}

// ---------------------------------------------------------------------------
// 2. web.errors
// ---------------------------------------------------------------------------

#[test]
fn distinct_network_error_pages_for_dns_tls_offline_timeout_and_hostile_urls() {
    let theme = light_theme();
    let hostile_url = "https://bad.example/<script>alert('xss')</script>?next=\"http://x\"&k=1";

    // DNS failure
    let dns_err = NetworkLoadError::Navigation(NavigationError::Network(NetworkError::Transport(
        TransportError::NameNotResolved,
    )));
    assert_eq!(
        classify_network_error(&dns_err),
        NetworkErrorPageKind::DnsNotFound
    );
    let dns_html = render_network_error_page(hostile_url, &dns_err, 800.0, 500.0, &theme);
    assert!(dns_html.contains("ERR_NAME_NOT_RESOLVED"));
    assert!(dns_html.contains("Server not found"));
    assert!(dns_html.contains("href=\"rustic://retry\""));
    assert!(dns_html.contains("Content-Security-Policy"));
    assert!(!dns_html.contains("<script>"));
    assert!(dns_html.contains("&lt;script&gt;alert(&#39;xss&#39;)&lt;/script&gt;"));
    assert_paints_cleanly(dns_html);

    // TLS / certificate failure (with specific cert details and NO silent bypass)
    let tls_err = NetworkLoadError::Navigation(NavigationError::Network(NetworkError::Transport(
        TransportError::Certificate(CertificateError::NotValidForName),
    )));
    assert_eq!(
        classify_network_error(&tls_err),
        NetworkErrorPageKind::TlsCertificate
    );
    let tls_html = render_network_error_page(hostile_url, &tls_err, 800.0, 500.0, &theme);
    assert!(tls_html.contains("ERR_CERT_INVALID"));
    assert!(tls_html.contains("Your connection is not private"));
    assert!(tls_html.contains("certificate is not valid for this host"));
    assert!(tls_html.contains("refuses to bypass TLS verification"));
    assert!(!tls_html.to_ascii_lowercase().contains("proceed anyway"));
    assert!(!tls_html.contains("<script>"));
    assert!(tls_html.contains("href=\"rustic://retry\""));
    assert_paints_cleanly(tls_html);

    // Offline / unreachable
    let offline_err = NetworkLoadError::Offline;
    assert_eq!(
        classify_network_error(&offline_err),
        NetworkErrorPageKind::Offline
    );
    let offline_net = NetworkLoadError::Navigation(NavigationError::Network(
        NetworkError::Transport(TransportError::Connect(ErrorKind::NetworkUnreachable)),
    ));
    assert_eq!(
        classify_network_error(&offline_net),
        NetworkErrorPageKind::Offline
    );
    let offline_html = render_network_error_page(hostile_url, &offline_err, 800.0, 500.0, &theme);
    assert!(offline_html.contains("ERR_INTERNET_DISCONNECTED"));
    assert!(offline_html.contains("You are offline"));
    assert!(offline_html.contains("href=\"rustic://retry\""));
    assert!(!offline_html.contains("<script>"));
    assert_paints_cleanly(offline_html);

    // Timeout
    let timeout_connect = NetworkLoadError::Navigation(NavigationError::Network(
        NetworkError::Transport(TransportError::ConnectTimeout),
    ));
    let timeout_idle = NetworkLoadError::Navigation(NavigationError::Network(
        NetworkError::Transport(TransportError::Timeout(TimeoutKind::Idle)),
    ));
    let timeout_head =
        NetworkLoadError::Navigation(NavigationError::Network(NetworkError::HeadTimeout));
    assert_eq!(
        classify_network_error(&timeout_connect),
        NetworkErrorPageKind::TimedOut
    );
    assert_eq!(
        classify_network_error(&timeout_idle),
        NetworkErrorPageKind::TimedOut
    );
    assert_eq!(
        classify_network_error(&timeout_head),
        NetworkErrorPageKind::TimedOut
    );
    let timeout_html =
        render_network_error_page(hostile_url, &timeout_connect, 800.0, 500.0, &theme);
    assert!(timeout_html.contains("ERR_TIMED_OUT"));
    assert!(timeout_html.contains("This site took too long to respond"));
    assert!(timeout_html.contains("href=\"rustic://retry\""));
    assert!(!timeout_html.contains("<script>"));
    assert_paints_cleanly(timeout_html);

    // Connection refused
    let refused_err = NetworkLoadError::Navigation(NavigationError::Network(
        NetworkError::Transport(TransportError::Connect(ErrorKind::ConnectionRefused)),
    ));
    assert_eq!(
        classify_network_error(&refused_err),
        NetworkErrorPageKind::ConnectionRefused
    );
    let refused_html = render_network_error_page(hostile_url, &refused_err, 800.0, 500.0, &theme);
    assert!(refused_html.contains("ERR_CONNECTION_REFUSED"));
    assert!(refused_html.contains("This site can&#39;t be reached"));
    assert_paints_cleanly(refused_html);
}

#[test]
fn offline_cli_flag_refuses_network_requests_with_offline_error() {
    let output = Command::new(env!("CARGO_BIN_EXE_rustic"))
        .args(["dump-dom", "--offline", "https://example.com/"])
        .output()
        .expect("run rustic --offline");
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("offline"),
        "expected offline error on stderr, got: {stderr}"
    );
}

// ---------------------------------------------------------------------------
// 3. web.network_default
// ---------------------------------------------------------------------------

#[test]
fn browser_window_default_policy_allows_public_web_and_blocks_private_ssrf() {
    let policy = DefaultWebAccessPolicy::for_browser_window();
    assert!(policy.allows_public_web());
    assert!(!policy.is_offline());

    let public_url = Url::parse("https://example.com/path", None).unwrap();
    assert!(policy.allows_navigation(&public_url).is_ok());

    let public_resolver: Box<Resolver> = Box::new(|host, port| {
        if host == "example.com" {
            Ok(vec![SocketAddr::new(
                IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)),
                port,
            )])
        } else {
            Ok(vec![])
        }
    });
    let resolved = policy
        .check_address(&public_url, &*public_resolver)
        .expect("public https:// origin must be reachable out of the box");
    assert_eq!(
        resolved,
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)), 443)
    );

    // SSRF protection: remote hosts resolving to loopback, private, CGNAT, or
    // link-local addresses must always be blocked with PolicyError::NotPublic.
    let ssrf_targets = [
        IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)),
        IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
        IpAddr::V4(Ipv4Addr::new(172, 16, 0, 1)),
        IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1)),
        IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254)),
        IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1)),
        IpAddr::V6(Ipv6Addr::LOCALHOST),
    ];
    let rebinding_url = Url::parse("https://rebind.example/", None).unwrap();
    for ip in ssrf_targets {
        let resolver: Box<Resolver> = Box::new(move |_, port| Ok(vec![SocketAddr::new(ip, port)]));
        assert_eq!(
            policy.check_address(&rebinding_url, &*resolver),
            Err(PolicyError::NotPublic),
            "expected SSRF target {ip} to be blocked"
        );
    }

    // Literal loopback / private IP URLs are also blocked by default.
    let noop_resolver: Box<Resolver> = Box::new(|_, _| Ok(vec![]));
    for literal in [
        "http://127.0.0.1:8080/",
        "http://192.168.0.1/",
        "http://[::1]:8080/",
    ] {
        let url = Url::parse(literal, None).unwrap();
        assert_eq!(
            policy.check_address(&url, &*noop_resolver),
            Err(PolicyError::NotPublic),
            "expected literal {literal} to be blocked"
        );
    }
}

#[test]
fn browser_window_policy_respects_offline_explicit_allow_origin_and_per_site_controls() {
    let example = Url::parse("https://example.com/", None).unwrap();
    let other = Url::parse("https://other.example/", None).unwrap();
    let public_resolver: Box<Resolver> = Box::new(|_, port| {
        Ok(vec![SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)),
            port,
        )])
    });

    // --offline overrides default browser window access.
    let offline_policy = DefaultWebAccessPolicy::for_browser_window().with_offline(true);
    assert!(matches!(
        offline_policy.allows_navigation(&example),
        Err(NetworkLoadError::Offline)
    ));
    assert_eq!(
        offline_policy.check_address(&example, &*public_resolver),
        Err(PolicyError::NotAllowed)
    );

    // Explicit --allow-origin restricts the browser window to granted origins
    // so isolated test harnesses stay hermetic.
    let fixture_origin = Url::parse("http://a.test/", None).unwrap();
    let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 18080);
    let restricted = DefaultWebAccessPolicy::from_cli_grants(
        vec![(fixture_origin.clone(), Some(loopback))],
        false,
        false,
        true,
    );
    assert!(!restricted.allows_public_web());
    assert_eq!(
        restricted.check_address(&fixture_origin, &*public_resolver),
        Ok(loopback)
    );
    assert_eq!(
        restricted.check_address(&other, &*public_resolver),
        Err(PolicyError::NotAllowed)
    );

    // Headless CLI commands without grants still stay default-deny.
    let headless = DefaultWebAccessPolicy::from_cli_grants(Vec::new(), false, false, false);
    assert!(!headless.allows_public_web());
    assert!(matches!(
        headless.allows_navigation(&example),
        Err(NetworkLoadError::NoGrants)
    ));

    // Per-site host blocking blocks exact host and subdomains, and can be lifted.
    let mut site_policy = DefaultWebAccessPolicy::for_browser_window();
    site_policy.block_host("tracker.example");
    let blocked_root = Url::parse("https://tracker.example/page", None).unwrap();
    let blocked_sub = Url::parse("https://cdn.tracker.example/x", None).unwrap();
    assert!(matches!(
        site_policy.allows_navigation(&blocked_root),
        Err(NetworkLoadError::Navigation(NavigationError::Network(
            NetworkError::BlockedByClient
        )))
    ));
    assert!(matches!(
        site_policy.allows_navigation(&blocked_sub),
        Err(NetworkLoadError::Navigation(NavigationError::Network(
            NetworkError::BlockedByClient
        )))
    ));
    assert!(site_policy.allows_navigation(&example).is_ok());
    site_policy.unblock_host("tracker.example");
    assert!(site_policy.allows_navigation(&blocked_root).is_ok());

    // Per-site Shields (BlockEngine) document rule blocks matching site while allowing others.
    let compiled = compile(
        "||ads.example^$document",
        &ListLimits::default(),
        &mut |_| None,
    )
    .unwrap();
    let blocker = Arc::new(BlockEngine::new(PublicSuffixList::bundled(), false));
    blocker.publish(compiled.filters, DynamicRules::default());
    let shielded = DefaultWebAccessPolicy::for_browser_window().with_blocker(blocker);
    let ad_url = Url::parse("https://ads.example/banner", None).unwrap();
    assert!(matches!(
        shielded.allows_navigation(&ad_url),
        Err(NetworkLoadError::Navigation(NavigationError::Network(
            NetworkError::BlockedByClient
        )))
    ));
    assert!(shielded.allows_navigation(&example).is_ok());
}

#[test]
fn network_session_for_browser_window_loads_allowed_fixture_and_enforces_site_block() {
    let server = FixtureServer::start([(
        "/",
        Reply::response(
            200,
            &[("Content-Type", "text/html; charset=utf-8")],
            b"<!doctype html><title>Hello</title><p>Welcome</p>",
        ),
    )])
    .expect("start fixture server");
    let origin = Url::parse("http://window.test/", None).unwrap();
    let mut policy = DefaultWebAccessPolicy::for_browser_window().with_in_process_transport(true);
    policy.allow_origin(origin, Some(server.address()));

    let doc = NetworkSession::for_browser_window(
        "http://window.test/",
        &policy,
        1024 * 1024,
        CancellationToken::default(),
    )
    .expect("browser window session should load granted page");
    assert!(!format!("{doc:?}").is_empty());

    // Blocking the host via per-site controls prevents the request before any
    // packet reaches the server.
    let before = server.requests().len();
    policy.block_host("window.test");
    let blocked = NetworkSession::for_browser_window(
        "http://window.test/",
        &policy,
        1024 * 1024,
        CancellationToken::default(),
    );
    assert!(matches!(
        blocked,
        Err(NetworkLoadError::Navigation(NavigationError::Network(
            NetworkError::BlockedByClient
        )))
    ));
    assert_eq!(server.requests().len(), before);
}
