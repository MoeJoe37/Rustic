//! End-to-end extension host: background pages, isolated content worlds,
//! messaging, storage, blocking requests through the network broker, and
//! revocation (EXT-03 to EXT-06, EXT-09, EXT-10).

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use common::{manifest, package};
use rustic_engine::{Engine, ScriptedDocument, TaskLimits};
use rustic_extensions::host::ExtensionHost;
use rustic_extensions::manifest::RunAt;
use rustic_extensions::permissions::PermissionSet;
use rustic_extensions::web_request::{Event, RequestDetails, ResourceType};
use rustic_html::ParserLimits;
use rustic_url::Url;

fn url(text: &str) -> Url {
    Url::parse(text, None).unwrap()
}

fn page(engine: &mut Engine, markup: &str) -> ScriptedDocument {
    let mut load = engine.begin_document(ParserLimits::default()).unwrap();
    load.feed(markup.as_bytes()).unwrap();
    load.finish()
        .unwrap()
        .into_scripted(TaskLimits::default())
        .unwrap()
}

fn page_eval(document: &mut ScriptedDocument, source: &str) -> String {
    document
        .evaluate_for_devtools(&rustic_js::Source::from_str_limited(source, 1 << 20).unwrap())
        .unwrap()
        .unwrap()
}

const BACKGROUND: &str = r#"
    var seen = [];
    rustic.runtime.onMessage.addListener(function (message, sender, reply) {
        seen.push(message.kind + ':' + sender.tab.id + ':' + sender.frameId);
        reply({ echoed: message.kind, from: sender.id });
    });
    rustic.webRequest.onBeforeRequest.addListener(function (details) {
        if (details.url.indexOf('/ads/') >= 0) {
            return { cancel: true };
        }
        if (details.url.indexOf('/tracker.js') >= 0) {
            return { redirectUrl: rustic.runtime.getURL('noop.js') };
        }
        if (details.url.indexOf('/spin') >= 0) {
            for (;;) {}
        }
    }, { urls: ['<all_urls>'], types: ['script', 'image', 'xmlhttprequest'] }, ['blocking']);
    rustic.storage.local.set({ ready: true });
"#;

const CONTENT: &str = r#"
    var contentSecret = 'world-only';
    document.body.setAttribute('data-touched', 'yes');
    var pageGlobal = typeof window.pageSecret;
    rustic.runtime.sendMessage({ kind: 'hello' }, function (reply) {
        document.body.setAttribute('data-reply', reply.echoed + '/' + (reply.from.length));
    });
"#;

fn install(host: &mut ExtensionHost) -> rustic_extensions::package::ExtensionId {
    let bytes = package(
        7,
        &manifest(
            r#", "permissions": ["storage", "webRequest", "webRequestBlocking", "<all_urls>"],
               "background": {"scripts": ["background.js"]},
               "content_scripts": [{"matches": ["https://*.example/*"], "js": ["content.js"], "run_at": "document_end"}],
               "web_accessible_resources": ["noop.js"], "browser_action": {"default_title": "Block"}"#,
        ),
        &[
            ("background.js", BACKGROUND),
            ("content.js", CONTENT),
            ("noop.js", "(function(){})();"),
        ],
    );
    let prompt = host.request_install(&bytes).unwrap();
    assert!(
        prompt
            .render()
            .contains("Block and change network requests")
    );
    let id = prompt.extension.clone();
    host.approve_install(&id).unwrap();
    assert!(host.background_running(&id));
    id
}

fn details(target: &str) -> RequestDetails {
    RequestDetails {
        request_id: 1,
        url: url(target),
        method: "GET".into(),
        resource_type: ResourceType::Script,
        tab_id: Some(1),
        frame_id: 0,
        initiator: Some("https://site.example".into()),
        private: false,
        browser_internal: false,
        document_epoch: 0,
        headers: Vec::new(),
        status_code: None,
        redirect_url: None,
    }
}

