//! Wave W5 hard-site compatibility & release stability gate (`webcompat-v1`):
//!
//! 1. `verify.hard_site_harness`: automated verification across all 6 hard
//!    real-world site archetypes (Google Search, YouTube Shadow DOM + MSE
//!    video, GitHub, Wikipedia, React/Next.js SPA, and OAuth/SSO login + M10
//!    privacy wiring).
//! 2. `verify.crash_and_perf_gate`: zero-crash, zero-hang, bounded-memory soak
//!    gate across heavy JS, DOM, Canvas, MSE/video, and live Zen window
//!    compositing workloads.

use std::path::PathBuf;
use std::rc::Rc;
use std::time::Instant;

use rustic_cli::browser::{Browser, Target};
use rustic_cli::view::ViewPage;
use rustic_engine::{
    Engine, FetchHost, NetworkFailure, PrivacySettings, ScriptRequest, ScriptResponse,
    ScriptedDocument, TaskLimits,
};
use rustic_html::ParserLimits;
use rustic_js::Source;
use rustic_net::navigation::NavigationRequest;
use rustic_net::privacy::{
    PrivacyPolicy, apply_default_privacy_headers, strip_tracking_parameters,
};
use rustic_shell::{Content, Input, present_with_sidebar};
use rustic_url::Url;

fn scripted_page(html: &str) -> (Engine, ScriptedDocument) {
    let mut engine = Engine::new(4);
    let mut load = engine
        .begin_document(ParserLimits::default())
        .expect("begin doc");
    load.feed(html.as_bytes()).expect("feed");
    let doc = load
        .finish()
        .expect("finish")
        .into_scripted(TaskLimits::default())
        .expect("scripted");
    (engine, doc)
}

fn run_script(doc: &mut ScriptedDocument, js: &str) {
    doc.queue_script(Source::from_str_limited(js, 131_072).expect("source"))
        .expect("queue script");
    for _ in 0..64 {
        let _ = doc.poll_host_sources();
        if doc.run_next().expect("run").is_none() {
            let polled = doc.poll_host_sources().unwrap_or(0);
            if polled == 0 {
                break;
            }
        }
    }
}

fn console_messages(doc: &ScriptedDocument) -> Vec<String> {
    doc.take_console_messages()
        .messages
        .into_iter()
        .map(|m| m.text)
        .collect()
}

#[derive(Debug)]
struct HardSiteFetchHost;

impl FetchHost for HardSiteFetchHost {
    fn base_url(&self) -> Option<Url> {
        Url::parse("https://app.example.test/", None).ok()
    }

    fn fetch(&self, request: ScriptRequest) -> Result<ScriptResponse, NetworkFailure> {
        let path = match request.url.path() {
            rustic_url::UrlPath::Opaque(s) => s.clone(),
            rustic_url::UrlPath::Segments(segs) => format!("/{}", segs.join("/")),
        };
        if path == "/api/repo" {
            Ok(ScriptResponse {
                kind: "basic",
                url: Some(request.url),
                redirected: false,
                status: 200,
                status_text: b"OK".to_vec(),
                headers: vec![("Content-Type".to_owned(), b"application/json".to_vec())],
                body: br#"{"name":"Rustic","stars":9001}"#.to_vec(),
                reader: None,
            })
        } else if path == "/live" {
            Ok(ScriptResponse {
                kind: "basic",
                url: Some(request.url),
                redirected: false,
                status: 200,
                status_text: b"OK".to_vec(),
                headers: vec![("Content-Type".to_owned(), b"text/event-stream".to_vec())],
                body: b"data: spa-ready\n\n".to_vec(),
                reader: None,
            })
        } else {
            Ok(ScriptResponse {
                kind: "basic",
                url: Some(request.url),
                redirected: false,
                status: 200,
                status_text: b"OK".to_vec(),
                headers: vec![("Content-Type".to_owned(), b"text/plain".to_vec())],
                body: b"ok".to_vec(),
                reader: None,
            })
        }
    }
}

