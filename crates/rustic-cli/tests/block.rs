//! Rustic Block on the command line (ADR 0102): `--filter-list` puts the
//! blocker in front of every fetch and applies the cosmetic plan to the
//! page, in a renderer process and in one process.

use std::process::{Command, Output};

use rustic_net::fixture::{FixtureServer, Reply};

fn rustic(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rustic"))
        .args(args)
        .output()
        .expect("run rustic")
}

const PAGE: &str = "<!doctype html><html><head>\
<script src=http://ads.test/ad.js></script>\
<script src=/app.js></script>\
</head><body><div class=ad id=banner>ad</div><p id=keep>text</p>\
<div class=promo><span>Sponsored</span></div>\
<script>setTimeout(() => document.body.setAttribute('data-ads', String(window.adsEnabled)), 10)</script>\
</body></html>";

fn server() -> FixtureServer {
    let js =
        |body: &str| Reply::response(200, &[("Content-Type", "text/javascript")], body.as_bytes());
    FixtureServer::start([
        (
            "/",
            Reply::response(200, &[("Content-Type", "text/html")], PAGE.as_bytes()),
        ),
        (
            "/ad.js",
            js("document.documentElement.setAttribute('data-ad', 'ran')"),
        ),
        (
            "/app.js",
            js("document.documentElement.setAttribute('data-app', 'ran')"),
        ),
    ])
    .unwrap()
}

const LIST: &str = "! Title: test list
||ads.test^$script
site.test##.ad
site.test##.promo:has-text(Sponsored)
site.test##+js(set-constant, adsEnabled, false)
";

fn run(extra: &[&str]) -> String {
    let server = server();
    let dir = std::env::temp_dir().join(format!(
        "rustic-block-cli-{}-{}",
        std::process::id(),
        extra.len()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let list = dir.join("list.txt");
    std::fs::write(&list, LIST).unwrap();
    let address = server.address();
    let site = format!("http://site.test={address}");
    let ads = format!("http://ads.test={address}");
    let mut args = vec![
        "dump-dom",
        "--run-scripts",
        "--allow-origin",
        &site,
        "--allow-origin",
        &ads,
        "--filter-list",
        list.to_str().unwrap(),
    ];
    args.extend_from_slice(extra);
    args.push("http://site.test/");
    let output = rustic(&args);
    let _ = std::fs::remove_dir_all(&dir);
    let dom = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    // The ad script was never requested; the site's own script ran.
    assert!(!server.requests().iter().any(|r| r.target == "/ad.js"));
    assert!(dom.contains("local=\"data-app\" value=\"ran\""), "{dom}");
    assert!(!dom.contains("local=\"data-ad\""), "{dom}");
    dom
}

fn assert_cosmetics(dom: &str) {
    // A hiding rule's style sheet went in, the procedural selector hid
    // the sponsored block, and the scriptlet defined the constant before
    // the page's timer read it.
    assert!(dom.contains("data-rustic-block"), "{dom}");
    assert!(dom.contains(".ad"), "{dom}");
    assert!(dom.contains("local=\"data-ads\" value=\"false\""), "{dom}");
}

#[test]
fn filter_lists_block_requests_and_hide_elements_in_a_renderer() {
    assert_cosmetics(&run(&[]));
}

#[test]
fn filter_lists_block_requests_and_hide_elements_in_one_process() {
    assert_cosmetics(&run(&["--single-process"]));
}

#[test]
fn bad_filter_options_fail_before_anything_is_sent() {
    let output = rustic(&[
        "dump-dom",
        "--filter-list",
        "/nonexistent/list.txt",
        "x.html",
    ]);
    assert_eq!(output.status.code(), Some(2));
    let output = rustic(&["dump-dom", "--filter-list"]);
    assert_eq!(output.status.code(), Some(2));
}

/// A signed package whose background page cancels `/app.js`.
fn extension_package(dir: &std::path::Path) -> std::path::PathBuf {
    use rustic_extensions::package::pack;
    use rustic_net::crypto::SigningKey;
    let manifest = r#"{"manifest_version": 2, "name": "Canceller", "version": "1.0",
        "rustic": {"api_version": 1, "min_host_version": "0.9"},
        "permissions": ["webRequest", "webRequestBlocking", "<all_urls>"],
        "background": {"scripts": ["background.js"]}}"#;
    let background = "rustic.webRequest.onBeforeRequest.addListener(function (details) {
        return { cancel: details.url.indexOf('/app.js') >= 0 };
    }, { urls: ['<all_urls>'] }, ['blocking']);";
    let key = SigningKey::from_seed(&[3; 32]).unwrap();
    let bytes = pack(
        &[
            ("manifest.json", manifest.as_bytes()),
            ("background.js", background.as_bytes()),
        ],
        &key,
    )
    .unwrap();
    let path = dir.join("canceller.rpkg");
    std::fs::write(&path, bytes).unwrap();
    path
}

#[test]
fn installed_extensions_and_filter_lists_both_decide_requests() {
    let server = server();
    let dir = std::env::temp_dir().join(format!("rustic-block-ext-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let list = dir.join("list.txt");
    std::fs::write(&list, LIST).unwrap();
    let package = extension_package(&dir);
    let address = server.address();
    let site = format!("http://site.test={address}");
    let ads = format!("http://ads.test={address}");
    let output = rustic(&[
        "dump-dom",
        "--run-scripts",
        "--allow-origin",
        &site,
        "--allow-origin",
        &ads,
        "--filter-list",
        list.to_str().unwrap(),
        "--extension",
        package.to_str().unwrap(),
        "http://site.test/",
    ]);
    let _ = std::fs::remove_dir_all(&dir);
    let log = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(output.status.success(), "{log}");
    assert!(log.contains("Canceller"), "{log}");
    let dom = String::from_utf8_lossy(&output.stdout).into_owned();
    // The filter list blocked the ad script, the extension the site's.
    let requests = server.requests();
    assert!(!requests.iter().any(|r| r.target == "/ad.js"));
    assert!(!requests.iter().any(|r| r.target == "/app.js"));
    assert!(!dom.contains("local=\"data-app\""), "{dom}");
    assert!(dom.contains("data-rustic-block"), "{dom}");
}

#[test]
fn a_bad_extension_package_fails_before_anything_is_sent() {
    let dir = std::env::temp_dir().join(format!("rustic-block-badext-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("bad.rpkg");
    std::fs::write(&path, b"not a package").unwrap();
    let output = rustic(&["dump-dom", "--extension", path.to_str().unwrap(), "x.html"]);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("--extension"));
}
