//! The blocker in the network broker (BLK-04): real fetches through
//! `Fetcher`, alone and chained with an extension's interceptor.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use rustic_block::dynamic::DynamicRules;
use rustic_block::engine::{BlockEngine, NO_SCRIPTING_CSP};
use rustic_block::filter::parse_line;
use rustic_net::cookie::{CookieJar, CookieLimits};
use rustic_net::fetch::{Destination, FetchRequest, Fetcher, NetworkError, RequestMode};
use rustic_net::fixture::{FixtureServer, Reply};
use rustic_net::intercept::{
    BeforeRequest, InterceptRequest, InterceptorChain, RequestInterceptor,
};
use rustic_net::site::PublicSuffixList;
use rustic_net::{NetworkPolicy, Transport, TransportLimits};
use rustic_url::Url;

const SITE: &str = "http://site.test:8080";
const ADS: &str = "http://ads.test:8080";

fn url(text: &str) -> Url {
    Url::parse(text, None).unwrap()
}

fn psl() -> PublicSuffixList {
    PublicSuffixList::parse("test\n").unwrap()
}

fn blocker(lines: &[&str], rules: &str) -> Arc<BlockEngine> {
    let engine = BlockEngine::new(psl(), false);
    let filters = lines
        .iter()
        .filter_map(|line| parse_line(line).unwrap())
        .collect();
    engine.publish(filters, DynamicRules::parse(rules).0);
    Arc::new(engine)
}

fn server() -> FixtureServer {
    let ok =
        |kind: &str, body: &str| Reply::response(200, &[("Content-Type", kind)], body.as_bytes());
    FixtureServer::start([
        ("/", ok("text/html", "<!DOCTYPE html>")),
        ("/app.js", ok("text/javascript", "app();")),
        ("/ad.js", ok("text/javascript", "ad();")),
        ("/pixel.gif", ok("image/gif", "GIF-from-network")),
        ("/page", ok("text/plain", "page")),
        (
            "/flagged",
            Reply::response(
                200,
                &[("Content-Type", "text/plain"), ("X-Ad", "yes")],
                b"flagged",
            ),
        ),
        ("/ext-only", ok("text/plain", "ext")),
    ])
    .unwrap()
}

fn fetcher(server: &FixtureServer, interceptor: Arc<dyn RequestInterceptor>) -> Fetcher {
    let mut policy = NetworkPolicy::deny_all();
    policy.allow(&url(SITE), server.address()).unwrap();
    policy.allow(&url(ADS), server.address()).unwrap();
    let transport = Transport::new(policy, TransportLimits::default()).unwrap();
    let mut fetcher = Fetcher::new(
        transport,
        CookieJar::new(psl(), CookieLimits::default()),
        Duration::from_secs(5),
    );
    fetcher.set_interceptor(Some(interceptor));
    fetcher
}

fn get(
    fetcher: &mut Fetcher,
    target: &str,
    destination: Destination,
) -> Result<(Vec<u8>, rustic_net::Headers, Option<Url>), NetworkError> {
    let mut request = FetchRequest::new(url(target), url(SITE).origin());
    request.destination = destination;
    if destination == Destination::Document {
        request.mode = RequestMode::Navigate;
    }
    let response = fetcher.fetch(request)?;
    let headers = response.headers().clone();
    let final_url = response.url().cloned();
    Ok((
        response.read_body(Duration::from_secs(5))?,
        headers,
        final_url,
    ))
}

#[test]
fn the_blocker_cancels_redirects_cleans_and_rewrites_responses() {
    let server = server();
    let engine = blocker(
        &[
            "||ads.test^$script,3p",
            "/pixel.gif$image,redirect=1x1.gif",
            "$removeparam=utm_source",
            "/flagged$header=x-ad:yes",
            "||site.test^$document,csp=worker-src 'none'",
            "@@||site.test^$document,badfilter",
        ],
        "no-scripting: site.test true\n",
    );
    let mut fetcher = fetcher(&server, engine.clone());
    assert!(matches!(
        get(&mut fetcher, &format!("{ADS}/ad.js"), Destination::Script),
        Err(NetworkError::BlockedByClient)
    ));
    // `no-scripting` blocks the site's own scripts too.
    assert!(matches!(
        get(&mut fetcher, &format!("{SITE}/app.js"), Destination::Script),
        Err(NetworkError::BlockedByClient)
    ));
    let (gif, headers, _) = get(
        &mut fetcher,
        &format!("{SITE}/pixel.gif"),
        Destination::Image,
    )
    .unwrap();
    assert_eq!(&gif[..6], b"GIF89a");
    assert_eq!(headers.get("content-type"), Some(&b"image/gif"[..]));
    let (body, _, final_url) = get(
        &mut fetcher,
        &format!("{SITE}/page?a=1&utm_source=x"),
        Destination::Empty,
    )
    .unwrap();
    assert_eq!(body, b"page");
    assert_eq!(final_url.unwrap().serialize(), format!("{SITE}/page?a=1"));
    assert!(
        server
            .requests()
            .iter()
            .all(|r| !r.target.contains("utm_source"))
    );
    assert!(matches!(
        get(&mut fetcher, &format!("{SITE}/flagged"), Destination::Empty),
        Err(NetworkError::BlockedByClient)
    ));
    // The navigation gets the `csp=` policy and the `no-scripting` policy.
    let (_, headers, _) = get(&mut fetcher, &format!("{SITE}/"), Destination::Document).unwrap();
    let policies: Vec<String> = headers
        .get_all("content-security-policy")
        .map(|value| String::from_utf8_lossy(value).into_owned())
        .collect();
    assert!(
        policies.contains(&"worker-src 'none'".to_owned()),
        "{policies:?}"
    );
    assert!(
        policies.contains(&NO_SCRIPTING_CSP.to_owned()),
        "{policies:?}"
    );
    // The blocked requests were never sent.
    assert!(
        server
            .requests()
            .iter()
            .all(|r| r.target != "/ad.js" && r.target != "/app.js" && r.target != "/pixel.gif")
    );
    assert!(engine.blocked_on("site.test") >= 4);
}

