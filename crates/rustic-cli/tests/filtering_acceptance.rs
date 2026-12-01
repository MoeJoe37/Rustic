//! M9 Desktop acceptance suite for Rustic MV2 extensions and Rustic Block
//! (ADR 0102, `filtering.acceptance`, `extensions.platforms`, `filtering.port`,
//! `filtering.broker`).
//!
//! Covers end-to-end broker blocking across all Fetch destinations (including
//! redirects, HTTP cache, WebSocket, worker, service-worker, media, and ping),
//! cosmetic/procedural/scriptlet injection, dynamic rules, trusted sites,
//! transactional list updates and backup/restore, extension content scripts,
//! toolbar actions and popups, native Rustic Block shell panels with layout
//! hit-testing for the element picker and zapper, and isolation/budget
//! invariants.

use std::collections::BTreeMap;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use rustic_block::content;
#[cfg(feature = "window")]
use rustic_block::dashboard::PopupModel;
use rustic_block::dashboard::{Dashboard, RestoreError};
use rustic_block::dynamic::DynamicRules;
use rustic_block::engine::BlockEngine;
use rustic_block::filter::parse_line;
use rustic_block::lists::{ListAuth, ListLimits, ListManager};
#[cfg(feature = "window")]
use rustic_cli::chrome::{
    self, BlockerPanel, ExtensionToolbar, apply_picked_filter, paint_trusted, pick_element_at,
    render_blocker_panel, zap_element_at,
};
#[cfg(feature = "window")]
use rustic_cli::loader::{self, LoaderLimits};
use rustic_engine::{Engine, TaskLimits};
use rustic_extensions::host::{
    ExtensionHost, NoPages, POPUP_MAX_HEIGHT_PX, POPUP_MAX_WIDTH_PX, apply_content_scripts,
};
use rustic_extensions::manifest::RunAt;
use rustic_extensions::package::pack;
use rustic_html::ParserLimits;
#[cfg(feature = "window")]
use rustic_layout::View;
use rustic_net::cookie::{CookieJar, CookieLimits};
use rustic_net::crypto::SigningKey;
use rustic_net::fetch::{Destination, FetchRequest, Fetcher, NetworkError, RequestMode};
use rustic_net::fixture::{FixtureServer, Reply};
use rustic_net::intercept::{InterceptorChain, RequestInterceptor};
use rustic_net::site::PublicSuffixList;
use rustic_net::websocket::WebSocketRequest;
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

fn eval_script<C: rustic_base::Clock>(
    doc: &mut rustic_engine::ScriptedDocument<C>,
    code: &str,
) -> String {
    let source = rustic_js::Source::from_str_limited(code, rustic_js::MAX_SOURCE_UNITS).unwrap();
    doc.evaluate_for_devtools(&source).unwrap().unwrap()
}

