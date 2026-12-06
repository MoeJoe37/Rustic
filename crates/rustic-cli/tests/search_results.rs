//! Integration tests for `web.search` step 2:
//! Searching from the address field resolves to DuckDuckGo, Google, and Bing
//! search URLs, and realistic DuckDuckGo, Google, and Bing SERP pages load,
//! lay out, paint, hit-test, and present in Rustic's rendering and browser
//! window pipelines with non-blank pixels and zero renderer failures.

use std::collections::HashSet;
use std::path::Path;
use std::process::{Command, Output};

use rustic_base::CancellationToken;
use rustic_cli::loader::{
    LoaderLimits, default_view, hit_test, load_network_document_with_policy, render_list,
};
use rustic_cli::network::DefaultWebAccessPolicy;
use rustic_codecs::{PngLimits, decode_png};
use rustic_engine::Engine;
use rustic_harness::omnibox::{Interpretation, engine as search_engine, interpret};
use rustic_net::fixture::{FixtureServer, Reply};
use rustic_url::Url;

const SEARCH_QUERY: &str = "rust browser engine";

fn render_surface(
    doc: &rustic_cli::loader::LoadedDocument,
    path: &Path,
    limits: LoaderLimits,
    view: rustic_layout::View,
) -> Result<rustic_raster::Surface, rustic_cli::loader::LoadError> {
    render_list(doc, path, limits, view).map(|(_, surface)| surface)
}

fn rustic(args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_rustic"));
    command.args(args);
    command.output().expect("run rustic")
}

fn has_window_system() -> bool {
    if cfg!(any(windows, target_os = "macos")) {
        return true;
    }
    ["WAYLAND_DISPLAY", "DISPLAY"]
        .iter()
        .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
}

fn count_distinct_rgb(rgba: &[u8]) -> usize {
    let mut colors = HashSet::new();
    // Sample every 17th pixel for fast, deterministic multi-color verification.
    for chunk in rgba.chunks_exact(4).step_by(17) {
        colors.insert([chunk[0], chunk[1], chunk[2]]);
        if colors.len() >= 16 {
            break;
        }
    }
    colors.len()
}

fn assert_non_blank_surface(surface: &rustic_raster::Surface, label: &str) {
    assert!(surface.width() > 0 && surface.height() > 0, "{label}");
    let distinct = count_distinct_rgb(surface.premultiplied());
    assert!(
        distinct >= 4,
        "{label}: expected multi-colored rendered SERP, found only {distinct} distinct colors"
    );
}

fn assert_non_blank_png(path: &Path, label: &str) {
    let bytes = std::fs::read(path).expect("read rendered png");
    let image = decode_png(&bytes, PngLimits::default(), &CancellationToken::default())
        .expect("decode rendered png");
    assert!(image.width > 0 && image.height > 0, "{label}");
    let distinct = count_distinct_rgb(&image.pixels);
    assert!(
        distinct >= 4,
        "{label}: expected multi-colored rendered PNG, found only {distinct} distinct colors"
    );
}

fn policy_for(server: &FixtureServer, origin: &str) -> DefaultWebAccessPolicy {
    DefaultWebAccessPolicy::from_cli_grants(
        vec![(Url::parse(origin, None).unwrap(), Some(server.address()))],
        false,
        false,
        false,
    )
    .with_in_process_transport(true)
}

/// Realistic DuckDuckGo SERP (dark theme, flex header + search form, nav tabs,
/// CSS grid main + knowledge sidebar, inline SVGs, gradient hero badge, cards).
fn duckduckgo_serp_html() -> &'static str {
    r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>rust browser engine at DuckDuckGo</title>