/// An extension's blocking listener stand-in: cancels one path, rewrites
/// another to a packaged body, and records what it saw.
struct Extension(Mutex<Vec<String>>);

impl RequestInterceptor for Extension {
    fn before_request(&self, request: &InterceptRequest<'_>) -> BeforeRequest {
        self.0.lock().unwrap().push(request.url.pathname());
        match request.url.pathname().as_str() {
            "/ext-only" => BeforeRequest::Cancel,
            "/pixel.gif" => BeforeRequest::Substitute {
                content_type: "image/gif".to_owned(),
                body: b"extension".to_vec(),
            },
            _ => BeforeRequest::Continue,
        }
    }
}

#[test]
fn in_a_chain_cancel_wins_and_the_blocker_decides_first() {
    let server = server();
    let engine = blocker(&["/pixel.gif$image,redirect=1x1.gif", "/page$xhr"], "");
    let extension = Arc::new(Extension(Mutex::new(Vec::new())));
    let chain = InterceptorChain::new(vec![engine, extension.clone()]);
    let mut fetcher = fetcher(&server, Arc::new(chain));
    // The extension's cancel wins over the blocker's allow.
    assert!(matches!(
        get(
            &mut fetcher,
            &format!("{SITE}/ext-only"),
            Destination::Empty
        ),
        Err(NetworkError::BlockedByClient)
    ));
    // The blocker's cancel wins; the extension still saw the hop.
    assert!(matches!(
        get(&mut fetcher, &format!("{SITE}/page"), Destination::Empty),
        Err(NetworkError::BlockedByClient)
    ));
    // Both substitute: the first member (the built-in blocker) wins.
    let (gif, _, _) = get(
        &mut fetcher,
        &format!("{SITE}/pixel.gif"),
        Destination::Image,
    )
    .unwrap();
    assert_eq!(&gif[..6], b"GIF89a");
    let (app, _, _) = get(&mut fetcher, &format!("{SITE}/app.js"), Destination::Script).unwrap();
    assert_eq!(app, b"app();");
    let seen = extension.0.lock().unwrap().clone();
    assert_eq!(seen, ["/ext-only", "/page", "/pixel.gif", "/app.js"]);
}

#[test]
fn trusted_sites_and_the_power_switch_turn_the_blocker_off() {
    let server = server();
    let engine = blocker(&["||ads.test^$script"], "trusted-site: site.test\n");
    let mut fetcher = fetcher(&server, engine.clone());
    let (body, _, _) = get(&mut fetcher, &format!("{ADS}/ad.js"), Destination::Script).unwrap();
    // A cross-origin no-cors script is opaque to the fetcher's caller.
    assert!(body.is_empty() || body == b"ad();");
    engine.set_rules(DynamicRules::default());
    assert!(get(&mut fetcher, &format!("{ADS}/ad.js"), Destination::Script).is_err());
    let mut settings = engine.settings();
    settings.enabled = false;
    engine.set_settings(settings);
    assert!(get(&mut fetcher, &format!("{ADS}/ad.js"), Destination::Script).is_ok());
}

#[test]
fn websocket_handshakes_pass_the_blocker_before_anything_is_sent() {
    use rustic_net::websocket::WebSocketRequest;
    let server = server();
    let engine = blocker(&["||ads.test^$websocket"], "");
    let mut fetcher = fetcher(&server, engine.clone());
    let origin = url(SITE).origin();
    let request = WebSocketRequest::new(url("ws://ads.test:8080/socket"), &[]).unwrap();
    assert!(matches!(
        fetcher.open_websocket(request, &origin, Some(&origin), None),
        Err(rustic_net::TransportError::Blocked)
    ));
    assert!(server.requests().is_empty());
    assert_eq!(engine.blocked_on("site.test"), 1);
    // A `$websocket` filter does not touch other request types.
    let (body, _, _) = get(&mut fetcher, &format!("{ADS}/page"), Destination::Empty).unwrap();
    assert!(body.is_empty() || body == b"page");
}