fn fetch_with(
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
fn desktop_acceptance_broker_blocking_all_destinations_redirects_cache_and_websockets() {
    let large_media = vec![b'V'; 64 * 1024];
    let server = FixtureServer::start([
        (
            "/",
            Reply::response(200, &[("Content-Type", "text/html")], b"<!doctype html>"),
        ),
        (
            "/ad.js",
            Reply::response(200, &[("Content-Type", "text/javascript")], b"ad();"),
        ),
        (
            "/worker.js",
            Reply::response(200, &[("Content-Type", "text/javascript")], b"w();"),
        ),
        (
            "/sw.js",
            Reply::response(200, &[("Content-Type", "text/javascript")], b"sw();"),
        ),
        (
            "/video.bin",
            Reply::response(
                200,
                &[("Content-Type", "application/octet-stream")],
                &large_media,
            ),
        ),
        (
            "/ping",
            Reply::response(204, &[("Content-Type", "text/plain")], b""),
        ),
        (
            "/redir.js",
            Reply::response(200, &[("Content-Type", "text/javascript")], b"track();"),
        ),
        (
            "/cached.js",
            Reply::response(
                200,
                &[
                    ("Content-Type", "text/javascript"),
                    ("Cache-Control", "max-age=600"),
                ],
                b"cached();",
            ),
        ),
        (
            "/page",
            Reply::response(200, &[("Content-Type", "text/plain")], b"clean"),
        ),
    ])
    .unwrap();

    let engine = Arc::new(BlockEngine::new(psl(), false));
    let rules = [
        "/ad.js$script,third-party",
        "/worker.js$script,third-party",
        "/sw.js$script,third-party",
        "/video.bin$media,third-party",
        "/ping$ping,third-party",
        "||ads.test^$websocket",
        "/redir.js$script,redirect=noopjs",
        "/page$removeparam=utm_source",
        "||site.test^$csp=img-src 'self'",
    ];
    let filters: Vec<_> = rules
        .iter()
        .filter_map(|line| parse_line(line).unwrap())
        .collect();
    engine.publish(
        filters,
        DynamicRules::parse("no-large-media: site.test true").0,
    );

    // Chain the blocker with a second extension interceptor; cancel wins.
    let (ext_interceptor, calls) = rustic_extensions::broker::channel_pair();
    let ext_arc = Arc::new(ext_interceptor);
    let ext_thread = std::thread::spawn(move || {
        let mut host = ExtensionHost::new();
        for _ in 0..40 {
            host.serve_broker(&calls, Duration::from_millis(10));
        }
    });

    let chain: Arc<dyn RequestInterceptor> =
        Arc::new(InterceptorChain::new(vec![engine.clone(), ext_arc.clone()]));
    let mut policy = NetworkPolicy::deny_all();
    policy.allow(&url(SITE), server.address()).unwrap();
    policy.allow(&url(ADS), server.address()).unwrap();
    let transport = Transport::new(policy, TransportLimits::default()).unwrap();
    let mut fetcher = Fetcher::new(
        transport,
        CookieJar::new(psl(), CookieLimits::default()),
        Duration::from_secs(5),
    );
    fetcher.set_interceptor(Some(chain));

    // Script, Worker, SharedWorker, ServiceWorker, Audio, Video, Track, Ping all blocked.
    for (path, dest) in [
        ("/ad.js", Destination::Script),
        ("/worker.js", Destination::Worker),
        ("/worker.js", Destination::SharedWorker),
        ("/sw.js", Destination::ServiceWorker),
        ("/video.bin", Destination::Audio),
        ("/video.bin", Destination::Video),
        ("/video.bin", Destination::Track),
        ("/ping", Destination::Ping),
    ] {
        assert!(
            matches!(
                fetch_with(&mut fetcher, &format!("{ADS}{path}"), dest),
                Err(NetworkError::BlockedByClient)
            ),
            "expected block for {path} ({dest:?})"
        );
    }

    // WebSocket blocked before handshake.
    let ws = WebSocketRequest::new(url("ws://ads.test:8080/ws"), &[]).unwrap();
    assert!(matches!(
        fetcher.open_websocket(ws, &url(SITE).origin(), Some(&url(SITE).origin()), None),
        Err(rustic_net::TransportError::Blocked)
    ));

    // Redirect to packaged noopjs resource without contacting server.
    let (body, _, _) = fetch_with(
        &mut fetcher,
        &format!("{SITE}/redir.js"),
        Destination::Script,
    )
    .unwrap();
    assert!(!body.is_empty());
    assert!(!server.requests().iter().any(|r| r.target == "/redir.js"));

    // $removeparam strips tracking parameter before hitting server.
    let (body, _, final_url) = fetch_with(
        &mut fetcher,
        &format!("{SITE}/page?utm_source=ad&keep=1"),
        Destination::Empty,
    )
    .unwrap();
    assert_eq!(body, b"clean");
    assert_eq!(
        final_url.as_ref().map(Url::serialize).as_deref(),
        Some("http://site.test:8080/page?keep=1")
    );

    // $csp injects Content-Security-Policy on document response.
    let (_, headers, _) =
        fetch_with(&mut fetcher, &format!("{SITE}/"), Destination::Document).unwrap();
    let csp = headers
        .combined("content-security-policy")
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default();
    assert!(csp.contains("img-src 'self'"), "{csp}");

    // no-large-media blocks large first-party video by Destination.
    assert!(matches!(
        fetch_with(
            &mut fetcher,
            &format!("{SITE}/video.bin"),
            Destination::Video
        ),
        Err(NetworkError::BlockedByClient)
    ));

    // HTTP cache does not bypass newly published block rules.
    let (cached, _, _) = fetch_with(
        &mut fetcher,
        &format!("{SITE}/cached.js"),
        Destination::Script,
    )
    .unwrap();
    assert_eq!(cached, b"cached();");
    let before_count = server.requests().len();
    let (cached2, _, _) = fetch_with(
        &mut fetcher,
        &format!("{SITE}/cached.js"),
        Destination::Script,
    )
    .unwrap();
    assert_eq!(cached2, b"cached();");
    assert_eq!(server.requests().len(), before_count);

    engine.publish(
        vec![parse_line("/cached.js$script").unwrap().unwrap()],
        DynamicRules::default(),
    );
    assert!(matches!(
        fetch_with(
            &mut fetcher,
            &format!("{SITE}/cached.js"),
            Destination::Script
        ),
        Err(NetworkError::BlockedByClient)
    ));
    drop(fetcher);
    drop(ext_arc);
    let _ = ext_thread.join();
}

#[test]
fn desktop_acceptance_cosmetic_procedural_scriptlets_dynamic_rules_and_backup_restore() {
    let mut dashboard = Dashboard::default();
    dashboard.settings.logger = true;
    dashboard.settings.advanced_user = true;
    assert!(dashboard.add_user_filter("site.test##.ad"));
    assert!(dashboard.add_user_filter("site.test##.promo:has-text(Sponsored)"));
    assert!(dashboard.add_user_filter("site.test##+js(set-constant, adsOn, false)"));
    assert!(dashboard.add_user_filter("||popup.test^$popup"));
    dashboard.rules = DynamicRules::parse("no-popups: strict.test true\n").0;

    let mut lists = ListManager::new(ListLimits {
        max_bytes: 32,
        ..ListLimits::default()
    });
    lists.subscribe(
        "user",
        "User List",
        "https://lists.test/user.txt",
        ListAuth::User,
    );
    lists
        .update("user", b"||tracker.test^$script\n", None, 1, &mut |_| None)
        .unwrap();

    // Tampered/oversized list update rolls back atomically, keeping previous rules.
    assert!(
        lists
            .update(
                "user",
                b"||much-too-long-oversized-list-update.test^$script\n",
                None,
                2,
                &mut |_| None,
            )
            .is_err()
    );
    assert_eq!(lists.active_filters().len(), 1);

    let engine = BlockEngine::new(psl(), false);
    dashboard.publish(&engine, &lists);

    // Popup blocking via BlockEngine::allow_popup.
    assert!(!engine.allow_popup(&url("https://site.test/"), &url("https://popup.test/win")));
    assert!(!engine.allow_popup(&url("https://strict.test/"), &url("https://other.test/win")));
    assert!(engine.allow_popup(&url("https://site.test/"), &url("https://safe.test/win")));

    // Cosmetic + procedural + scriptlet injection on a ScriptedDocument.
    let mut dom_engine = Engine::new(4);
    let mut load = dom_engine.begin_document(ParserLimits::default()).unwrap();
    load.feed(
        b"<!doctype html><html><head></head><body>\
          <div class=ad id=ad1>banner</div>\
          <div class=promo><span>Sponsored</span></div>\
          <p id=keep>article</p></body></html>",
    )
    .unwrap();
    let mut doc = load
        .finish()
        .unwrap()
        .into_scripted(TaskLimits::default())
        .unwrap();
    let plan = engine.cosmetic_plan(&url("https://site.test/"));
    let (mut world, _) = content::apply_cosmetics(&mut doc, &plan).unwrap();
    content::reapply(&mut doc, &mut world).unwrap();
    let unknown = content::apply_scriptlets(&mut doc, &plan).unwrap();
    assert!(unknown.is_empty(), "{unknown:?}");
    let val = eval_script(&mut doc, "String(window.adsOn)");
    assert_eq!(val, "false");
    drop(world);

    // Trusted site disables filtering and cosmetic plan.
    dashboard.rules.trust("site.test");
    dashboard.publish(&engine, &lists);
    assert!(engine.cosmetic_plan(&url("https://site.test/")).is_empty());
    assert!(engine.allow_popup(&url("https://site.test/"), &url("https://popup.test/win")));

    // Atomic backup and restore (valid + negative validation).
    let backup_json = dashboard.backup(&lists);
    assert_eq!(
        Dashboard::parse_backup("not json"),
        Err(RestoreError::Format)
    );
    let parsed = Dashboard::parse_backup(&backup_json).unwrap();
    let mut restored_dash = Dashboard::default();
    let mut restored_lists = ListManager::default();
    let skipped = restored_dash.restore(parsed, &mut restored_lists, |id| {
        (id == "user").then_some(ListAuth::User)
    });
    assert!(skipped.is_empty());
    assert_eq!(restored_dash, dashboard);
}

#[test]
fn desktop_acceptance_extension_content_scripts_toolbar_actions_and_popups() {
    let key = SigningKey::from_seed(&[7; 32]).unwrap();
    let manifest = r#"{
        "manifest_version": 2,
        "name": "Toolbar Demo",
        "version": "1.0",
        "rustic": {"api_version": 1, "min_host_version": "0.9"},
        "permissions": ["<all_urls>", "storage"],
        "background": {"scripts": ["bg.js"]},
        "browser_action": {
            "default_title": "Demo Action",
            "default_popup": "popup.html",
            "default_icon": "icon.png"
        },
        "content_scripts": [
            {
                "matches": ["http://site.test/*"],
                "css": ["inject.css"],
                "js": ["start.js"],
                "run_at": "document_start"
            },
            {
                "matches": ["http://site.test/*"],
                "js": ["idle.js"],
                "run_at": "document_idle"
            }
        ]
    }"#;
    let bg = r#"
        rustic.browserAction.setBadgeText({ text: "3", tabId: 1 });
        rustic.browserAction.setBadgeBackgroundColor({ color: [200, 30, 30, 255], tabId: 1 });
        rustic.runtime.onMessage.addListener(function (msg, sender, sendResponse) {
            if (msg && msg.ping) {
                sendResponse({ pong: "from-bg" });
            }
        });
    "#;
    let popup_html = "<!doctype html><html><body><p id=status>Popup Ready</p><script src=\"popup.js\"></script></body></html>";
    let popup_js = r#"
        globalThis.reply = "";
        rustic.runtime.sendMessage({ ping: true }, function (resp) {
            globalThis.reply = resp ? resp.pong : "none";
        });
    "#;
    let start_js = "document.documentElement.setAttribute('data-ext-start', '1'); globalThis.secret = 'isolated';";
    let idle_js = "document.documentElement.setAttribute('data-ext-idle', typeof window.pageOnly);";
    let inject_css = ".ext-banner { display: none; }";

    let pkg_bytes = pack(
        &[
            ("manifest.json", manifest.as_bytes()),
            ("bg.js", bg.as_bytes()),
            ("popup.html", popup_html.as_bytes()),
            ("popup.js", popup_js.as_bytes()),
            ("start.js", start_js.as_bytes()),
            ("idle.js", idle_js.as_bytes()),
            ("inject.css", inject_css.as_bytes()),
            ("icon.png", b"\x89PNG\r\n\x1a\n"),
        ],
        &key,
    )
    .unwrap();

    // 1. ExtensionHost toolbar actions + popup + messaging + content script bundles.
    let mut host = ExtensionHost::new();
    let prompt = host.request_install(&pkg_bytes).unwrap();
    let id = prompt.extension.clone();
    host.approve_install(&id).unwrap();
    host.pump(&mut NoPages);

    let actions = host.toolbar_actions(1);
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].title, "Demo Action");
    assert_eq!(actions[0].badge_text.as_deref(), Some("3"));
    assert_eq!(actions[0].badge_color, Some([200, 30, 30, 255]));
    assert_eq!(actions[0].icon_path.as_deref(), Some("icon.png"));
    assert!(actions[0].enabled && actions[0].visible);

    let page_url = url("http://site.test/");
    let popup = host
        .click_action_or_open_popup(&id, 1, &page_url)
        .unwrap()
        .expect("popup should open");
    assert_eq!(popup.page_path, "popup.html");
    assert!(popup.width_px <= POPUP_MAX_WIDTH_PX);
    assert!(popup.height_px <= POPUP_MAX_HEIGHT_PX);
    assert_eq!(
        host.evaluate_in_popup("globalThis.reply").unwrap(),
        "from-bg"
    );

    // Paint toolbar strip and popup frame via trusted chrome UI.
    #[cfg(feature = "window")]
    {
        let toolbar = ExtensionToolbar {
            actions,
            active_popup: Some(popup),
        };
        assert_eq!(toolbar.hit(4.0, 4.0, 10.0, 10.0), Some(0));
        let bar_html = toolbar.render_toolbar_html(400);
        assert!(bar_html.contains("Demo Action") && bar_html.contains(">3<"));
        let bar_surface = paint_trusted(bar_html, 400, chrome::ROW, 1.0).unwrap();
        assert_eq!(bar_surface.width(), 400);
        let popup_frame_html = toolbar.render_popup_frame_html().unwrap();
        let popup_surface = paint_trusted(popup_frame_html, 360, 420, 1.0).unwrap();
        assert_eq!((popup_surface.width(), popup_surface.height()), (360, 420));
    }

    // Navigating the tab closes the popup.
    host.document_gone(1, 0);
    assert!(host.active_popup_view().is_none());

    // 2. Content scripts run in isolated worlds on a page without leaking globals.
    let bundles = host.content_scripts_for_document(&page_url, 1, true, false);
    assert_eq!(bundles.len(), 2);
    let mut dom_engine = Engine::new(4);
    let mut load = dom_engine.begin_document(ParserLimits::default()).unwrap();
    load.feed(b"<!doctype html><html><head></head><body><p>hi</p></body></html>")
        .unwrap();
    let mut doc = load
        .finish()
        .unwrap()
        .into_scripted(TaskLimits::default())
        .unwrap();
    eval_script(&mut doc, "window.pageOnly = 'secret';");
    let mut worlds = BTreeMap::new();
    assert_eq!(
        apply_content_scripts(&mut doc, &mut worlds, &bundles, RunAt::DocumentStart).unwrap(),
        1
    );
    assert_eq!(
        apply_content_scripts(&mut doc, &mut worlds, &bundles, RunAt::DocumentIdle).unwrap(),
        1
    );
    // Page world cannot see extension isolated-world globals; content world saw undefined for pageOnly.
    assert_eq!(
        eval_script(&mut doc, "typeof globalThis.secret"),
        "undefined"
    );
    assert_eq!(
        eval_script(
            &mut doc,
            "document.documentElement.getAttribute('data-ext-start')"
        ),
        "1"
    );
    assert_eq!(
        eval_script(
            &mut doc,
            "document.documentElement.getAttribute('data-ext-idle')"
        ),
        "undefined"
    );
    drop(worlds);

    // 3. End-to-end CLI `--extension` content script injection in `--single-process`.
    let server = FixtureServer::start([(
        "/",
        Reply::response(
            200,
            &[("Content-Type", "text/html")],
            b"<!doctype html><html><head></head><body><div class=ext-banner>ad</div></body></html>",
        ),
    )])
    .unwrap();
    let dir = std::env::temp_dir().join(format!("rustic-accept-ext-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let pkg_path = dir.join("demo.rpkg");
    std::fs::write(&pkg_path, &pkg_bytes).unwrap();
    let grant = format!("http://site.test={}", server.address());
    let out = Command::new(env!("CARGO_BIN_EXE_rustic"))
        .args([
            "dump-dom",
            "--single-process",
            "--run-scripts",
            "--allow-origin",
            &grant,
            "--extension",
            pkg_path.to_str().unwrap(),
            "http://site.test/",
        ])
        .output()
        .expect("run rustic");
    let _ = std::fs::remove_dir_all(&dir);
    let dom_text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        dom_text.contains("local=\"data-ext-start\" value=\"1\""),
        "{dom_text}"
    );
    assert!(dom_text.contains("data-rustic-extension"), "{dom_text}");
}