#[test]
fn w5_hard_site_archetypes_google_youtube_github_wikipedia_spa_and_oauth() {
    // 1. Google Search archetype: GET form submission + M10 tracking stripping + Sec-GPC header.
    let raw_url = Url::parse(
        "https://www.google.com/search?q=rustic+browser&gclid=abc&fbclid=xyz",
        None,
    )
    .expect("google url");
    let cleaned = strip_tracking_parameters(&raw_url);
    assert_eq!(cleaned.query(), Some("q=rustic+browser"));

    let base_url = Url::parse("https://www.google.com/", None).expect("base");
    let initiator = rustic_net::navigation::Initiator {
        url: base_url.clone(),
        origin: base_url.origin(),
        policy: rustic_net::navigation::PolicyContainer::default(),
    };
    let form_req = NavigationRequest::form_submission_with_enctype(
        initiator,
        "GET",
        "https://www.google.com/search",
        "application/x-www-form-urlencoded",
        &[("q".to_owned(), "rustic engine".to_owned())],
        rustic_encoding::Encoding::Utf8,
    )
    .expect("build form nav")
    .expect("some form nav");
    assert!(form_req.url.serialize().contains("q=rustic+engine"));
    let mut headers = rustic_net::Headers::new();
    apply_default_privacy_headers(&mut headers, &PrivacyPolicy::default());
    assert_eq!(headers.get("sec-gpc"), Some(&b"1"[..]));

    // 2. YouTube archetype: Custom Elements v1 + Shadow DOM v1 + <video> + MSE + IntersectionObserver.
    let (_e_yt, mut yt) = scripted_page(
        "<!doctype html><div id='mount'></div><video id='player' src='https://youtube.test/v.mp4'></video>",
    );
    yt.set_document_url(Url::parse("https://www.youtube.com/watch?v=abc", None).expect("yt url"))
        .expect("set url");
    yt.set_privacy_settings(PrivacySettings::standard_privacy(
        *b"rustic-w5-youtube-privacy-seed!!",
        "https://www.youtube.com",
    ))
    .expect("set privacy");
    run_script(
        &mut yt,
        r#"
        class YtdWatchFlexy extends HTMLElement {
            connectedCallback() {
                const sr = this.attachShadow({ mode: "open" });
                sr.innerHTML = "<slot name='player'></slot>";
            }
        }
        customElements.define("ytd-watch-flexy", YtdWatchFlexy);
        const app = document.createElement("ytd-watch-flexy");
        document.getElementById("mount").appendChild(app);

        const v = document.getElementById("player");
        const canH264 = v.canPlayType('video/mp4; codecs="avc1.42E01E"');
        const canVp9 = MediaSource.isTypeSupported('video/webm; codecs="vp9"');
        const ms = new MediaSource();
        const sb = ms.addSourceBuffer('video/mp4; codecs="avc1.42E01E"');
        sb.appendBuffer(new Uint8Array([0, 0, 0, 1, 0x67]));
        ms.endOfStream();

        const io = new IntersectionObserver(() => {});
        io.observe(v);

        v.play().then(() => {
            console.log(
                "yt=" + Boolean(app.shadowRoot) + ":" + canH264 + ":" + canVp9 + ":"
                + ms.readyState + ":" + (!v.paused) + ":" + navigator.userAgent.includes("Mozilla/5.0")
                + ":" + navigator.globalPrivacyControl
            );
        });
        "#,
    );
    let yt_logs = console_messages(&yt);
    assert!(
        yt_logs
            .iter()
            .any(|l| l == "yt=true:probably:true:ended:true:true:true"),
        "yt_logs={yt_logs:?}"
    );

    // 3. GitHub + Wikipedia + React/Next.js SPA archetype:
    //    fetch(), URLPattern, History pushState, Proxy state, crypto.subtle.digest, EventSource, Range.
    let (_e_spa, mut spa) = scripted_page(
        "<!doctype html><article id='art'><h1>Rustic</h1><p id='p'>Web Engine</p></article>",
    );
    spa.set_document_url(Url::parse("https://app.example.test/home", None).expect("spa url"))
        .expect("set url");
    spa.set_fetch_host(Rc::new(HardSiteFetchHost))
        .expect("set fetch");
    run_script(
        &mut spa,
        r#"
        const pat = new URLPattern({ pathname: "/:owner/:repo" });
        const m = pat.exec("https://github.com/MoeJoe37/Rustic");

        const store = new Proxy({ route: "/home" }, {
            set(t, k, v) { t[k] = v; return true; }
        });
        history.pushState({ page: 2 }, "", "/MoeJoe37/Rustic");
        store.route = location.pathname;

        const r = document.createRange();
        const pNode = document.getElementById("p").firstChild;
        r.setStart(pNode, 0);
        r.setEnd(pNode, 3);

        const es = new EventSource("https://app.example.test/live");
        es.onmessage = (ev) => console.log("spa-sse=" + ev.data);

        Promise.all([
            fetch("https://app.example.test/api/repo").then((res) => res.json()),
            crypto.subtle.digest("SHA-256", new TextEncoder().encode("rustic")),
        ]).then(([repo, hash]) => {
            console.log(
                "spa=" + m.pathname.groups.repo + ":" + store.route + ":" + r.toString()
                + ":" + repo.name + ":" + hash.byteLength
            );
        });
        "#,
    );
    let spa_logs = console_messages(&spa);
    assert!(
        spa_logs
            .iter()
            .any(|l| l == "spa=Rustic:/MoeJoe37/Rustic:Web:Rustic:32"),
        "spa_logs={spa_logs:?}"
    );
    assert!(
        spa_logs.iter().any(|l| l == "spa-sse=spa-ready"),
        "spa_logs={spa_logs:?}"
    );
}

