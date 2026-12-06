//! Integration tests for `render.web_fonts` step 2:
//! Network `@font-face` loading across origins with anonymous CORS
//! (CSS Fonts 4 §4.8), WOFF/WOFF2/TTF/OTF decoding, `font-display` policies
//! (CSS Fonts 4 §4.11), and explicit font count / byte budgets.

use std::path::Path;
use std::process::{Command, Output};
use std::sync::Arc;
use std::time::Duration;

use rustic_base::CancellationToken;
use rustic_cli::loader::{
    LoaderLimits, default_view, load_network_document_with_policy, render_list,
};
use rustic_cli::network::DefaultWebAccessPolicy;
use rustic_cli::web_fonts::{
    FontDisplay, FontDisplayDecision, FontFaceLoadState, WebFontLimits, database_network,
    extract_font_displays, load_network_web_fonts, resolve_font_display,
};
use rustic_codecs::{PngLimits, decode_png};
use rustic_css::CssParser;
use rustic_engine::Engine;
use rustic_layout::View;
use rustic_net::fixture::{FixtureServer, Reply};
use rustic_style::{FontFaceRule, Origin, StyleSheet};
use rustic_text::{FaceQuery, FaceStyle, FamilyRef};
use rustic_url::Url;

const COLOR_TTF: &[u8] = include_bytes!("../../rustic-text/tests/fonts/color/RusticColorTest.ttf");
const CFF_WOFF: &[u8] = include_bytes!("../../rustic-text/tests/fonts/shaping/RusticCFFTest.woff");
const CFF_WOFF2: &[u8] =
    include_bytes!("../../rustic-text/tests/fonts/shaping/RusticCFFTest.woff2");
const CFF_OTF: &[u8] = include_bytes!("../../rustic-text/tests/fonts/shaping/RusticCFFTest.otf");

fn rustic(args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_rustic"));
    command.args(args);
    if args.contains(&"--single-process") {
        command.env_remove("RUSTIC_SANDBOX");
    }
    command.output().expect("run rustic")
}

fn render_surface(
    doc: &rustic_cli::loader::LoadedDocument,
    path: &Path,
    limits: LoaderLimits,
    view: View,
) -> Result<rustic_raster::Surface, rustic_cli::loader::LoadError> {
    render_list(doc, path, limits, view).map(|(_, surface)| surface)
}

fn policy_for(server: &FixtureServer, origins: &[&str]) -> DefaultWebAccessPolicy {
    let addr = server.address();
    let routes = origins
        .iter()
        .map(|origin| (Url::parse(origin, None).unwrap(), Some(addr)))
        .collect();
    DefaultWebAccessPolicy::from_cli_grants(routes, false, false, false)
        .with_in_process_transport(true)
}

fn surface_rgb(surface: &rustic_raster::Surface, x: usize, y: usize) -> [u8; 3] {
    let i = (y * surface.width() as usize + x) * 4;
    let px = surface.premultiplied();
    [px[i], px[i + 1], px[i + 2]]
}

fn png_rgb(path: &Path, x: usize, y: usize) -> [u8; 3] {
    let bytes = std::fs::read(path).unwrap();
    let image = decode_png(&bytes, PngLimits::default(), &CancellationToken::default()).unwrap();
    let i = (y * image.width as usize + x) * 4;
    [image.pixels[i], image.pixels[i + 1], image.pixels[i + 2]]
}

fn parse_font_rules(css: &str, base: &Url) -> (Vec<Arc<FontFaceRule>>, Vec<FontDisplay>) {
    let parser = CssParser::default();
    let (mut sheet, _) = StyleSheet::parse(&parser, css, Origin::Author).unwrap();
    sheet.set_base_url(Some(base.clone()));
    let displays: Vec<FontDisplay> = extract_font_displays(css)
        .into_iter()
        .map(|(_, d)| d)
        .collect();
    (sheet.font_faces, displays)
}

fn delayed_response(pause: Duration, headers: &[(&str, &str)], body: &[u8]) -> Reply {
    let mut head = String::from("HTTP/1.1 200 OK\r\n");
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
    let mut payload = head.into_bytes();
    payload.extend_from_slice(body);
    Reply::new().pause(pause).send(payload)
}