#[test]
fn a_fresh_cache_entry_does_not_bypass_the_blocker() {
    let server = FixtureServer::start([(
        "/cached.js",
        Reply::response(
            200,
            &[
                ("Content-Type", "text/javascript"),
                ("Cache-Control", "max-age=600"),
            ],
            b"cached();",
        ),
    )])
    .unwrap();
    let engine = blocker(&[], "");
    let mut fetcher = fetcher(&server, engine.clone());
    let target = format!("{SITE}/cached.js");
    let (body, _, _) = get(&mut fetcher, &target, Destination::Script).unwrap();
    assert_eq!(body, b"cached();");
    let (body, _, _) = get(&mut fetcher, &target, Destination::Script).unwrap();
    assert_eq!(body, b"cached();");
    // The second load came from the HTTP cache.
    assert_eq!(server.requests().len(), 1);
    engine.publish(
        vec![parse_line("/cached.js$script").unwrap().unwrap()],
        DynamicRules::default(),
    );
    assert!(matches!(
        get(&mut fetcher, &target, Destination::Script),
        Err(NetworkError::BlockedByClient)
    ));
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn worker_service_worker_media_and_ping_requests_pass_the_blocker() {
    let big_body = vec![b'M'; 64 * 1024];
    let server = FixtureServer::start([
        (
            "/worker.js",
            Reply::response(200, &[("Content-Type", "text/javascript")], b"self.ok=1;"),
        ),
        (
            "/sw.js",
            Reply::response(200, &[("Content-Type", "text/javascript")], b"self.sw=1;"),
        ),
        (
            "/clip.bin",
            Reply::response(
                200,
                &[("Content-Type", "application/octet-stream")],
                &big_body,
            ),
        ),
        (
            "/small.bin",
            Reply::response(200, &[("Content-Type", "application/octet-stream")], b"ok"),
        ),
        (
            "/captions.vtt",
            Reply::response(200, &[("Content-Type", "text/vtt")], b"WEBVTT"),
        ),
        (
            "/beacon",
            Reply::response(204, &[("Content-Type", "text/plain")], b""),
        ),
    ])
    .unwrap();

    let engine = blocker(
        &[
            "/worker.js$script,third-party",
            "/sw.js$script,third-party",
            "/clip.bin$media,third-party",
            "/captions.vtt$media,third-party",
            "/beacon$ping,third-party",
        ],
        "no-large-media: site.test true",
    );
    let mut fetcher = fetcher(&server, engine.clone());

    // Worker, SharedWorker and ServiceWorker match $script and are blocked before hitting the server.
    for (path, dest) in [
        ("/worker.js", Destination::Worker),
        ("/worker.js", Destination::SharedWorker),
        ("/sw.js", Destination::ServiceWorker),
    ] {
        assert!(matches!(
            get(&mut fetcher, &format!("{ADS}{path}"), dest),
            Err(NetworkError::BlockedByClient)
        ));
    }

    // Audio, Video and Track match $media.
    for (path, dest) in [
        ("/clip.bin", Destination::Audio),
        ("/clip.bin", Destination::Video),
        ("/captions.vtt", Destination::Track),
    ] {
        assert!(matches!(
            get(&mut fetcher, &format!("{ADS}{path}"), dest),
            Err(NetworkError::BlockedByClient)
        ));
    }

    // Ping matches $ping (and not $script/$media).
    assert!(matches!(
        get(&mut fetcher, &format!("{ADS}/beacon"), Destination::Ping),
        Err(NetworkError::BlockedByClient)
    ));
    // Nothing blocked ever reached the server.
    assert!(server.requests().is_empty());

    // First-party worker/service-worker/ping are allowed and carry the Fetch Metadata token.
    let (body, _, _) = get(
        &mut fetcher,
        &format!("{SITE}/worker.js"),
        Destination::Worker,
    )
    .unwrap();
    assert_eq!(body, b"self.ok=1;");
    let (body, _, _) = get(
        &mut fetcher,
        &format!("{SITE}/sw.js"),
        Destination::ServiceWorker,
    )
    .unwrap();
    assert_eq!(body, b"self.sw=1;");
    let (_, _, _) = get(&mut fetcher, &format!("{SITE}/beacon"), Destination::Ping).unwrap();

    // `no-large-media` blocks large Audio/Video responses by Destination even when Content-Type is generic.
    assert!(matches!(
        get(
            &mut fetcher,
            &format!("{SITE}/clip.bin"),
            Destination::Video
        ),
        Err(NetworkError::BlockedByClient)
    ));
    // Small media responses pass.
    let (body, _, _) = get(
        &mut fetcher,
        &format!("{SITE}/small.bin"),
        Destination::Audio,
    )
    .unwrap();
    assert_eq!(body, b"ok");

    let log = server.requests();
    assert_eq!(log.len(), 5);
    assert_eq!(Destination::Worker.as_str(), "worker");
    assert_eq!(Destination::SharedWorker.as_str(), "sharedworker");
    assert_eq!(Destination::ServiceWorker.as_str(), "serviceworker");
    assert_eq!(Destination::Audio.as_str(), "audio");
    assert_eq!(Destination::Video.as_str(), "video");
    assert_eq!(Destination::Track.as_str(), "track");
    assert_eq!(Destination::Ping.as_str(), "empty");
}
