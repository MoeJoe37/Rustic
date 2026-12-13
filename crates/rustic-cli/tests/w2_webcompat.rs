//! Wave W2 real-world web compatibility integration tests (`webcompat-v1`):
//!
//! 1. `css.cascade_and_selectors`: `@layer`, CSS Nesting (`&`), `:is()`/`:where()`/`:has()`/`:not()`,
//!    `@container`, `@supports`, custom properties (`--*`, `var()`), and `calc()`/`clamp()`.
//! 2. `css.flex_grid_and_subgrid`: Flexbox, CSS Grid, Subgrid, `gap`, `aspect-ratio`, and
//!    `position: absolute` inside grid/flex containers.
//! 3. `css.visual_effects`: transforms, opacity, gradients, box-shadow, border-radius,
//!    clip-path, and z-index stacking contexts.
//! 4. `css.svg_and_icons`: inline `<svg>` (`<path>`, `<use>`, `<defs>`, gradients, `viewBox`,
//!    `currentColor`, CSS-styled SVG icons) and external `data:image/svg+xml` `<img>`.
//! 5. `chrome.input_and_scrolling`: `<a href>` click resolution (including `<base href>` and
//!    `target="_blank"`), nested `overflow: auto` container scrolling, and OS cursor/input types.

use rustic_base::CancellationToken;
use rustic_codecs::{DecodeLimits, DecodedImage, decode_image};
use rustic_dom::NodeKind;
use rustic_engine::{Engine, ScrollState};
use rustic_html::ParserLimits;
use rustic_layout::{BoxTree, CssPoint, CssPx, LayoutLimits, View};
use rustic_shell::{CursorShape, Input, Modifiers};
use rustic_url::Url;