#[test]
fn same_origin_web_font_loads_over_http_and_renders_pixels() {
    let html = "<!doctype html><style>\
        * { margin: 0 }\
        html { background: white }\
        @font-face {\
            font-family: 'SameOriginColor';\
            src: url('/fonts/color.ttf') format('truetype');\
            font-display: swap;\
        }\
        p { font: 100px/1 'SameOriginColor', monospace; }\
    </style><p>A</p>";

    let server = FixtureServer::start([
        (
            "/",
            Reply::response(200, &[("Content-Type", "text/html")], html.as_bytes()),
        ),
        (
            "/fonts/color.ttf",
            // Same-origin font loads without any Access-Control-Allow-Origin header.
            Reply::response(200, &[("Content-Type", "font/ttf")], COLOR_TTF),
        ),
    ])
    .unwrap();

    // 1. In-process pipeline: load_network_document_with_policy -> render_surface
    let policy = policy_for(&server, &["http://a.test"]);
    let mut engine = Engine::new(1);
    let doc = load_network_document_with_policy(
        &mut engine,
        "http://a.test/",
        &policy,
        LoaderLimits::default(),
    )
    .expect("load same-origin web font page");
    let view = View::new(100.0, 100.0, 1.0, 1.0).unwrap();
    let surface = render_surface(&doc, Path::new(""), LoaderLimits::default(), view)
        .expect("render same-origin web font page");
    assert_eq!(surface_rgb(&surface, 10, 10), [255, 0, 0]);

    // 2. End-to-end CLI render in both split-process and single-process modes.
    let dir = std::env::temp_dir().join(format!("rustic-webfonts-same-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let grant = format!("http://a.test={}", server.address());
    for (name, extra) in [("split", None), ("single", Some("--single-process"))] {
        let out = dir.join(format!("{name}.png"));
        let out_arg = out.to_string_lossy().into_owned();
        let mut args = vec![
            "render",
            "--viewport",
            "100x100",
            "--output",
            &out_arg,
            "--allow-origin",
            &grant,
        ];
        if let Some(flag) = extra {
            args.push(flag);
        }
        args.push("http://a.test/");
        let output = rustic(&args);
        assert!(
            output.status.success(),
            "{name}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(png_rgb(&out, 10, 10), [255, 0, 0], "{name}");
    }
    let _ = std::fs::remove_dir_all(&dir);

    assert!(
        server
            .requests()
            .iter()
            .any(|req| req.target == "/fonts/color.ttf")
    );
}

#[test]
fn cross_origin_web_font_with_acao_loads_and_renders() {
    let html_wildcard = "<!doctype html><style>\
        * { margin: 0 }\
        html { background: white }\
        @font-face {\
            font-family: 'CdnColor';\
            src: url('http://cdn.test/wildcard.ttf') format('truetype');\
            font-display: swap;\
        }\
        p { font: 100px/1 'CdnColor', monospace; }\
    </style><p>A</p>";

    let html_exact = "<!doctype html><style>\
        * { margin: 0 }\
        html { background: white }\
        @font-face {\
            font-family: 'ExactColor';\
            src: url('http://fonts.test/exact.ttf') format('truetype');\
            font-display: block;\
        }\
        p { font: 100px/1 'ExactColor', monospace; }\
    </style><p>A</p>";

    let server = FixtureServer::start([
        (
            "/wildcard",
            Reply::response(
                200,
                &[
                    ("Content-Type", "text/html"),
                    ("Set-Cookie", "secret=abc; Path=/"),
                ],
                html_wildcard.as_bytes(),
            ),
        ),
        (
            "/exact",
            Reply::response(200, &[("Content-Type", "text/html")], html_exact.as_bytes()),
        ),
        (
            "/wildcard.ttf",
            Reply::response(
                200,
                &[
                    ("Content-Type", "font/ttf"),
                    ("Access-Control-Allow-Origin", "*"),
                ],
                COLOR_TTF,
            ),
        ),
        (
            "/exact.ttf",
            Reply::response(
                200,
                &[
                    ("Content-Type", "font/ttf"),
                    ("Access-Control-Allow-Origin", "http://a.test"),
                ],
                COLOR_TTF,
            ),
        ),
    ])
    .unwrap();

    let policy = policy_for(
        &server,
        &["http://a.test", "http://cdn.test", "http://fonts.test"],
    );
    let view = View::new(100.0, 100.0, 1.0, 1.0).unwrap();

    for url in ["http://a.test/wildcard", "http://a.test/exact"] {
        let mut engine = Engine::new(1);
        let doc =
            load_network_document_with_policy(&mut engine, url, &policy, LoaderLimits::default())
                .expect("load cross-origin CORS web font page");
        let surface = render_surface(&doc, Path::new(""), LoaderLimits::default(), view)
            .expect("render cross-origin CORS web font page");
        assert_eq!(surface_rgb(&surface, 10, 10), [255, 0, 0], "{url}");
    }

    // Verify anonymous CORS request headers: Origin is sent and cookies are omitted.
    let requests = server.requests();
    let cdn_req = requests
        .iter()
        .find(|req| req.target == "/wildcard.ttf")
        .expect("wildcard font request");
    assert_eq!(cdn_req.header("origin"), Some("http://a.test"));
    assert_eq!(cdn_req.header("cookie"), None);

    // Also verify live_page (`rustic drive`) renders the cross-origin web font.
    let grant_a = format!("http://a.test={}", server.address());
    let grant_cdn = format!("http://cdn.test={}", server.address());
    let output = rustic(&[
        "drive",
        "--window",
        "100x100",
        "--input",
        "frame; probe 10,10",
        "--allow-origin",
        &grant_a,
        "--allow-origin",
        &grant_cdn,
        "http://a.test/wildcard",
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("probe 10,10: 255,0,0,255"),
        "expected red color web font pixel in live_page, got:\n{stdout}"
    );
}

#[test]
fn cross_origin_web_font_without_acao_is_blocked_and_falls_back_cleanly() {
    let html_blocked = "<!doctype html><style>\
        * { margin: 0 }\
        html { background: white }\
        @font-face {\
            font-family: 'BlockedFont';\
            src: url('http://blocked.test/no-cors.ttf') format('truetype');\
            font-display: swap;\
        }\
        p { font: 100px/1 'BlockedFont', monospace; }\
    </style><p>A</p>";

    let html_fallback_src = "<!doctype html><style>\
        * { margin: 0 }\
        html { background: white }\
        @font-face {\
            font-family: 'ChainFont';\
            src: url('http://blocked.test/no-cors.ttf') format('truetype'),\
                 url('http://allowed.test/ok.ttf') format('truetype');\
            font-display: swap;\
        }\
        p { font: 100px/1 'ChainFont', monospace; }\
    </style><p>A</p>";

    let server = FixtureServer::start([
        (
            "/blocked",
            Reply::response(
                200,
                &[("Content-Type", "text/html")],
                html_blocked.as_bytes(),
            ),
        ),
        (
            "/chain",
            Reply::response(
                200,
                &[("Content-Type", "text/html")],
                html_fallback_src.as_bytes(),
            ),
        ),
        (
            "/no-cors.ttf",
            // Deliberately missing Access-Control-Allow-Origin.
            Reply::response(200, &[("Content-Type", "font/ttf")], COLOR_TTF),
        ),
        (
            "/wrong-origin.ttf",
            Reply::response(
                200,
                &[
                    ("Content-Type", "font/ttf"),
                    ("Access-Control-Allow-Origin", "http://other.test"),
                ],
                COLOR_TTF,
            ),
        ),
        (
            "/ok.ttf",
            Reply::response(
                200,
                &[
                    ("Content-Type", "font/ttf"),
                    ("Access-Control-Allow-Origin", "*"),
                ],
                COLOR_TTF,
            ),
        ),
    ])
    .unwrap();

    let policy = policy_for(
        &server,
        &[
            "http://a.test",
            "http://blocked.test",
            "http://allowed.test",
        ],
    );

    // 1. Direct load_network_web_fonts inspection for missing ACAO and mismatched ACAO.
    let nav = policy
        .navigate(
            "http://a.test/blocked",
            64 * 1024,
            CancellationToken::default(),
        )
        .unwrap();
    let doc_url = Url::parse("http://a.test/blocked", None).unwrap();
    let css = "@font-face { font-family: 'NoAcao'; src: url('http://blocked.test/no-cors.ttf'); font-display: swap; }\
               @font-face { font-family: 'WrongAcao'; src: url('http://blocked.test/wrong-origin.ttf'); font-display: block; }";
    let (rules, displays) = parse_font_rules(css, &doc_url);
    let base = rustic_text::bundled::test_database();
    let outcome = load_network_web_fonts(
        &rules,
        &displays,
        &base,
        nav.session(),
        WebFontLimits::default(),
    );
    assert!(outcome.database.is_none());
    assert_eq!(outcome.entries.len(), 2);
    for entry in &outcome.entries {
        assert_eq!(entry.state, FontFaceLoadState::Failed);
        assert_eq!(entry.decision, FontDisplayDecision::UseFallbackFont);
        assert!(entry.cors_blocked, "expected cors_blocked for {entry:?}");
    }

    // 2. The page still renders cleanly without failing, using fallback font instead of red glyph.
    let mut engine = Engine::new(1);
    let doc = load_network_document_with_policy(
        &mut engine,
        "http://a.test/blocked",
        &policy,
        LoaderLimits::default(),
    )
    .expect("blocked font must not fail page load");
    let view = View::new(100.0, 100.0, 1.0, 1.0).unwrap();
    let surface = render_surface(&doc, Path::new(""), LoaderLimits::default(), view)
        .expect("blocked font must not fail page render");
    assert_ne!(surface_rgb(&surface, 10, 10), [255, 0, 0]);

    // 3. Fallback src chain: first cross-origin blocked, second cross-origin allowed renders red.
    let mut engine = Engine::new(1);
    let chained = load_network_document_with_policy(
        &mut engine,
        "http://a.test/chain",
        &policy,
        LoaderLimits::default(),
    )
    .expect("chained font page loads");
    let surface = render_surface(&chained, Path::new(""), LoaderLimits::default(), view)
        .expect("chained font page renders");
    assert_eq!(surface_rgb(&surface, 10, 10), [255, 0, 0]);
}

#[test]
fn font_display_policies_and_network_optional_timeout_behave_per_spec() {
    // Parsing and CSS extraction (including nested @media / @supports).
    assert_eq!(FontDisplay::parse("auto"), Some(FontDisplay::Auto));
    assert_eq!(FontDisplay::parse("BLOCK"), Some(FontDisplay::Block));
    assert_eq!(FontDisplay::parse(" Swap "), Some(FontDisplay::Swap));
    assert_eq!(FontDisplay::parse("fallback"), Some(FontDisplay::Fallback));
    assert_eq!(FontDisplay::parse("optional"), Some(FontDisplay::Optional));
    assert_eq!(FontDisplay::parse("invalid"), None);

    let css = "
        @font-face { font-family: 'Alpha'; src: url('/a.woff2'); font-display: swap; }
        @media screen {
            @font-face { font-family: Beta Sans; src: url('/b.woff2'); font-display: optional; }
        }
        @supports (display: grid) {
            @font-face { font-family: 'Gamma'; src: url('/c.woff2'); font-display: fallback; }
        }
        @font-face { font-family: 'Defaulted'; src: url('/d.woff2'); font-display: bogus; }
    ";
    assert_eq!(
        extract_font_displays(css),
        vec![
            ("Alpha".to_owned(), FontDisplay::Swap),
            ("Beta Sans".to_owned(), FontDisplay::Optional),
            ("Gamma".to_owned(), FontDisplay::Fallback),
            ("Defaulted".to_owned(), FontDisplay::Auto),
        ]
    );

    // Policy decision matrix (CSS Fonts 4 §4.11).
    let ms = Duration::from_millis;

    // block / auto: 3000ms block period, infinite swap period
    for display in [FontDisplay::Auto, FontDisplay::Block] {
        assert_eq!(
            resolve_font_display(display, FontFaceLoadState::Loading, ms(0)),
            FontDisplayDecision::InvisibleFallback
        );
        assert_eq!(
            resolve_font_display(display, FontFaceLoadState::Loading, ms(2_999)),
            FontDisplayDecision::InvisibleFallback
        );
        assert_eq!(
            resolve_font_display(display, FontFaceLoadState::Loading, ms(3_000)),
            FontDisplayDecision::UseFallbackFont
        );
        assert_eq!(
            resolve_font_display(display, FontFaceLoadState::Loaded, ms(10_000)),
            FontDisplayDecision::UseWebFont
        );
        assert_eq!(
            resolve_font_display(display, FontFaceLoadState::Failed, ms(10)),
            FontDisplayDecision::UseFallbackFont
        );
    }

    // swap: 0ms block period, infinite swap period
    assert_eq!(
        resolve_font_display(FontDisplay::Swap, FontFaceLoadState::Loading, ms(0)),
        FontDisplayDecision::UseFallbackFont
    );
    assert_eq!(
        resolve_font_display(FontDisplay::Swap, FontFaceLoadState::Loaded, ms(15_000)),
        FontDisplayDecision::UseWebFont
    );

    // fallback: 100ms block period, 3000ms swap period (total 3100ms)
    assert_eq!(
        resolve_font_display(FontDisplay::Fallback, FontFaceLoadState::Loading, ms(50)),
        FontDisplayDecision::InvisibleFallback
    );
    assert_eq!(
        resolve_font_display(FontDisplay::Fallback, FontFaceLoadState::Loading, ms(100)),
        FontDisplayDecision::UseFallbackFont
    );
    assert_eq!(
        resolve_font_display(FontDisplay::Fallback, FontFaceLoadState::Loaded, ms(3_100)),
        FontDisplayDecision::UseWebFont
    );
    assert_eq!(
        resolve_font_display(FontDisplay::Fallback, FontFaceLoadState::Loaded, ms(3_101)),
        FontDisplayDecision::UseFallbackFont
    );

    // optional: 100ms block period, 0ms swap period
    assert_eq!(
        resolve_font_display(FontDisplay::Optional, FontFaceLoadState::Loading, ms(50)),
        FontDisplayDecision::InvisibleFallback
    );
    assert_eq!(
        resolve_font_display(FontDisplay::Optional, FontFaceLoadState::Loading, ms(100)),
        FontDisplayDecision::UseFallbackFont
    );
    assert_eq!(
        resolve_font_display(FontDisplay::Optional, FontFaceLoadState::Loaded, ms(100)),
        FontDisplayDecision::UseWebFont
    );
    assert_eq!(
        resolve_font_display(FontDisplay::Optional, FontFaceLoadState::Loaded, ms(101)),
        FontDisplayDecision::UseFallbackFont
    );
    assert_eq!(
        resolve_font_display(FontDisplay::Optional, FontFaceLoadState::TimedOut, ms(200)),
        FontDisplayDecision::UseFallbackFont
    );

    // Real loopback server timing test: 180ms pause exceeds optional's 100ms window,
    // while swap still activates the web font and renders red.
    let html_optional = "<!doctype html><style>\
        * { margin: 0 } html { background: white }\
        @font-face {\
            font-family: 'SlowOptional';\
            src: url('http://cdn.test/slow.ttf');\
            font-display: optional;\
        }\
        p { font: 100px/1 'SlowOptional', monospace; }\
    </style><p>A</p>";
    let html_swap = "<!doctype html><style>\
        * { margin: 0 } html { background: white }\
        @font-face {\
            font-family: 'SlowSwap';\
            src: url('http://cdn.test/slow.ttf');\
            font-display: swap;\
        }\
        p { font: 100px/1 'SlowSwap', monospace; }\
    </style><p>A</p>";

    let server = FixtureServer::start([
        (
            "/optional",
            Reply::response(
                200,
                &[("Content-Type", "text/html")],
                html_optional.as_bytes(),
            ),
        ),
        (
            "/swap",
            Reply::response(200, &[("Content-Type", "text/html")], html_swap.as_bytes()),
        ),
        (
            "/slow.ttf",
            delayed_response(
                Duration::from_millis(180),
                &[
                    ("Content-Type", "font/ttf"),
                    ("Access-Control-Allow-Origin", "*"),
                ],
                COLOR_TTF,
            ),
        ),
    ])
    .unwrap();

    let policy = policy_for(&server, &["http://a.test", "http://cdn.test"]);
    let view = View::new(100.0, 100.0, 1.0, 1.0).unwrap();

    let mut engine = Engine::new(1);
    let optional_doc = load_network_document_with_policy(
        &mut engine,
        "http://a.test/optional",
        &policy,
        LoaderLimits::default(),
    )
    .unwrap();
    let optional_surface =
        render_surface(&optional_doc, Path::new(""), LoaderLimits::default(), view).unwrap();
    // Optional font exceeded 100ms block period -> fell back, never paints red.
    assert_ne!(surface_rgb(&optional_surface, 10, 10), [255, 0, 0]);

    let mut engine = Engine::new(1);
    let swap_doc = load_network_document_with_policy(
        &mut engine,
        "http://a.test/swap",
        &policy,
        LoaderLimits::default(),
    )
    .unwrap();
    let swap_surface =
        render_surface(&swap_doc, Path::new(""), LoaderLimits::default(), view).unwrap();
    // Swap has an infinite swap period -> activates and paints red.
    assert_eq!(surface_rgb(&swap_surface, 10, 10), [255, 0, 0]);
}

#[test]
fn woff_woff2_otf_descriptors_and_budgets_are_enforced() {
    let server = FixtureServer::start([
        (
            "/",
            Reply::response(
                200,
                &[("Content-Type", "text/html")],
                b"<!doctype html><p>A</p>",
            ),
        ),
        (
            "/font.woff",
            Reply::response(
                200,
                &[
                    ("Content-Type", "font/woff"),
                    ("Access-Control-Allow-Origin", "*"),
                ],
                CFF_WOFF,
            ),
        ),
        (
            "/font.woff2",
            Reply::response(
                200,
                &[
                    ("Content-Type", "font/woff2"),
                    ("Access-Control-Allow-Origin", "*"),
                ],
                CFF_WOFF2,
            ),
        ),
        (
            "/font.otf",
            Reply::response(
                200,
                &[
                    ("Content-Type", "font/otf"),
                    ("Access-Control-Allow-Origin", "*"),
                ],
                CFF_OTF,
            ),
        ),
        (
            "/font.ttf",
            Reply::response(
                200,
                &[
                    ("Content-Type", "font/ttf"),
                    ("Access-Control-Allow-Origin", "*"),
                ],
                COLOR_TTF,
            ),
        ),
    ])
    .unwrap();

    let policy = policy_for(&server, &["http://a.test", "http://cdn.test"]);
    let nav = policy
        .navigate("http://a.test/", 64 * 1024, CancellationToken::default())
        .unwrap();
    let doc_url = Url::parse("http://a.test/", None).unwrap();

    // 1. WOFF, WOFF2, OTF, and TTF all load across origins with descriptors preserved.
    let css = "
        @font-face {
            font-family: 'WoffFace';
            src: url('http://cdn.test/font.woff') format('woff');
            font-weight: 700;
            font-style: italic;
            font-display: swap;
        }
        @font-face {
            font-family: 'Woff2Face';
            src: url('http://cdn.test/font.woff2') format('woff2');
            unicode-range: U+0041;
            font-display: swap;
        }
        @font-face {
            font-family: 'OtfFace';
            src: url('http://cdn.test/font.otf') format('opentype');
            font-display: block;
        }
        @font-face {
            font-family: 'TtfFace';
            src: url('http://cdn.test/font.ttf') format('truetype');
            font-display: swap;
        }
    ";
    let (rules, displays) = parse_font_rules(css, &doc_url);
    let base = rustic_text::bundled::test_database();
    let outcome = load_network_web_fonts(
        &rules,
        &displays,
        &base,
        nav.session(),
        WebFontLimits::default(),
    );
    assert_eq!(outcome.fetched_count, 4);
    assert!(
        outcome.bytes_spent >= CFF_WOFF.len() + CFF_WOFF2.len() + CFF_OTF.len() + COLOR_TTF.len()
    );
    assert_eq!(outcome.entries.len(), 4);
    for entry in &outcome.entries {
        assert_eq!(entry.state, FontFaceLoadState::Loaded, "{entry:?}");
        assert_eq!(entry.decision, FontDisplayDecision::UseWebFont, "{entry:?}");
        assert!(!entry.cors_blocked);
    }
    let db = outcome.database.expect("merged font database");
    // Verify unicode-range on Woff2Face: covers 'A' (U+0041) but not 'B' (U+0042).
    let woff2_face = db
        .faces()
        .iter()
        .find(|f| {
            f.is_web()
                && f.families()
                    .iter()
                    .any(|n| n.eq_ignore_ascii_case("Woff2Face"))
        })
        .expect("Woff2Face present");
    assert!(woff2_face.covers_unicode('A'));
    assert!(!woff2_face.covers_unicode('B'));

    // Verify weight & style descriptors on WoffFace.
    let bold_italic = FaceQuery {
        weight: 700.0,
        style: FaceStyle::Italic,
        ..FaceQuery::default()
    };
    let matched = db
        .select([FamilyRef::Named("WoffFace")], &bold_italic)
        .expect("WoffFace matched");
    assert!(matched.is_web());
    assert_eq!(matched.style(), FaceStyle::Italic);

    // 2. Enforce max_fonts budget: only 1 distinct URL fetched.
    let tight_count = load_network_web_fonts(
        &rules,
        &displays,
        &base,
        nav.session(),
        WebFontLimits {
            max_fonts: 1,
            max_bytes: 32 * 1024 * 1024,
        },
    );
    assert_eq!(tight_count.fetched_count, 1);
    assert_eq!(tight_count.entries[0].state, FontFaceLoadState::Loaded);
    assert_eq!(tight_count.entries[1].state, FontFaceLoadState::Failed);

    // 3. Enforce max_bytes budget: byte cap smaller than any font yields None.
    let tiny_bytes = database_network(
        &rules,
        &displays,
        &base,
        nav.session(),
        WebFontLimits {
            max_fonts: 64,
            max_bytes: 32,
        },
    );
    assert!(tiny_bytes.is_none());

    // 4. Verify unicode-range rendering end-to-end on a network document:
    //    `unicode-range: U+0042` ('B') skips COLOR_TTF for 'A' and falls back to CFF_WOFF2,
    //    while `unicode-range: U+0041` ('A') selects COLOR_TTF and paints red.
    let server_ur = FixtureServer::start([
        (
            "/exclude-a",
            Reply::response(
                200,
                &[("Content-Type", "text/html")],
                b"<!doctype html><style>\
                    * { margin: 0 } html { background: white }\
                    @font-face {\
                        font-family: 'OnlyB';\
                        src: url('http://cdn.test/font.ttf');\
                        unicode-range: U+0042;\
                        font-display: swap;\
                    }\
                    @font-face {\
                        font-family: 'FallbackA';\
                        src: url('http://cdn.test/fallback.woff2') format('woff2');\
                        font-display: swap;\
                    }\
                    p { font: 100px/1 'OnlyB', 'FallbackA'; }\
                  </style><p>A</p>",
            ),
        ),
        (
            "/include-a",
            Reply::response(
                200,
                &[("Content-Type", "text/html")],
                b"<!doctype html><style>\
                    * { margin: 0 } html { background: white }\
                    @font-face {\
                        font-family: 'OnlyA';\
                        src: url('http://cdn.test/font.ttf');\
                        unicode-range: U+0041;\
                        font-display: swap;\
                    }\
                    @font-face {\
                        font-family: 'FallbackA';\
                        src: url('http://cdn.test/fallback.woff2') format('woff2');\
                        font-display: swap;\
                    }\
                    p { font: 100px/1 'OnlyA', 'FallbackA'; }\
                  </style><p>A</p>",
            ),
        ),
        (
            "/font.ttf",
            Reply::response(
                200,
                &[
                    ("Content-Type", "font/ttf"),
                    ("Access-Control-Allow-Origin", "*"),
                ],
                COLOR_TTF,
            ),
        ),
        (
            "/fallback.woff2",
            Reply::response(
                200,
                &[
                    ("Content-Type", "font/woff2"),
                    ("Access-Control-Allow-Origin", "*"),
                ],
                CFF_WOFF2,
            ),
        ),
    ])
    .unwrap();
    let policy_ur = policy_for(&server_ur, &["http://a.test", "http://cdn.test"]);
    let view = View::new(100.0, 100.0, 1.0, 1.0).unwrap();

    let mut engine = Engine::new(1);
    let doc_excluded = load_network_document_with_policy(
        &mut engine,
        "http://a.test/exclude-a",
        &policy_ur,
        LoaderLimits::default(),
    )
    .unwrap();
    let surface_excluded =
        render_surface(&doc_excluded, Path::new(""), LoaderLimits::default(), view).unwrap();
    assert_ne!(surface_rgb(&surface_excluded, 10, 10), [255, 0, 0]);

    let mut engine = Engine::new(1);
    let doc_included = load_network_document_with_policy(
        &mut engine,
        "http://a.test/include-a",
        &policy_ur,
        LoaderLimits::default(),
    )
    .unwrap();
    let surface_included =
        render_surface(&doc_included, Path::new(""), LoaderLimits::default(), view).unwrap();
    assert_eq!(surface_rgb(&surface_included, 10, 10), [255, 0, 0]);
    let _ = default_view();
}