#[test]
fn content_scripts_run_isolated_and_message_the_background() {
    let mut host = ExtensionHost::new();
    let id = install(&mut host);
    let mut engine = Engine::new(8);
    let mut pages = BTreeMap::new();
    let mut document = page(&mut engine, "<!doctype html><body><p id=p>x</p></body>");
    page_eval(
        &mut document,
        "window.pageSecret = 'page-only'; Array.prototype.evil = 1;",
    );
    let ran = host
        .inject(
            1,
            0,
            1,
            &url("https://site.example/"),
            false,
            &mut document,
            RunAt::DocumentEnd,
        )
        .unwrap();
    assert_eq!(ran, 1);
    assert_eq!(host.world_count(), 1);
    pages.insert((1, 0), document);
    host.pump(&mut pages);
    host.flush(&mut pages);
    let document = pages.get_mut(&(1, 0)).unwrap();
    // Shared DOM, separate globals and prototypes.
    assert_eq!(
        page_eval(document, "document.body.getAttribute('data-touched')"),
        "yes"
    );
    assert_eq!(page_eval(document, "typeof contentSecret"), "undefined");
    assert_eq!(page_eval(document, "typeof rustic"), "undefined");
    assert_eq!(
        host.evaluate_in_world(
            &id,
            1,
            0,
            document,
            "pageGlobal + ',' + typeof [].evil + ',' + typeof rustic.webRequest"
        )
        .unwrap(),
        "undefined,undefined,undefined"
    );
    // Expandos on a node are per world.
    page_eval(document, "document.getElementById('p').mark = 'page'");
    assert_eq!(
        host.evaluate_in_world(
            &id,
            1,
            0,
            document,
            "String(document.getElementById('p').mark)"
        )
        .unwrap(),
        "undefined"
    );
    // The round trip: the background saw the content context, attributed.
    assert_eq!(
        host.evaluate_in_background(&id, "seen.join()").unwrap(),
        "hello:1:0"
    );
    assert_eq!(
        page_eval(document, "document.body.getAttribute('data-reply')"),
        "hello/32"
    );

    // Collections in either agent keep nodes the other reaches.
    host.evaluate_in_world(
        &id,
        1,
        0,
        document,
        "var kept = document.createElement('div'); kept.id = 'kept'; 1",
    )
    .unwrap();
    page_eval(document, "for (let i = 0; i < 20000; i++) { ({}); } 1");
    assert_eq!(
        host.evaluate_in_world(&id, 1, 0, document, "kept.id")
            .unwrap(),
        "kept"
    );

    // Navigation ends the world.
    host.document_gone(1, 0);
    assert_eq!(host.world_count(), 0);
}

#[test]
fn blocking_listeners_cancel_redirect_and_time_out() {
    let mut host = ExtensionHost::new();
    let id = install(&mut host);
    let cancel = host.web_request(
        Event::BeforeRequest,
        &details("https://cdn.example/ads/banner.js"),
    );
    assert!(cancel.cancel);
    let redirect = host.web_request(
        Event::BeforeRequest,
        &details("https://cdn.example/tracker.js"),
    );
    assert_eq!(redirect.resource, Some((id.clone(), "noop.js".to_owned())));
    assert_eq!(host.resource(&id, "noop.js").unwrap().0, "text/javascript");
    assert_eq!(
        host.resource(&id, "background.js"),
        None,
        "not web accessible"
    );
    // A looping listener is cancelled by its step budget; the request continues.
    let spin = host.web_request(Event::BeforeRequest, &details("https://cdn.example/spin"));
    assert!(!spin.cancel);
    assert!(spin.notes.iter().any(|note| note.contains("deadline")));
    // Types outside the filter are not shown.
    let mut style = details("https://cdn.example/ads/x.css");
    style.resource_type = ResourceType::Stylesheet;
    assert!(!host.web_request(Event::BeforeRequest, &style).cancel);
    // Revoking host access removes the hook at once.
    host.revoke(&id, &PermissionSet::from_entries(["<all_urls>"]).unwrap())
        .unwrap();
    assert!(
        !host
            .web_request(
                Event::BeforeRequest,
                &details("https://cdn.example/ads/banner.js")
            )
            .cancel
    );
    // Disabling stops the background.
    host.disable(&id).unwrap();
    assert!(!host.background_running(&id));
}