<link rel="stylesheet" href="/static/ddg.css">
</head>
<body class="ddg-dark">
  <header class="ddg-header">
    <div class="ddg-top">
      <a class="ddg-logo" href="https://duckduckgo.com/">
        <svg width="28" height="28" viewBox="0 0 28 28" aria-label="DuckDuckGo">
          <circle cx="14" cy="14" r="13" fill="#de5833"/>
          <circle cx="14" cy="14" r="6" fill="#ffffff"/>
        </svg>
        <span>DuckDuckGo</span>
      </a>
      <form class="search-form" action="/" method="get">
        <input type="search" name="q" value="rust browser engine" aria-label="Search">
        <button type="submit" aria-label="Search submit">
          <svg width="16" height="16" viewBox="0 0 16 16">
            <circle cx="7" cy="7" r="5" fill="none" stroke="#ffffff" stroke-width="2"/>
            <line x1="11" y1="11" x2="15" y2="15" stroke="#ffffff" stroke-width="2"/>
          </svg>
        </button>
      </form>
    </div>
    <nav class="ddg-nav" aria-label="Search categories">
      <a class="tab active" href="/?q=rust+browser+engine&amp;ia=web">All</a>
      <a class="tab" href="/?q=rust+browser+engine&amp;ia=images">Images</a>
      <a class="tab" href="/?q=rust+browser+engine&amp;ia=videos">Videos</a>
      <a class="tab" href="/?q=rust+browser+engine&amp;ia=news">News</a>
      <a class="tab" href="/?q=rust+browser+engine&amp;ia=maps">Maps</a>
    </nav>
  </header>
  <main class="serp-grid">
    <section class="results-col">
      <article class="result-card">
        <div class="cite-row">
          <svg width="14" height="14" viewBox="0 0 14 14"><rect width="14" height="14" rx="3" fill="#de5833"/></svg>
          <cite>https://rustic.example/engine</cite>
        </div>
        <h2><a id="result-1" class="result-link" href="https://rustic.example/engine">Rustic — Original Browser Engine in Safe Rust</a></h2>
        <p class="snippet">An original web browser engine built from scratch in safe Rust with HTML5 parsing, CSS layout, paint, rasterization, and sandboxed isolation.</p>
      </article>
      <article class="result-card">
        <div class="cite-row">
          <svg width="14" height="14" viewBox="0 0 14 14"><circle cx="7" cy="7" r="7" fill="#5b9bd5"/></svg>
          <cite>https://servo.example/docs</cite>
        </div>
        <h2><a id="result-2" class="result-link" href="https://servo.example/docs">Parallel Layout and Web Standards Architecture</a></h2>
        <p class="snippet">Exploring CSS grid, flexbox, shaping, and incremental display-list rasterization for modern web documents.</p>
      </article>
    </section>
    <aside class="knowledge-panel">
      <div class="kp-banner">
        <h3>Browser Engine</h3>
        <span class="kp-subtitle">Software architecture</span>
      </div>
      <p class="kp-body">A browser engine transforms HTML documents, CSS stylesheets, web fonts, and scripts into interactive visual representations.</p>
      <dl class="kp-facts">
        <dt>Core stages</dt><dd>Parse, Style, Layout, Paint, Composite</dd>
        <dt>Languages</dt><dd>Rust, C++</dd>
      </dl>
    </aside>
  </main>
</body>
</html>"##
}

fn duckduckgo_serp_css() -> &'static str {
    r##"