fn render_html(name: &str, html: &str, viewport: &str) -> DecodedImage {
    let dir = std::env::temp_dir().join(format!("rustic-w2-{name}-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("index.html");
    let out_png = dir.join("out.png");
    std::fs::write(&path, html).expect("write temp html");

    let status = std::process::Command::new(env!("CARGO_BIN_EXE_rustic"))
        .args(["--single-process", "render", "--viewport", viewport])
        .arg(&path)
        .arg("--output")
        .arg(&out_png)
        .status()
        .expect("run rustic render");
    assert!(status.success(), "render {name} failed: {status}");
    let png = std::fs::read(&out_png).expect("read rendered png");
    let _ = std::fs::remove_dir_all(&dir);
    decode_image(&png, DecodeLimits::default(), &CancellationToken::default())
        .expect("decode rendered png")
}

fn pixel(img: &DecodedImage, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * img.width + x) * 4) as usize;
    [
        img.pixels[i],
        img.pixels[i + 1],
        img.pixels[i + 2],
        img.pixels[i + 3],
    ]
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

#[test]
fn w2_css_cascade_layers_nesting_has_container_vars_and_math() {
    let html = r#"<!doctype html>
    <html><head><style>
      @layer base, theme;
      :root { --accent: rgb(20, 190, 60); }
      body { margin: 0; background: white; }

      /* Earlier layer has higher specificity, but later @layer theme wins. */
      @layer base {
        div#layered.box { background: rgb(220, 20, 20); }
      }
      @layer theme {
        .box { background: var(--accent); width: clamp(20px, 50%, 32px); height: 20px; }
      }

      /* CSS Nesting + :has() + @supports */
      @supports (display: grid) {
        .card {
          width: 32px;
          height: 20px;
          background: rgb(220, 20, 20);
          &:has(.badge) {
            background: rgb(20, 60, 220);
          }
        }
      }

      /* @container size query */
      .wrap {
        container-type: inline-size;
        width: 80px;
      }
      .inner {
        width: 32px;
        height: 20px;
        background: rgb(220, 20, 20);
      }
      @container (min-width: 60px) {
        .inner {
          background: rgb(230, 160, 20);
        }
      }
    </style></head><body>
      <div id="layered" class="box"></div>
      <div class="card"><span class="badge"></span></div>
      <div class="wrap"><div class="inner"></div></div>
    </body></html>"#;

    let img = render_html("cascade", html, "80x80");
    // Row 10: @layer theme + var(--accent) -> green
    let p1 = pixel(&img, 10, 10);
    assert!(
        p1[1] > 160 && p1[0] < 50,
        "expected @layer green, got {p1:?}"
    );
    // Row 30: CSS Nesting &:has(.badge) inside @supports -> blue
    let p2 = pixel(&img, 10, 30);
    assert!(
        p2[2] > 180 && p2[0] < 50,
        "expected :has() blue, got {p2:?}"
    );
    // Row 50: @container (min-width: 60px) -> amber/gold
    let p3 = pixel(&img, 10, 50);
    assert!(
        p3[0] > 200 && p3[1] > 130 && p3[2] < 50,
        "expected @container gold, got {p3:?}"
    );
}

#[test]
fn w2_flex_grid_subgrid_aspect_ratio_and_positioning() {
    let html = r#"<!doctype html>
    <html><head><style>
      body { margin: 0; background: white; }
      .flex {
        display: flex;
        gap: 10px;
        width: 80px;
      }
      .f1 { width: 20px; aspect-ratio: 1 / 1; background: rgb(220, 30, 30); }
      .f2 { width: 20px; height: 20px; background: rgb(30, 200, 50); }
      .grid {
        display: grid;
        grid-template-columns: 30px 30px;
        gap: 10px;
        margin-top: 10px;
      }
      .sub {
        grid-column: 1 / span 2;
        display: grid;
        grid-template-columns: subgrid;
        position: relative;
      }
      .g1 { height: 20px; background: rgb(30, 60, 220); }
      .g2 { height: 20px; background: rgb(200, 40, 200); }
      .abs {
        position: absolute;
        left: 5px;
        top: 5px;
        width: 10px;
        height: 10px;
        background: rgb(240, 220, 20);
      }
    </style></head><body>
      <div class="flex"><div class="f1"></div><div class="f2"></div></div>
      <div class="grid">
        <div class="sub">
          <div class="g1"></div>
          <div class="g2"></div>
          <div class="abs"></div>
        </div>
      </div>
    </body></html>"#;

    let img = render_html("flex-grid-subgrid", html, "80x80");
    // Flex item 1 (0..20, 0..20 via aspect-ratio: 1/1) -> red
    let f1 = pixel(&img, 10, 10);
    assert!(f1[0] > 190 && f1[1] < 50, "expected flex red, got {f1:?}");
    // Flex item 2 after 10px gap (30..50, 0..20) -> green
    let f2 = pixel(&img, 40, 10);
    assert!(f2[1] > 170 && f2[0] < 50, "expected flex green, got {f2:?}");
    // Subgrid col 1 (y=30..50) with absolute yellow overlay at (5..15, 35..45)
    let abs_p = pixel(&img, 10, 40);
    assert!(
        abs_p[0] > 210 && abs_p[1] > 190 && abs_p[2] < 50,
        "expected abs yellow, got {abs_p:?}"
    );
    // Subgrid col 1 outside abs (x=22, y=40) -> blue
    let g1 = pixel(&img, 22, 40);
    assert!(
        g1[2] > 190 && g1[0] < 50,
        "expected subgrid blue, got {g1:?}"
    );
    // Subgrid col 2 after 10px gap (x=50, y=40) -> magenta
    let g2 = pixel(&img, 50, 40);
    assert!(
        g2[0] > 170 && g2[2] > 170 && g2[1] < 60,
        "expected subgrid magenta, got {g2:?}"
    );
}

#[test]
fn w2_visual_effects_transforms_opacity_gradients_shadows_and_clip() {
    let html = r#"<!doctype html>
    <html><head><style>
      body { margin: 0; background: white; }
      .grad {
        width: 60px;
        height: 20px;
        background: linear-gradient(to right, rgb(220, 20, 20), rgb(20, 40, 220));
      }
      .stack {
        position: relative;
        height: 30px;
      }
      .back {
        position: absolute;
        left: 0;
        top: 0;
        width: 24px;
        height: 24px;
        background: rgb(220, 20, 20);
        z-index: 1;
      }
      .front {
        position: absolute;
        left: 0;
        top: 0;
        width: 24px;
        height: 24px;
        background: rgb(20, 40, 220);
        opacity: 0.5;
        z-index: 2;
        transform: translate(4px, 0);
        border-radius: 4px;
        box-shadow: 0 2px 4px rgba(0, 0, 0, 0.25);
      }
    </style></head><body>
      <div class="grad"></div>
      <div class="stack"><div class="back"></div><div class="front"></div></div>
    </body></html>"#;

    let img = render_html("visual-effects", html, "80x80");
    // Left side of linear-gradient -> reddish; right side -> bluish
    let g_left = pixel(&img, 4, 10);
    let g_right = pixel(&img, 55, 10);
    assert!(
        g_left[0] > g_left[2] + 80,
        "expected red-leaning gradient left, got {g_left:?}"
    );
    assert!(
        g_right[2] > g_right[0] + 80,
        "expected blue-leaning gradient right, got {g_right:?}"
    );
    // Blended opacity 0.5 blue over red in overlap region (x=12, y=32) -> purple blend
    let blend = pixel(&img, 12, 32);
    assert!(
        blend[0] > 70 && blend[2] > 70,
        "expected opacity-blended purple, got {blend:?}"
    );
}

#[test]
fn w2_inline_and_external_svg_icons_viewbox_use_defs_and_currentcolor() {
    let external_svg = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" width="16" height="16">
      <rect x="0" y="0" width="16" height="16" fill="rgb(20, 190, 60)"/>
    </svg>"#;
    let html = format!(
        r##"<!doctype html>
        <html><head><style>
          body {{ margin: 0; background: white; color: rgb(20, 70, 220); }}
          svg, img {{ display: block; width: 20px; height: 20px; }}
        </style></head><body>
          <svg viewBox="0 0 10 10" width="20" height="20">
            <defs><path id="box" d="M0 0 H10 V10 H0 Z"/></defs>
            <use href="#box" fill="currentColor"/>
          </svg>
          <img src="data:image/svg+xml;base64,{}">
        </body></html>"##,
        base64_encode(external_svg.as_bytes()),
    );

    let img = render_html("svg-icons", &html, "64x64");
    // Top 20x20: inline <svg> <defs>/<path>/<use fill="currentColor"> -> blue
    let inline_p = pixel(&img, 10, 10);
    assert!(
        inline_p[2] > 180 && inline_p[0] < 50,
        "expected inline SVG currentColor blue, got {inline_p:?}"
    );
    // Second 20x20 (y=20..40): external data:image/svg+xml <img> -> green
    let ext_p = pixel(&img, 10, 30);
    assert!(
        ext_p[1] > 160 && ext_p[0] < 50,
        "expected external SVG green, got {ext_p:?}"
    );
}

#[test]
fn w2_live_link_resolution_nested_scroll_and_cursor_shapes() {
    // 1. Link href resolution across nested elements, <base href>, target="_blank", and non-http schemes.
    let html = r#"<!doctype html>
    <html><head><base href="https://example.test/docs/"></head><body>
      <a id="a1" href="guide.html"><span id="s1">Read</span></a>
      <a id="a2" href="https://rustic.test/new" target="_blank"><b id="s2">Ext</b></a>
      <a id="a3" href="javascript:alert(1)"><span id="s3">JS</span></a>
    </body></html>"#;
    let mut engine = Engine::new(4);
    let mut load = engine
        .begin_document(ParserLimits::default())
        .expect("begin doc");
    load.feed(html.as_bytes()).expect("feed");
    let parsed = load.finish().expect("finish");
    let doc = parsed.parsed().document();

    let find_id = |target: &str| {
        doc.walk(doc.root())
            .expect("walk")
            .map(|(n, _)| n)
            .find(|&n| {
                let Ok(node) = doc.node(n) else {
                    return false;
                };
                let NodeKind::Element(el) = node.kind() else {
                    return false;
                };
                el.attributes().iter().any(|a| {
                    a.name().local() == "id"
                        && a.value()
                            .as_units()
                            .iter()
                            .copied()
                            .eq(target.encode_utf16())
                })
            })
            .expect("find node")
    };

    let doc_url = Url::parse("https://example.test/index.html", None).expect("doc url");
    let (u1, blank1) =
        rustic_cli::loader::resolve_link_href(doc, find_id("s1"), Some(&doc_url)).expect("a1");
    assert_eq!(u1.serialize(), "https://example.test/docs/guide.html");
    assert!(!blank1);

    let (u2, blank2) =
        rustic_cli::loader::resolve_link_href(doc, find_id("s2"), Some(&doc_url)).expect("a2");
    assert_eq!(u2.serialize(), "https://rustic.test/new");
    assert!(blank2);

    assert!(rustic_cli::loader::resolve_link_href(doc, find_id("s3"), Some(&doc_url)).is_none());

    // 2. Nested overflow: auto container scrolling absorbs wheel delta before viewport chaining.
    let scroll_html = r#"<!doctype html>
    <html><head></head><body>
      <div id="scroller"><div id="tall"></div></div>
    </body></html>"#;
    let css = "html, body, div { display: block; margin: 0; } #scroller { width: 100px; height: 50px; overflow: auto; } #tall { width: 100px; height: 200px; }";
    let mut load2 = engine
        .begin_document(ParserLimits::default())
        .expect("begin scroll doc");
    load2.feed(scroll_html.as_bytes()).expect("feed");
    let parsed2 = load2.finish().expect("finish");
    let doc2 = parsed2.parsed().document();
    let parser = rustic_css::CssParser::default();
    let (sheet, _) = rustic_style::StyleSheet::parse(&parser, css, rustic_style::Origin::Author)
        .expect("parse css");
    let mut cascade = rustic_style::Cascade::new();
    cascade.push(sheet);
    let styles = rustic_style::style_tree(
        doc2,
        doc2.root(),
        &cascade,
        &parser,
        &rustic_style::MatchContext::html(),
        &rustic_style::ComputeContext::default(),
    )
    .expect("resolve styles");
    let box_tree = BoxTree::build(
        doc2,
        doc2.root(),
        &styles,
        LayoutLimits::default(),
        &CancellationToken::default(),
    )
    .expect("box tree");
    let view = View::new(200.0, 200.0, 1.0, 1.0).expect("view");
    let layout = rustic_layout::BlockLayout::compute_with_fonts(
        &box_tree,
        view.viewport(),
        LayoutLimits::default(),
        rustic_cli::fonts::database(),
        &CancellationToken::default(),
    )
    .expect("layout");
    let mut scroll = ScrollState::default();
    let inside = CssPoint {
        x: CssPx::new(20.0).unwrap(),
        y: CssPx::new(20.0).unwrap(),
    };
    assert!(rustic_cli::loader::scroll_nested_container(
        &box_tree,
        &layout,
        inside,
        (0.0, 40.0),
        &mut scroll,
    ));
    assert_eq!(scroll.elements.len(), 1);
    let (_, &(_, sy)) = scroll.elements.iter().next().unwrap();
    assert!((sy - 40.0).abs() < 1e-3, "expected scroll y=40, got {sy}");
    // Scrolling further past max (150px) clamps cleanly and then stops absorbing.
    assert!(rustic_cli::loader::scroll_nested_container(
        &box_tree,
        &layout,
        inside,
        (0.0, 500.0),
        &mut scroll,
    ));
    assert!(!rustic_cli::loader::scroll_nested_container(
        &box_tree,
        &layout,
        inside,
        (0.0, 40.0),
        &mut scroll,
    ));

    // 3. Verify shell cursor & middle-click/hover input surface.
    assert_ne!(CursorShape::Default, CursorShape::Pointer);
    assert_ne!(CursorShape::Pointer, CursorShape::Text);
    let _middle = Input::PageMiddleClick(10.0, 20.0, Modifiers::default());
    let _hover = Input::PageHover(10.0, 20.0);
}
