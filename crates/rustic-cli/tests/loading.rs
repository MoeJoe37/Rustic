//! The loading pipeline over HTTP (PERF-09, ADR 0118): the preload
//! scanner reading past a parser-blocking script, request priorities on
//! the wire, and the policies a speculative request must still pass.

use std::process::{Command, Output};
use std::time::{Duration, Instant};

use rustic_net::fixture::{FixtureServer, RecordedRequest, Reply};

/// Whether wall-clock bounds are meaningful: not on the emulated targets.
const NATIVE_TIMING: bool = cfg!(any(target_arch = "x86_64", target_arch = "aarch64"));

fn rustic(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rustic"))
        .args(args)
        .output()
        .expect("run rustic")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// A reply that waits `pause` before answering.
fn slow(pause: Duration, kind: &str, body: &[u8]) -> Reply {
    let mut bytes = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )
    .into_bytes();
    bytes.extend_from_slice(body);
    Reply::new().pause(pause).send(bytes)
}

/// A 1x1 PNG.
const PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0xf0,
    0x1f, 0x00, 0x05, 0x00, 0x01, 0xff, 0x89, 0x99, 0x3d, 0x1d, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45,
    0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

fn count(requests: &[RecordedRequest], target: &str) -> usize {
    requests.iter().filter(|r| r.target == target).count()
}

fn priority<'a>(requests: &'a [RecordedRequest], target: &str) -> Option<&'a str> {
    requests
        .iter()
        .find(|r| r.target == target)
        .and_then(|r| r.header("priority"))
}

/// A blocking script, then a stylesheet, scripts and images only the
/// preload scanner sees before the script has run.
const PAGE: &[u8] = b"<!doctype html><html><head>\
<script src=/blocking.js></script>\
<link rel=stylesheet href=/late.css>\
<script src=/later.js async fetchpriority=low></script>\
</head><body><p id=t>text</p>\
<img src=/hero.png fetchpriority=high>\
<picture><source srcset=/wide.png media='(min-width: 5000px)'><img src=/narrow.png></picture>\
</body></html>";

fn pipeline_server(
    pause: Duration,
    page: &'static [u8],
    csp: Option<&'static str>,
) -> FixtureServer {
    let mut headers = vec![("Content-Type", "text/html")];
    if let Some(csp) = csp {
        headers.push(("Content-Security-Policy", csp));
    }
    FixtureServer::start([
        ("/", Reply::response(200, &headers, page)),
        (
            "/blocking.js",
            slow(
                pause,
                "text/javascript",
                b"document.documentElement.setAttribute('data-blocking', 'ran');",
            ),
        ),
        (
            "/later.js",
            slow(
                Duration::ZERO,
                "text/javascript",
                b"document.documentElement.setAttribute('data-later', 'ran');",
            ),
        ),
        (
            "/late.css",
            slow(pause, "text/css", b"#t { margin-left: 3px }"),
        ),
        ("/hero.png", slow(Duration::ZERO, "image/png", PNG)),
        ("/narrow.png", slow(Duration::ZERO, "image/png", PNG)),
        ("/wide.png", slow(Duration::ZERO, "image/png", PNG)),
        ("/ad.png", slow(Duration::ZERO, "image/png", PNG)),
    ])
    .unwrap()
}

fn load(server: &FixtureServer, single: bool, extra: &[&str]) -> (Output, Duration) {
    let grant = format!("http://a.test={}", server.address());
    let mut args = vec!["dump-dom", "--run-scripts", "--loading-stats"];
    if single {
        args.push("--single-process");
    }
    args.extend_from_slice(extra);
    args.extend(["--allow-origin", &grant, "http://a.test/"]);
    let started = Instant::now();
    let output = rustic(&args);
    (output, started.elapsed())
}

#[test]
fn the_preload_scanner_loads_past_a_blocking_script_once_each() {
    let pause = Duration::from_millis(1500);
    for single in [true, false] {
        let server = pipeline_server(pause, PAGE, None);
        let (output, elapsed) = load(&server, single, &[]);
        assert!(output.status.success(), "{}", stderr(&output));
        let dom = stdout(&output);
        assert!(dom.contains("value=\"ran\""), "{dom}");
        assert!(dom.contains("local=\"data-later\" value=\"ran\""), "{dom}");
        let requests = server.requests();
        // Nothing is fetched twice: the parser's requests took the
        // preloads' responses.
        for target in [
            "/",
            "/blocking.js",
            "/late.css",
            "/later.js",
            "/hero.png",
            "/narrow.png",
        ] {
            assert_eq!(count(&requests, target), 1, "single {single}: {target}");
        }
        // `picture` chose the source for the view.
        assert_eq!(count(&requests, "/wide.png"), 0);
        // The stylesheet behind the script loaded while the script did.
        if NATIVE_TIMING {
            assert!(
                elapsed < pause * 2,
                "single {single}: {elapsed:?} for a {pause:?} script and sheet"
            );
        }
        let log = stderr(&output);
        assert!(
            log.contains("rustic: loading \"http://a.test/\": started="),
            "{log}"
        );
        assert!(!log.contains(" used=0 "), "{log}");
    }
}