#[test]
fn storage_and_actions_reach_the_system() {
    let mut host = ExtensionHost::new();
    let id = install(&mut host);
    let stored = host
        .system
        .get(&id)
        .unwrap()
        .storage
        .get("ready")
        .map(str::to_owned);
    assert_eq!(stored.as_deref(), Some("true"));
    host.evaluate_in_background(
        &id,
        "rustic.browserAction.setBadgeText({ text: '42', tabId: 3 }); rustic.storage.local.get('ready').then(function (v) { globalThis.got = v.ready; }); 1",
    )
    .unwrap();
    assert_eq!(
        host.evaluate_in_background(&id, "String(got)").unwrap(),
        "true"
    );
    let action = host.system.get(&id).unwrap().action.as_ref().unwrap();
    assert_eq!(action.effective(3).badge_text.as_deref(), Some("42"));
    assert_eq!(action.effective(4).badge_text, None);
    // permissions.request outside a gesture is refused.
    host.evaluate_in_background(
        &id,
        "rustic.permissions.request({ permissions: ['tabs'] }).catch(function (e) { globalThis.denied = e.message; }); 1",
    )
    .unwrap();
    assert!(
        host.evaluate_in_background(&id, "denied")
            .unwrap()
            .contains("user gesture")
    );
    assert!(host.system.developer_summary()[0].contains("listeners=1"));
}

#[test]
fn the_broker_interceptor_blocks_fetches_on_another_thread() {
    use rustic_net::fetch::{Destination, FetchRequest, Fetcher, NetworkError};
    use rustic_net::fixture::FixtureServer;

    let mut host = ExtensionHost::new();
    install(&mut host);
    use rustic_net::cookie::{CookieJar, CookieLimits};
    use rustic_net::fixture::Reply;
    use rustic_net::site::PublicSuffixList;
    use rustic_net::{NetworkPolicy, Transport, TransportLimits};
    let body =
        |text: &str| Reply::response(200, &[("Content-Type", "text/javascript")], text.as_bytes());
    let server = FixtureServer::start([
        ("/ads/a.js", body("ad();")),
        ("/tracker.js", body("track();")),
        ("/app.js", body("real();")),
    ])
    .unwrap();
    let (interceptor, calls) = rustic_extensions::broker::channel_pair();
    let origin = "http://cdn.test:8080";
    let mut policy = NetworkPolicy::deny_all();
    policy.allow(&url(origin), server.address()).unwrap();
    let fetches = std::thread::spawn(move || {
        let _server = server;
        let transport = Transport::new(policy, TransportLimits::default()).unwrap();
        let suffixes = PublicSuffixList::parse("test\n").unwrap();
        let mut fetcher = Fetcher::new(
            transport,
            CookieJar::new(suffixes, CookieLimits::default()),
            Duration::from_secs(5),
        );
        fetcher.set_interceptor(Some(Arc::new(interceptor)));
        let fetch = |fetcher: &mut Fetcher, path: &str| {
            let mut request =
                FetchRequest::new(url(&format!("{origin}{path}")), url(origin).origin());
            request.destination = Destination::Script;
            fetcher
                .fetch(request)
                .map(|response| response.read_body(Duration::from_secs(5)).unwrap())
        };
        let blocked = fetch(&mut fetcher, "/ads/a.js");
        let substituted = fetch(&mut fetcher, "/tracker.js").unwrap();
        let passed = fetch(&mut fetcher, "/app.js").unwrap();
        (
            matches!(blocked, Err(NetworkError::BlockedByClient)),
            substituted,
            passed,
        )
    });
    let mut served = 0;
    while !fetches.is_finished() {
        served += host.serve_broker(&calls, Duration::from_millis(20));
    }
    let (blocked, substituted, passed) = fetches.join().unwrap();
    assert!(blocked);
    assert_eq!(substituted, b"(function(){})();");
    assert_eq!(passed, b"real();");
    assert!(served >= 3);
}