#[cfg(feature = "window")]
#[test]
fn desktop_acceptance_native_panels_picker_hit_testing_and_zapper() {
    let html = "<!doctype html><html><head><style>\
        html,body{margin:0;padding:0;}\
        #banner{width:300px;height:80px;background:#f00;}\
        #keep{width:300px;height:80px;background:#0f0;}\
        </style></head><body>\
        <div id=\"banner\" class=\"ad-box sponsored\">Ad</div>\
        <p id=\"keep\">Content</p>\
        </body></html>";

    let dir = std::env::temp_dir().join(format!("rustic-accept-picker-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let html_path = dir.join("index.html");
    std::fs::write(&html_path, html.as_bytes()).unwrap();

    let mut dom_engine = Engine::new(4);
    let loaded =
        loader::load_document(&mut dom_engine, &html_path, LoaderLimits::default()).unwrap();

    let view = View::new(400.0, 300.0, 1.0, 1.0).unwrap();
    let (display_list, _) =
        loader::render_list(&loaded, &html_path, LoaderLimits::default(), view).unwrap();
    let _ = std::fs::remove_dir_all(&dir);

    // Hit-test inside #banner (50, 40).
    let picked = pick_element_at(
        &display_list,
        loaded.parsed().document(),
        "site.test",
        50.0,
        40.0,
    )
    .expect("picker should hit #banner");
    assert!(
        picked
            .candidates
            .iter()
            .any(|c| c == "site.test###banner" || c == "site.test##div#banner"),
        "{:?}",
        picked.candidates
    );
    assert!(
        picked.candidates.iter().any(|c| c == "site.test##.ad-box"),
        "{:?}",
        picked.candidates
    );

    // Apply picked filter into Dashboard and publish to BlockEngine.
    let mut dashboard = Dashboard::default();
    dashboard.settings.logger = true;
    dashboard.settings.advanced_user = true;
    let lists = ListManager::default();
    let engine = BlockEngine::new(psl(), false);
    let added = apply_picked_filter(&picked, &mut dashboard, &lists, &engine)
        .expect("picked filter should apply");
    assert!(dashboard.user_filters.contains(&added));
    let plan = engine.cosmetic_plan(&url("https://site.test/"));
    assert!(plan.css.contains("banner"), "{}", plan.css);

    // Render and paint all 5 native Rustic Block panels via trusted chrome UI.
    let page = url("https://site.test/");
    for panel in [
        BlockerPanel::Popup,
        BlockerPanel::Dashboard,
        BlockerPanel::Logger,
        BlockerPanel::Picker,
        BlockerPanel::Zapper,
    ] {
        let panel_html =
            render_blocker_panel(panel, &dashboard, &lists, &engine, &page, Some(&picked));
        let surface = paint_trusted(panel_html, 400, 300, 1.0).unwrap();
        assert_eq!((surface.width(), surface.height()), (400, 300));
    }

    // Zapper removes #banner from a live ScriptedDocument without persisting to Dashboard.
    let mut scripted = loaded
        .into_document()
        .into_scripted(TaskLimits::default())
        .unwrap();
    let before_filters = dashboard.user_filters.clone();
    let zapped = zap_element_at(&display_list, &mut scripted, "site.test", 50.0, 40.0)
        .expect("zapper should remove #banner");
    assert!(zapped.contains("banner"), "{zapped}");
    assert_eq!(dashboard.user_filters, before_filters);
    let gone = eval_script(&mut scripted, "document.getElementById('banner') === null");
    assert_eq!(gone, "true");
    let kept = eval_script(&mut scripted, "document.getElementById('keep') !== null");
    assert_eq!(kept, "true");

    // Verify PopupModel reflects host state cleanly.
    let popup = PopupModel::new(&engine, &page, true);
    assert_eq!(popup.host, "site.test");
    assert!(popup.filtering);
}