#[test]
fn without_speculation_the_sheet_waits_for_the_script() {
    if !NATIVE_TIMING {
        return;
    }
    let pause = Duration::from_millis(1500);
    let server = pipeline_server(pause, PAGE, None);
    let (output, elapsed) = load(&server, true, &["--no-speculative-loading"]);
    assert!(output.status.success(), "{}", stderr(&output));
    // The baseline finds the sheet only once the script ran.
    assert!(elapsed >= pause * 2, "{elapsed:?}");
    // And sends no priorities.
    assert!(
        server
            .requests()
            .iter()
            .all(|r| r.header("priority").is_none())
    );
}

#[test]
fn requests_carry_rfc9218_priorities_for_their_role_and_hint() {
    for single in [true, false] {
        let server = pipeline_server(Duration::from_millis(200), PAGE, None);
        let (output, _) = load(&server, single, &[]);
        assert!(output.status.success(), "{}", stderr(&output));
        let requests = server.requests();
        let p = |target| priority(&requests, target);
        assert_eq!(p("/blocking.js"), Some("u=1"), "single {single}");
        assert_eq!(p("/late.css"), Some("u=0"), "single {single}");
        // async (u=3), lowered one step by fetchpriority=low.
        assert_eq!(p("/later.js"), Some("u=4"), "single {single}");
        // An early image (u=3, incremental), raised by fetchpriority=high.
        assert_eq!(p("/hero.png"), Some("u=2, i"), "single {single}");
        assert_eq!(p("/narrow.png"), Some("u=3, i"), "single {single}");
    }
}

#[test]
fn csp_blocked_preloads_are_never_sent() {
    for single in [true, false] {
        let server = pipeline_server(
            Duration::from_millis(300),
            PAGE,
            Some("img-src 'none'; style-src 'self'; script-src 'self'"),
        );
        let (output, _) = load(&server, single, &[]);
        assert!(output.status.success(), "{}", stderr(&output));
        let requests = server.requests();
        assert_eq!(count(&requests, "/hero.png"), 0, "single {single}");
        assert_eq!(count(&requests, "/narrow.png"), 0, "single {single}");
        assert_eq!(count(&requests, "/late.css"), 1, "single {single}");
        let log = stderr(&output);
        // The violation is reported once, for the page's own request,
        // not for the speculative one.
        assert!(log.contains("rustic: CSP"), "{log}");
    }
}

#[test]
fn content_filtered_preloads_are_never_sent() {
    let page: &'static [u8] = b"<!doctype html><script src=/blocking.js></script>\
        <img src=/ad.png><img src=/hero.png>";
    let dir = std::env::temp_dir().join(format!("rustic-loading-filter-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let list = dir.join("list.txt");
    std::fs::write(&list, "! Title: test\n||a.test/ad.png^\n").unwrap();
    for single in [true, false] {
        let server = pipeline_server(Duration::from_millis(300), page, None);
        let (output, _) = load(&server, single, &["--filter-list", list.to_str().unwrap()]);
        assert!(output.status.success(), "{}", stderr(&output));
        let requests = server.requests();
        assert_eq!(count(&requests, "/ad.png"), 0, "single {single}");
        assert_eq!(count(&requests, "/hero.png"), 1, "single {single}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_nonce_mismatch_is_checked_again_when_the_preload_is_used() {
    // The scanner preloads with the nonce it saw; the parser's request
    // for the same URL without one must still be refused by CSP.
    let page: &'static [u8] = b"<!doctype html><script nonce=ok src=/blocking.js></script>\
        <script src=/blocking.js></script>";
    for single in [true, false] {
        let server = FixtureServer::start([
            (
                "/",
                Reply::response(
                    200,
                    &[
                        ("Content-Type", "text/html"),
                        ("Content-Security-Policy", "script-src 'nonce-ok'"),
                    ],
                    page,
                ),
            ),
            (
                "/blocking.js",
                slow(
                    Duration::from_millis(100),
                    "text/javascript",
                    b"document.documentElement.setAttribute('data-runs', \
                      (document.documentElement.getAttribute('data-runs') || '') + 'x');",
                ),
            ),
        ])
        .unwrap();
        let (output, _) = load(&server, single, &[]);
        assert!(output.status.success(), "{}", stderr(&output));
        let dom = stdout(&output);
        assert!(
            dom.contains("local=\"data-runs\" value=\"x\""),
            "single {single}: {dom}"
        );
    }
}