:root {
  --bg: #1c1c1c;
  --surface: #282828;
  --border: #3a3a3a;
  --fg: #eeeeee;
  --muted: #a6a6a6;
  --link: #7ab3ff;
  --accent: #de5833;
}
* { box-sizing: border-box; margin: 0; padding: 0; }
body.ddg-dark { background: var(--bg); color: var(--fg); font: 14px/1.5 sans-serif; }
.ddg-header {
  background: linear-gradient(180deg, #252525 0%, #1c1c1c 100%);
  border-bottom: 1px solid var(--border);
  padding: 14px 24px 0 24px;
}
.ddg-top { display: flex; align-items: center; gap: 16px; margin-bottom: 12px; }
.ddg-logo { display: flex; align-items: center; gap: 8px; color: var(--fg); text-decoration: none; font-weight: bold; }
.search-form { display: flex; flex: 1; max-width: 640px; background: var(--surface); border: 1px solid var(--border); border-radius: 8px; overflow: hidden; }
.search-form input { flex: 1; padding: 10px 14px; background: transparent; border: none; color: var(--fg); font-size: 15px; }
.search-form button { padding: 8px 16px; background: var(--accent); border: none; color: #fff; }
.ddg-nav { display: flex; gap: 20px; }
.ddg-nav .tab { color: var(--muted); text-decoration: none; padding: 8px 2px; border-bottom: 2px solid transparent; }
.ddg-nav .tab.active { color: var(--fg); border-bottom-color: var(--accent); font-weight: bold; }
.serp-grid { display: grid; grid-template-columns: 640px 320px; gap: 28px; padding: 20px 24px; }
.result-card { background: var(--surface); border: 1px solid var(--border); border-radius: 10px; padding: 16px; margin-bottom: 14px; box-shadow: 0 2px 6px rgba(0,0,0,0.35); }
.cite-row { display: flex; align-items: center; gap: 8px; margin-bottom: 6px; color: var(--muted); font-size: 12px; }
.result-link { display: inline-block; color: var(--link); font-size: 18px; line-height: 1.3; text-decoration: none; padding: 2px 0; }
.snippet { color: #d0d0d0; margin-top: 6px; }
.knowledge-panel { background: var(--surface); border: 1px solid var(--border); border-radius: 12px; overflow: hidden; align-self: start; }
.kp-banner { background-image: linear-gradient(135deg, #de5833, #8f2d14); padding: 16px; color: #fff; }
.kp-body { padding: 14px 16px; color: #d8d8d8; }
.kp-facts { padding: 0 16px 16px 16px; }
.kp-facts dt { color: var(--muted); font-size: 12px; margin-top: 8px; }
.kp-facts dd { color: var(--fg); }
"##
}

/// Realistic Google SERP (light theme, search pill bar, category strip,
/// grid results + sitelinks + knowledge graph card, gradient badge, inline SVG).
fn google_serp_html() -> &'static str {
    r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>rust browser engine - Google Search</title>
<link rel="stylesheet" href="/static/google.css">
</head>
<body class="g-light">
  <header class="g-header">
    <div class="g-bar">
      <div class="g-wordmark">
        <span class="g-b">G</span><span class="g-r">o</span><span class="g-y">o</span><span class="g-b">g</span><span class="g-g">l</span><span class="g-r">e</span>
      </div>
      <form class="g-search" action="/search" method="get">
        <input type="search" name="q" value="rust browser engine" aria-label="Search">
        <button type="submit" aria-label="Google Search">
          <svg width="18" height="18" viewBox="0 0 18 18">
            <circle cx="8" cy="8" r="5" fill="none" stroke="#4285f4" stroke-width="2"/>
            <line x1="12" y1="12" x2="16" y2="16" stroke="#4285f4" stroke-width="2"/>
          </svg>
        </button>
      </form>
    </div>
    <nav class="g-tabs" aria-label="Search modes">
      <a class="g-tab active" href="/search?q=rust+browser+engine">All</a>
      <a class="g-tab" href="/search?q=rust+browser+engine&amp;tbm=isch">Images</a>
      <a class="g-tab" href="/search?q=rust+browser+engine&amp;tbm=vid">Videos</a>
      <a class="g-tab" href="/search?q=rust+browser+engine&amp;tbm=nws">News</a>
      <a class="g-tab" href="/search?q=rust+browser+engine&amp;tbm=shop">Shopping</a>
    </nav>
  </header>
  <main class="g-main">
    <section class="g-results">
      <div class="g-stats">About 1,420,000 results (0.28 seconds)</div>
      <article class="g-card">
        <div class="g-site">
          <svg width="16" height="16" viewBox="0 0 16 16"><circle cx="8" cy="8" r="8" fill="#1a73e8"/></svg>
          <div>
            <div class="g-site-name">Rustic Project</div>
            <cite>https://rustic.example &rsaquo; engine</cite>
          </div>
        </div>
        <h3><a id="result-1" class="g-title" href="https://rustic.example/engine">Rustic Browser Engine Documentation</a></h3>
        <p class="g-desc">Safe Rust HTML5 parser, CSS Cascade &amp; Grid/Flexbox layout engine, OpenType text shaping, and multi-process renderer isolation.</p>
        <div class="g-sitelinks">
          <a href="https://rustic.example/roadmap">Roadmap</a>
          <a href="https://rustic.example/architecture">Architecture</a>
          <a href="https://rustic.example/security">Security Model</a>
        </div>
      </article>
      <article class="g-card">
        <div class="g-site">
          <svg width="16" height="16" viewBox="0 0 16 16"><rect width="16" height="16" rx="4" fill="#34a853"/></svg>
          <div>
            <div class="g-site-name">Web Platform Tests</div>
            <cite>https://wpt.example &rsaquo; css</cite>
          </div>
        </div>
        <h3><a id="result-2" class="g-title" href="https://wpt.example/css">CSS Layout and Web Font Interoperability</a></h3>
        <p class="g-desc">Conformance suites covering CSS Fonts 4, CORS font loading, flexbox, grid, and display list painting.</p>
      </article>
    </section>
    <aside class="g-kp">
      <div class="g-kp-head">
        <h2>Rust (programming language)</h2>
        <p>Systems programming language</p>
      </div>
      <p class="g-kp-text">Rust emphasizes memory safety, zero-cost abstractions, and fearless concurrency — well suited to building secure browser engines.</p>
    </aside>
  </main>
</body>
</html>"##
}

fn google_serp_css() -> &'static str {
    r##"
:root {
  --bg: #ffffff;
  --fg: #202124;
  --muted: #5f6368;
  --link: #1a0dab;
  --border: #dadce0;
}
* { box-sizing: border-box; margin: 0; padding: 0; }
body.g-light { background: var(--bg); color: var(--fg); font: 14px/1.5 sans-serif; }
.g-header { border-bottom: 1px solid var(--border); padding: 18px 28px 0 28px; background: #fff; }
.g-bar { display: flex; align-items: center; gap: 24px; margin-bottom: 14px; }
.g-wordmark { font-size: 24px; font-weight: bold; }
.g-b { color: #4285f4; } .g-r { color: #ea4335; } .g-y { color: #fbbc05; } .g-g { color: #34a853; }
.g-search { display: flex; flex: 1; max-width: 650px; border: 1px solid var(--border); border-radius: 24px; padding: 4px 12px; box-shadow: 0 2px 5px rgba(32,33,36,0.12); }
.g-search input { flex: 1; border: none; padding: 8px 10px; font-size: 15px; color: var(--fg); background: transparent; }
.g-search button { border: none; background: transparent; padding: 6px 10px; }
.g-tabs { display: flex; gap: 22px; padding-left: 112px; }
.g-tab { color: var(--muted); text-decoration: none; padding: 8px 4px; border-bottom: 3px solid transparent; }
.g-tab.active { color: #1a73e8; border-bottom-color: #1a73e8; font-weight: bold; }
.g-main { display: grid; grid-template-columns: 640px 330px; gap: 36px; padding: 18px 28px 28px 140px; }
.g-stats { color: var(--muted); font-size: 13px; margin-bottom: 16px; }
.g-card { margin-bottom: 22px; padding-bottom: 14px; border-bottom: 1px solid #f1f3f4; }
.g-site { display: flex; align-items: center; gap: 10px; margin-bottom: 6px; }
.g-site-name { font-size: 13px; color: var(--fg); }
.g-site cite { font-style: normal; font-size: 12px; color: var(--muted); }
.g-title { display: inline-block; color: var(--link); font-size: 19px; line-height: 1.3; text-decoration: none; }
.g-desc { color: #4d5156; margin-top: 4px; }
.g-sitelinks { display: flex; gap: 14px; margin-top: 8px; }
.g-sitelinks a { color: var(--link); text-decoration: none; font-size: 13px; }
.g-kp { border: 1px solid var(--border); border-radius: 12px; overflow: hidden; align-self: start; background: #fff; }
.g-kp-head { background-image: linear-gradient(120deg, #e8f0fe, #d2e3fc); padding: 16px; border-bottom: 1px solid var(--border); }
.g-kp-head h2 { font-size: 18px; color: var(--fg); }
.g-kp-head p { font-size: 12px; color: var(--muted); }
.g-kp-text { padding: 14px 16px; color: #3c4043; }
"##
}

/// Realistic Bing SERP (light theme with teal gradient hero bar, flex tabs,
/// CSS grid 2-column layout, inline SVG brand & icons, result cards & sidebar).
fn bing_serp_html() -> &'static str {
    r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>rust browser engine - Search</title>
<link rel="stylesheet" href="/static/bing.css">
</head>
<body class="b-light">
  <header class="b-header">
    <div class="b-top">
      <div class="b-brand">
        <svg width="22" height="22" viewBox="0 0 22 22" aria-label="Bing">
          <polygon points="4,2 9,4 9,15 16,11 12,9 14,6 19,9 19,14 9,20 4,17" fill="#008373"/>
        </svg>
        <span>Bing</span>
      </div>
      <form class="b-form" action="/search" method="get">
        <input type="search" name="q" value="rust browser engine" aria-label="Enter search term">
        <button type="submit">Search</button>
      </form>
    </div>
    <nav class="b-scopes" aria-label="Bing scopes">
      <a class="b-scope active" href="/search?q=rust+browser+engine">ALL</a>
      <a class="b-scope" href="/images/search?q=rust+browser+engine">IMAGES</a>
      <a class="b-scope" href="/videos/search?q=rust+browser+engine">VIDEOS</a>
      <a class="b-scope" href="/news/search?q=rust+browser+engine">NEWS</a>
      <a class="b-scope" href="/maps?q=rust+browser+engine">MAPS</a>
    </nav>
  </header>
  <main class="b-layout">
    <section class="b-algo-list">
      <article class="b-algo">
        <div class="b-attribution">
          <svg width="14" height="14" viewBox="0 0 14 14"><circle cx="7" cy="7" r="7" fill="#0078d4"/></svg>
          <cite>https://rustic.example/engine</cite>
        </div>
        <h2><a id="result-1" class="b-link" href="https://rustic.example/engine">Rustic Web Engine: Fast, Memory-Safe Rendering</a></h2>
        <p class="b-caption">Built in Rust with standards-compliant HTML, CSS Grid/Flexbox, WOFF2 web fonts, and strict process sandboxing.</p>
      </article>
      <article class="b-algo">
        <div class="b-attribution">
          <svg width="14" height="14" viewBox="0 0 14 14"><rect width="14" height="14" rx="2" fill="#008373"/></svg>
          <cite>https://docs.example/browser-internals</cite>
        </div>
        <h2><a id="result-2" class="b-link" href="https://docs.example/browser-internals">How Modern Browser Engines Paint Pages</a></h2>
        <p class="b-caption">Step-by-step guide to DOM construction, style cascade, fragment layout, display lists, and compositing.</p>
      </article>
    </section>
    <aside class="b-entity">
      <div class="b-entity-hero">
        <h3>Web Browser Engine</h3>
        <span>Computing Topic</span>
      </div>
      <div class="b-entity-content">
        <p>Core software component of every web browser responsible for parsing markup, applying CSS, executing scripts, and painting pixels.</p>
      </div>
    </aside>
  </main>
</body>
</html>"##
}

fn bing_serp_css() -> &'static str {
    r##"
:root {
  --bg: #f5f5f5;
  --card: #ffffff;
  --fg: #111111;
  --muted: #666666;
  --link: #001ba0;
  --teal: #008373;
}
* { box-sizing: border-box; margin: 0; padding: 0; }
body.b-light { background: var(--bg); color: var(--fg); font: 14px/1.5 sans-serif; }
.b-header { background: #ffffff; border-bottom: 1px solid #e1e1e1; padding: 16px 28px 0 28px; }
.b-top { display: flex; align-items: center; gap: 20px; margin-bottom: 12px; }
.b-brand { display: flex; align-items: center; gap: 8px; font-weight: bold; font-size: 18px; color: #333; }
.b-form { display: flex; flex: 1; max-width: 620px; border: 1px solid #d1d1d1; border-radius: 24px; overflow: hidden; background: #fff; box-shadow: 0 2px 4px rgba(0,0,0,0.08); }
.b-form input { flex: 1; border: none; padding: 10px 16px; font-size: 15px; }
.b-form button { border: none; background: linear-gradient(90deg, #008373, #0078d4); color: #fff; padding: 0 18px; font-weight: bold; }
.b-scopes { display: flex; gap: 20px; padding-left: 88px; }
.b-scope { color: var(--muted); text-decoration: none; font-size: 12px; padding: 8px 0; border-bottom: 3px solid transparent; }
.b-scope.active { color: var(--teal); border-bottom-color: var(--teal); font-weight: bold; }
.b-layout { display: grid; grid-template-columns: 640px 320px; gap: 28px; padding: 20px 28px 28px 116px; }
.b-algo { background: var(--card); border: 1px solid #e5e5e5; border-radius: 8px; padding: 16px; margin-bottom: 14px; }
.b-attribution { display: flex; align-items: center; gap: 8px; margin-bottom: 6px; font-size: 12px; color: #006621; }
.b-attribution cite { font-style: normal; }
.b-link { display: inline-block; color: var(--link); font-size: 18px; text-decoration: none; }
.b-caption { color: #444; margin-top: 6px; }
.b-entity { background: var(--card); border: 1px solid #e5e5e5; border-radius: 10px; overflow: hidden; align-self: start; }
.b-entity-hero { background-image: linear-gradient(135deg, #008373, #005a9e); color: #fff; padding: 16px; }
.b-entity-content { padding: 14px 16px; color: #333; }
"##
}

#[test]
fn omnibox_resolves_queries_for_duckduckgo_google_and_bing() {
    let cases = [
        (
            "duckduckgo",
            "DuckDuckGo",
            "https://duckduckgo.com/?q=rust+browser+engine",
            "duckduckgo.com",
        ),
        (
            "google",
            "Google",
            "https://www.google.com/search?q=rust+browser+engine",
            "www.google.com",
        ),
        (
            "bing",
            "Bing",
            "https://www.bing.com/search?q=rust+browser+engine",
            "www.bing.com",
        ),
    ];

    for (key, expected_name, expected_url, expected_host) in cases {
        let eng = search_engine(key);
        assert_eq!(eng.key, key);
        assert_eq!(eng.name, expected_name);

        let result = interpret(SEARCH_QUERY, eng);
        assert_eq!(
            result,
            Interpretation::Search {
                query: SEARCH_QUERY.to_owned(),
                url: expected_url.to_owned(),
            }
        );

        let parsed = Url::parse(expected_url, None).expect("search URL must parse");
        assert_eq!(parsed.scheme(), "https");
        assert_eq!(
            parsed.host().map(rustic_url::Host::serialize).as_deref(),
            Some(expected_host)
        );
        assert_eq!(parsed.query(), Some("q=rust+browser+engine"));

        // Forced search with leading `?` also routes to the chosen engine.
        let forced = interpret("?example.com", eng);
        match forced {
            Interpretation::Search { query, url } => {
                assert_eq!(query, "example.com");
                assert!(url.contains(expected_host), "{url}");
                assert!(url.ends_with("q=example.com"), "{url}");
            }
            other => panic!("expected forced search for {key}, got {other:?}"),
        }
    }
}

#[test]
fn duckduckgo_google_and_bing_serps_render_and_hit_test_cleanly() {
    struct EngineFixture {
        key: &'static str,
        http_origin: &'static str,
        css_path: &'static str,
        html: &'static str,
        css: &'static str,
        link_probe: (f64, f64),
        sidebar_probe: (f64, f64),
    }

    let fixtures = [
        EngineFixture {
            key: "duckduckgo",
            http_origin: "http://duckduckgo.com",
            css_path: "/static/ddg.css",
            html: duckduckgo_serp_html(),
            css: duckduckgo_serp_css(),
            link_probe: (120.0, 155.0),
            sidebar_probe: (740.0, 160.0),
        },
        EngineFixture {
            key: "google",
            http_origin: "http://www.google.com",
            css_path: "/static/google.css",
            html: google_serp_html(),
            css: google_serp_css(),
            link_probe: (240.0, 190.0),
            sidebar_probe: (860.0, 180.0),
        },
        EngineFixture {
            key: "bing",
            http_origin: "http://www.bing.com",
            css_path: "/static/bing.css",
            html: bing_serp_html(),
            css: bing_serp_css(),
            link_probe: (200.0, 165.0),
            sidebar_probe: (820.0, 165.0),
        },
    ];

    for fixture in &fixtures {
        // Resolve the search URL via omnibox::interpret and derive its exact path+query.
        let eng = search_engine(fixture.key);
        let Interpretation::Search { url, .. } = interpret(SEARCH_QUERY, eng) else {
            panic!("expected search interpretation for {}", fixture.key);
        };
        let parsed = Url::parse(&url, None).unwrap();
        let target_path = format!(
            "{}?{}",
            parsed.pathname(),
            parsed.query().unwrap_or_default()
        );
        let http_url = format!("{}{}", fixture.http_origin, target_path);

        let server = FixtureServer::start([
            (
                target_path.as_str(),
                Reply::response(
                    200,
                    &[("Content-Type", "text/html")],
                    fixture.html.as_bytes(),
                ),
            ),
            (
                fixture.css_path,
                Reply::response(200, &[("Content-Type", "text/css")], fixture.css.as_bytes()),
            ),
        ])
        .unwrap();

        let policy = policy_for(&server, fixture.http_origin);
        let mut engine = Engine::new(1);
        let doc = load_network_document_with_policy(
            &mut engine,
            &http_url,
            &policy,
            LoaderLimits::default(),
        )
        .unwrap_or_else(|e| panic!("{} SERP load failed: {e}", fixture.key));

        // Lay out, paint, and rasterize at 1280x720.
        let surface = render_surface(&doc, Path::new(""), LoaderLimits::default(), default_view())
            .unwrap_or_else(|e| panic!("{} SERP render failed: {e}", fixture.key));
        assert_non_blank_surface(&surface, fixture.key);

        // Verify hit-testing hits real SERP elements (including clickable result links).
        let mut link_points = Vec::new();
        for y in (120..=260).step_by(10) {
            link_points.push((fixture.link_probe.0, f64::from(y)));
        }
        link_points.push(fixture.sidebar_probe);
        let hits = hit_test(&doc, Path::new(""), LoaderLimits::default(), &link_points)
            .unwrap_or_else(|e| panic!("{} SERP hit_test failed: {e}", fixture.key));
        assert!(
            hits.lines().any(|line| line.ends_with(" a")),
            "{}: expected clickable <a> result link hit in:\n{hits}",
            fixture.key
        );
        let sidebar_line = hits.lines().last().unwrap_or_default();
        assert!(
            sidebar_line.starts_with("hit ") && !sidebar_line.ends_with(" html"),
            "{}: expected sidebar knowledge panel hit, got: {sidebar_line}",
            fixture.key
        );
    }
}

#[test]
fn duckduckgo_google_and_bing_serps_present_in_live_renderer_and_window() {
    let dir = std::env::temp_dir().join(format!("rustic-search-serps-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();

    let engines = [
        (
            "duckduckgo",
            "http://duckduckgo.com",
            "/static/ddg.css",
            duckduckgo_serp_html(),
            duckduckgo_serp_css(),
        ),
        (
            "google",
            "http://www.google.com",
            "/static/google.css",
            google_serp_html(),
            google_serp_css(),
        ),
        (
            "bing",
            "http://www.bing.com",
            "/static/bing.css",
            bing_serp_html(),
            bing_serp_css(),
        ),
    ];

    for (key, http_origin, css_path, html, css) in engines {
        let eng = search_engine(key);
        let Interpretation::Search { url, .. } = interpret(SEARCH_QUERY, eng) else {
            panic!("expected search interpretation for {key}");
        };
        let parsed = Url::parse(&url, None).unwrap();
        let target_path = format!(
            "{}?{}",
            parsed.pathname(),
            parsed.query().unwrap_or_default()
        );
        let http_url = format!("{http_origin}{target_path}");

        let server = FixtureServer::start([
            (
                target_path.as_str(),
                Reply::response(200, &[("Content-Type", "text/html")], html.as_bytes()),
            ),
            (
                css_path,
                Reply::response(200, &[("Content-Type", "text/css")], css.as_bytes()),
            ),
        ])
        .unwrap();

        let grant = format!("{http_origin}={}", server.address());

        // 1. Live renderer (`rustic drive`, the same broker::live -> live_page pipeline
        //    used by `rustic view`) paints frames and writes a non-blank PNG.
        let drive_png = dir.join(format!("{key}-drive.png"));
        let drive_png_arg = drive_png.to_string_lossy().into_owned();
        let output = rustic(&[
            "drive",
            "--window",
            "1024x768",
            "--input",
            "frame; scroll 0,120; frame",
            "--output",
            &drive_png_arg,
            "--allow-origin",
            &grant,
            &http_url,
        ]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{key} drive failed: {stderr}");
        assert!(
            !stderr.contains("ERR_") && !stderr.contains("broke the IPC"),
            "{key} drive reported renderer error: {stderr}"
        );
        assert_non_blank_png(&drive_png, &format!("{key} drive"));

        // 2. Headless `rustic render` also renders cleanly.
        let render_png = dir.join(format!("{key}-render.png"));
        let render_png_arg = render_png.to_string_lossy().into_owned();
        let output = rustic(&[
            "render",
            "--viewport",
            "1024x768",
            "--output",
            &render_png_arg,
            "--allow-origin",
            &grant,
            &http_url,
        ]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{key} render failed: {stderr}");
        assert_non_blank_png(&render_png, &format!("{key} render"));

        // 3. When a window system is present, present directly in `rustic view`.
        if cfg!(feature = "window") && has_window_system() {
            let output = rustic(&[
                "view",
                "--exit-after",
                "2",
                "--window",
                "1024x768",
                "--allow-origin",
                &grant,
                &http_url,
            ]);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(output.status.success(), "{key} view failed: {stderr}");
            assert!(
                !stderr.contains("ERR_") && !stderr.contains("broke the IPC"),
                "{key} view reported renderer error: {stderr}"
            );
        }
    }

    let _ = std::fs::remove_dir_all(&dir);
}