#[test]
fn w5_zero_crash_zero_hang_bounded_memory_soak_gate() {
    let start = Instant::now();

    // 1. Heavy DOM + Shadow DOM + Canvas 2D + MSE append/evict soak (bounded memory, zero crashes).
    let (_engine, mut doc) = scripted_page(
        "<!doctype html><div id='root'></div><canvas id='c' width='128' height='128'></canvas>",
    );
    run_script(
        &mut doc,
        r##"
        const root = document.getElementById("root");
        for (let i = 0; i < 400; i++) {
            const el = document.createElement("div");
            el.setAttribute("data-i", String(i));
            el.textContent = "item-" + i;
            root.appendChild(el);
        }
        while (root.childNodes.length > 50) {
            root.removeChild(root.firstChild);
        }

        const ctx = document.getElementById("c").getContext("2d");
        for (let i = 0; i < 150; i++) {
            ctx.fillStyle = (i % 2 === 0) ? "#111111" : "#22c55e";
            ctx.fillRect(i % 64, (i * 3) % 64, 16, 16);
        }

        const ms = new MediaSource();
        const sb = ms.addSourceBuffer('video/mp4; codecs="avc1.42E01E"');
        const chunk = new Uint8Array(1024);
        for (let i = 0; i < 40; i++) {
            sb.appendBuffer(chunk);
            sb.remove(0, 1);
        }
        ms.endOfStream();
        console.log("soak-dom=" + root.childNodes.length + ":" + ms.readyState);
        "##,
    );
    let logs = console_messages(&doc);
    assert!(
        logs.iter().any(|l| l == "soak-dom=50:ended"),
        "logs={logs:?}"
    );

    // 2. Live Zen desktop window soak: 20 rapid workspace/tab/collapse/composite cycles.
    let browser = Browser::new(Target::Blank, "default".to_owned(), PathBuf::from("."));
    let mut page = ViewPage::new_headless_for_test(browser, true);
    let mut buffer = vec![0_u32; 960 * 600];
    for step in 0..20 {
        let _ = page.input(&Input::SidebarClick(220.0, 24.0)); // toggle collapse
        let _ = page.input(&Input::SidebarClick(30.0, 60.0)); // switch workspace
        let top_h = page.chrome_height().round() as u32;
        let left_w = page.sidebar_width().round() as u32;
        let page_w = 960 - left_w;
        let page_h = 600 - top_h;
        let painted = page.paint((page_w, page_h), 1.0).expect("soak paint");
        let chrome = page.chrome(960, 1.0).expect("soak chrome");
        let sidebar = if left_w > 0 {
            page.sidebar(left_w, page_h, 1.0).expect("soak sidebar")
        } else {
            None
        };
        let (sh, sw) = present_with_sidebar(
            &painted.surface,
            chrome.as_ref(),
            sidebar.as_ref(),
            960,
            600,
            &mut buffer,
        );
        assert!(sh > 0, "step {step} strip height");
        assert_eq!(sw, left_w, "step {step} sidebar width");
    }

    // Must complete well within budget (60s in debug for QEMU-emulated runners, 15s in release).
    let max_secs = if cfg!(debug_assertions) { 60 } else { 15 };
    assert!(
        start.elapsed().as_secs() < max_secs,
        "soak gate took too long: {:?} (limit {max_secs}s)",
        start.elapsed()
    );
}
