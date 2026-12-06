//! Integration tests for P1 rendering capabilities:
//! - `render.gradients`: linear, radial, conic, and repeating gradients in
//!   backgrounds, `border-image-source` gradient borders, and `mask-image`.
//! - `render.effects`: `text-shadow`, `clip-path: polygon(evenodd, ...)`,
//!   `clip-path: url(#id)` SVG `<clipPath>`, `filter: url(#id)` SVG `<filter>`,
//!   and CSS `mask-image` / `mask-mode` (alpha & ITU-R luminance).
//! - `render.images`: `object-fit`, `object-position`, `image-rendering`
//!   (`pixelated` / `crisp-edges` vs `auto`), and unified animated GIF, WebP,
//!   and APNG playback via `decode_animated_image` and `Animation::frame_at`.

use rustic_base::CancellationToken;
use rustic_codecs::{DecodeLimits, decode_animated_image};
use rustic_dom::{NodeId, NodeKind};
use rustic_layout::{BlockLayout, BoxTree, CssPoint, CssPx, CssSize, DeviceScale, LayoutLimits};
use rustic_paint::{DisplayList, Image, PaintLimits, PaintResources, Srgba};
use rustic_raster::{RasterLimits, Surface, rasterize};
use std::collections::HashMap;
use std::sync::Arc;

mod common;

const RESET: &str = "html, body { margin: 0; padding: 0; } ";

fn rgb(r: u8, g: u8, b: u8) -> Srgba {
    Srgba { r, g, b, a: 255 }
}

fn find_id(doc: &rustic_dom::Document, target: &str) -> NodeId {
    let mut stack = vec![doc.root()];
    while let Some(id) = stack.pop() {
        let node = doc.node(id).unwrap();
        if let NodeKind::Element(el) = node.kind() {
            if el.attributes().iter().any(|a| {
                a.name().local() == "id" && String::from_utf16_lossy(a.value().as_units()) == target
            }) {
                return id;
            }
        }
        if let Ok(children) = doc.children(id) {
            stack.extend(children);
        }
    }
    panic!("element #{target} not found");
}

fn build_and_render(
    html: &str,
    css: &str,
    width: f64,
    height: f64,
    resources: &PaintResources<'_>,
) -> (DisplayList, Surface) {
    let (doc, styles) = common::page(html, css);
    let tree = BoxTree::build(
        &doc,
        doc.root(),
        &styles,
        LayoutLimits::default(),
        &CancellationToken::default(),
    )
    .unwrap();
    let viewport = CssSize::new(width, height).unwrap();
    let layout = match resources.fonts {
        Some(fonts) => BlockLayout::compute_with_fonts(
            &tree,
            viewport,
            LayoutLimits::default(),
            fonts,
            &CancellationToken::default(),
        )
        .unwrap(),
        None => BlockLayout::compute(
            &tree,
            viewport,
            LayoutLimits::default(),
            &CancellationToken::default(),
        )
        .unwrap(),
    };
    let list = DisplayList::build_with_resources(
        &doc,
        &tree,
        &layout,
        viewport,
        resources,
        PaintLimits::default(),
        &CancellationToken::default(),
    )
    .unwrap();
    let surface = rasterize(
        &list,
        DeviceScale::new(1.0).unwrap(),
        RasterLimits::default(),
        &CancellationToken::default(),
    )
    .unwrap();
    (list, surface)
}

fn render_plain(html: &str, css: &str, width: f64, height: f64) -> Surface {
    build_and_render(html, css, width, height, &PaintResources::default()).1
}

// ---------------------------------------------------------------------------
// 1. render.gradients
// ---------------------------------------------------------------------------

#[test]
fn linear_gradient_directions_and_stops_render_smoothly() {
    let html = "<div class='h'></div><div class='v'></div><div class='d'></div>";
    let css = format!(
        "{RESET}\
         .h {{ width: 100px; height: 20px; background-image: linear-gradient(to right, #ff0000, #0000ff); }}\
         .v {{ width: 100px; height: 20px; background-image: linear-gradient(0.5turn, #00ff00 0%, #ffff00 100%); }}\
         .d {{ width: 100px; height: 20px; background-image: linear-gradient(to bottom right, #ff0000, #0000ff); }}"
    );
    let s = render_plain(html, &css, 100.0, 60.0);

    // Horizontal red -> blue: left is red, middle is purple, right is blue.
    let left = s.pixel(1, 10).unwrap();
    let mid = s.pixel(50, 10).unwrap();
    let right = s.pixel(98, 10).unwrap();
    assert!(
        left.r > 240 && left.b < 15,
        "expected red left, got {left:?}"
    );
    assert!(
        (mid.r as i32 - 128).abs() <= 8 && (mid.b as i32 - 128).abs() <= 8,
        "expected purple mid, got {mid:?}"
    );
    assert!(
        right.b > 240 && right.r < 15,
        "expected blue right, got {right:?}"
    );

    // 0.5turn (= 180deg = to bottom) green -> yellow: top green, bottom yellow.
    let top = s.pixel(50, 21).unwrap();
    let bot = s.pixel(50, 38).unwrap();
    assert!(top.g > 240 && top.r < 30, "expected green top, got {top:?}");
    assert!(
        bot.r > 220 && bot.g > 240,
        "expected yellow bottom, got {bot:?}"
    );

    // Diagonal to bottom right: top-left red, bottom-right blue.
    let tl = s.pixel(2, 41).unwrap();
    let br = s.pixel(97, 58).unwrap();
    assert!(tl.r > 220 && tl.b < 40, "expected red top-left, got {tl:?}");
    assert!(
        br.b > 220 && br.r < 40,
        "expected blue bottom-right, got {br:?}"
    );
}

#[test]
fn repeating_linear_gradient_renders_periodic_stripes() {
    let html = "<div class='s'></div>";
    let css = format!(
        "{RESET}.s {{ width: 60px; height: 20px; \
         background-image: repeating-linear-gradient(90deg, #ff0000 0px 10px, #0000ff 10px 20px); }}"
    );
    let s = render_plain(html, &css, 60.0, 20.0);

    for (x, expect_red) in [
        (5, true),
        (15, false),
        (25, true),
        (35, false),
        (45, true),
        (55, false),
    ] {
        let p = s.pixel(x, 10).unwrap();
        if expect_red {
            assert!(p.r > 240 && p.b < 15, "x={x} expected red, got {p:?}");
        } else {
            assert!(p.b > 240 && p.r < 15, "x={x} expected blue, got {p:?}");
        }
    }
}

#[test]
fn radial_and_repeating_radial_gradients_render_rings() {
    let html = "<div class='r1'></div><div class='r2'></div>";
    let css = format!(
        "{RESET}\
         .r1 {{ width: 80px; height: 80px; background-image: radial-gradient(circle closest-side at 50% 50%, #ff0000 0%, #0000ff 100%); }}\
         .r2 {{ width: 80px; height: 80px; background-image: repeating-radial-gradient(circle at center, #00ff00 0px 10px, #0000ff 10px 20px); }}"
    );
    let s = render_plain(html, &css, 80.0, 160.0);

    // r1: center is red, 20px out is purple, edge/corner is blue.
    let c1 = s.pixel(40, 40).unwrap();
    let m1 = s.pixel(60, 40).unwrap();
    let o1 = s.pixel(78, 40).unwrap();
    assert!(c1.r > 235 && c1.b < 20, "expected red center, got {c1:?}");
    assert!(
        m1.r > 100 && m1.b > 100,
        "expected blended mid-radius, got {m1:?}"
    );
    assert!(o1.b > 235 && o1.r < 20, "expected blue outer, got {o1:?}");

    // r2: repeating rings of 10px green / 10px blue from center (40, 120).
    let g0 = s.pixel(45, 120).unwrap(); // radius 5 -> green
    let b1 = s.pixel(55, 120).unwrap(); // radius 15 -> blue
    let g2 = s.pixel(65, 120).unwrap(); // radius 25 -> green
    let b3 = s.pixel(75, 120).unwrap(); // radius 35 -> blue
    assert!(g0.g > 240 && g0.b < 15, "r=5 expected green, got {g0:?}");
    assert!(b1.b > 240 && b1.g < 15, "r=15 expected blue, got {b1:?}");
    assert!(g2.g > 240 && g2.b < 15, "r=25 expected green, got {g2:?}");
    assert!(b3.b > 240 && b3.g < 15, "r=35 expected blue, got {b3:?}");
}

#[test]
fn conic_and_repeating_conic_gradients_render_angular_sectors() {
    let html = "<div class='c1'></div><div class='c2'></div>";
    let css = format!(
        "{RESET}\
         .c1 {{ width: 80px; height: 80px; background-image: conic-gradient(from 0deg at center, #ff0000 0deg 90deg, #00ff00 90deg 180deg, #0000ff 180deg 270deg, #ffff00 270deg 360deg); }}\
         .c2 {{ width: 80px; height: 80px; background-image: repeating-conic-gradient(from 0deg at center, #ff0000 0deg 45deg, #0000ff 45deg 90deg); }}"
    );
    let s = render_plain(html, &css, 80.0, 160.0);

    // c1 center (40, 40):
    // 0..90deg = top-right (red)
    // 90..180deg = bottom-right (green)
    // 180..270deg = bottom-left (blue)
    // 270..360deg = top-left (yellow)
    let tr = s.pixel(60, 20).unwrap();
    let br = s.pixel(60, 60).unwrap();
    let bl = s.pixel(20, 60).unwrap();
    let tl = s.pixel(20, 20).unwrap();
    assert!(
        tr.r > 240 && tr.g < 15 && tr.b < 15,
        "TR expected red, got {tr:?}"
    );
    assert!(
        br.g > 240 && br.r < 15 && br.b < 15,
        "BR expected green, got {br:?}"
    );
    assert!(
        bl.b > 240 && bl.r < 15 && bl.g < 15,
        "BL expected blue, got {bl:?}"
    );
    assert!(
        tl.r > 240 && tl.g > 240 && tl.b < 15,
        "TL expected yellow, got {tl:?}"
    );

    // c2 center (40, 120): 0..45deg red, 45..90deg blue, 90..135deg red, 135..180deg blue.
    let s1 = s.pixel(48, 95).unwrap(); // ~18deg -> red
    let s2 = s.pixel(65, 112).unwrap(); // ~72deg -> blue
    let s3 = s.pixel(65, 128).unwrap(); // ~108deg -> red
    assert!(s1.r > 240 && s1.b < 15, "18deg expected red, got {s1:?}");
    assert!(s2.b > 240 && s2.r < 15, "72deg expected blue, got {s2:?}");
    assert!(s3.r > 240 && s3.b < 15, "108deg expected red, got {s3:?}");
}

#[test]
fn gradient_background_tiling_and_border_image_source_gradient() {
    let html = "<div class='tile'></div><div class='border'></div>";
    let css = format!(
        "{RESET}\
         .tile {{ width: 60px; height: 20px; \
                  background-image: linear-gradient(to right, #ff0000 0% 50%, #0000ff 50% 100%); \
                  background-size: 20px 20px; background-repeat: repeat-x; }}\
         .border {{ box-sizing: border-box; width: 60px; height: 40px; \
                    border: 10px solid #000000; \
                    border-image-source: linear-gradient(to right, #ff0000, #0000ff); \
                    background-color: #ffffff; }}"
    );
    let s = render_plain(html, &css, 60.0, 60.0);

    // Tiled gradient: red at x=5,25,45; blue at x=15,35,55.
    assert!(s.pixel(5, 10).unwrap().r > 240);
    assert!(s.pixel(15, 10).unwrap().b > 240);
    assert!(s.pixel(25, 10).unwrap().r > 240);
    assert!(s.pixel(55, 10).unwrap().b > 240);

    // Border-image-source gradient on .border (y=20..60):
    // Left border (x=2, y=40) is red; right border (x=57, y=40) is blue;
    // Top border middle (x=30, y=24) is purple; inner content (x=30, y=40) is white!
    let b_left = s.pixel(2, 40).unwrap();
    let b_right = s.pixel(57, 40).unwrap();
    let b_top_mid = s.pixel(30, 24).unwrap();
    let inner = s.pixel(30, 40).unwrap();
    assert!(
        b_left.r > 230 && b_left.b < 30,
        "left border expected red, got {b_left:?}"
    );
    assert!(
        b_right.b > 230 && b_right.r < 30,
        "right border expected blue, got {b_right:?}"
    );
    assert!(
        b_top_mid.r > 100 && b_top_mid.b > 100,
        "top mid border expected purple, got {b_top_mid:?}"
    );
    assert_eq!(
        inner,
        Srgba::WHITE,
        "content inside gradient border must stay white"
    );
}

// ---------------------------------------------------------------------------
// 2. render.effects
// ---------------------------------------------------------------------------

#[test]
fn text_shadow_paints_offset_and_blurred_shadows_and_inherits() {
    let fonts = rustic_text::bundled::test_database();
    let resources = PaintResources::default().with_fonts(Some(&fonts));

    // Plain black text vs same text with offset red shadow and blurred blue shadow.
    let html_plain = "<div class='wrap'><p>H</p></div>";
    let css_plain = format!(
        "{RESET} p {{ margin: 0; padding: 12px; font: 32px/40px 'Rustic Test'; color: #000000; }}"
    );
    let plain = build_and_render(html_plain, &css_plain, 80.0, 64.0, &resources).1;

    // Inherited sharp offset red text-shadow from .wrap.
    let css_offset = format!(
        "{RESET} .wrap {{ text-shadow: 10px 6px 0px #ff0000; }} \
         p {{ margin: 0; padding: 12px; font: 32px/40px 'Rustic Test'; color: #000000; }}"
    );
    let offset = build_and_render(html_plain, &css_offset, 80.0, 64.0, &resources).1;

    let mut red_shadow_pixels = 0usize;
    let mut black_text_pixels = 0usize;
    for y in 0..64 {
        for x in 0..80 {
            let p = offset.pixel(x, y).unwrap();
            let q = plain.pixel(x, y).unwrap();
            if p.r > 200 && p.g < 80 && p.b < 80 && q == Srgba::WHITE {
                red_shadow_pixels += 1;
            }
            if p.r < 40 && p.g < 40 && p.b < 40 {
                black_text_pixels += 1;
            }
        }
    }
    assert!(
        black_text_pixels > 10,
        "expected visible foreground glyph pixels, got {black_text_pixels}"
    );
    assert!(
        red_shadow_pixels > 10,
        "expected inherited offset red text-shadow pixels, got {red_shadow_pixels}"
    );

    // Blurred blue text-shadow produces soft partially-tinted halo pixels.
    let css_blur = format!(
        "{RESET} p {{ margin: 0; padding: 12px; font: 32px/40px 'Rustic Test'; \
         color: #000000; text-shadow: 0px 0px 8px #0000ff; }}"
    );
    let blurred = build_and_render(html_plain, &css_blur, 80.0, 64.0, &resources).1;
    let mut soft_blue_halo = 0usize;
    for y in 0..64 {
        for x in 0..80 {
            let p = blurred.pixel(x, y).unwrap();
            let q = plain.pixel(x, y).unwrap();
            // Blended blue over white canvas: b > r and r in (20, 245).
            if q == Srgba::WHITE && u16::from(p.b) > u16::from(p.r) + 10 && p.r > 20 && p.r < 245 {
                soft_blue_halo += 1;
            }
        }
    }
    assert!(
        soft_blue_halo > 20,
        "expected blurred blue halo pixels around text, got {soft_blue_halo}"
    );
}

#[test]
fn clip_path_polygon_evenodd_cuts_inner_hole_and_updates_hit_test() {
    let html = "<div id='box'></div>";
    // Same-winding outer square (0..100%) and inner square (25%..75%):
    // nonzero fills the hole, evenodd cuts the hole out!
    let css_eo = format!(
        "{RESET}#box {{ width: 80px; height: 80px; background: #ff0000; \
         clip-path: polygon(evenodd, 0% 0%, 100% 0%, 100% 100%, 0% 100%, 0% 0%, \
                            25% 25%, 75% 25%, 75% 75%, 25% 75%, 25% 25%); }}"
    );
    let (list_eo, surf_eo) =
        build_and_render(html, &css_eo, 80.0, 80.0, &PaintResources::default());

    // Outer frame (x=10, y=40) is red; inner hole (x=40, y=40) is white canvas!
    assert_eq!(surf_eo.pixel(10, 40), Some(rgb(255, 0, 0)));
    assert_eq!(surf_eo.pixel(70, 40), Some(rgb(255, 0, 0)));
    assert_eq!(
        surf_eo.pixel(40, 40),
        Some(Srgba::WHITE),
        "evenodd polygon hole must be clipped out"
    );

    // Hit test confirms outer ring hits #box, center hole does not.
    let hit_ring = list_eo.hit_test(CssPoint {
        x: CssPx::new(10.0).unwrap(),
        y: CssPx::new(40.0).unwrap(),
    });
    let hit_hole = list_eo.hit_test(CssPoint {
        x: CssPx::new(40.0).unwrap(),
        y: CssPx::new(40.0).unwrap(),
    });
    assert_ne!(
        hit_ring, hit_hole,
        "hole must not hit the evenodd-clipped box"
    );

    // Contrast with nonzero on the exact same vertices: center stays red.
    let css_nz = format!(
        "{RESET}#box {{ width: 80px; height: 80px; background: #ff0000; \
         clip-path: polygon(nonzero, 0% 0%, 100% 0%, 100% 100%, 0% 100%, 0% 0%, \
                            25% 25%, 75% 25%, 75% 75%, 25% 75%, 25% 25%); }}"
    );
    let surf_nz = render_plain(html, &css_nz, 80.0, 80.0);
    assert_eq!(surf_nz.pixel(40, 40), Some(rgb(255, 0, 0)));
}

#[test]
fn clip_path_url_resolves_inline_svg_clip_path_shapes() {
    let html = r#"
        <svg width="0" height="0" style="display:none">
            <defs>
                <clipPath id="circClip">
                    <circle cx="40" cy="40" r="25" />
                </clipPath>
                <clipPath id="polyClip" clipPathUnits="objectBoundingBox">
                    <polygon points="0.5,0 1,1 0,1" />
                </clipPath>
            </defs>
        </svg>
        <div class="a"></div>
        <div class="b"></div>
    "#;
    let css = format!(
        "{RESET}\
         .a {{ width: 80px; height: 80px; background: #0000ff; clip-path: url(#circClip); }}\
         .b {{ width: 80px; height: 80px; background: #008000; clip-path: url(#polyClip); }}"
    );
    let s = render_plain(html, &css, 80.0, 160.0);

    // Circle clip centered at (40, 40) with r=25: center blue, corners white.
    assert_eq!(s.pixel(40, 40), Some(rgb(0, 0, 255)));
    assert_eq!(s.pixel(5, 5), Some(Srgba::WHITE));
    assert_eq!(s.pixel(75, 75), Some(Srgba::WHITE));

    // Triangle clip (objectBoundingBox) over .b (y=80..160):
    // Top corners (5, 85) & (75, 85) clipped out; lower center (40, 140) green.
    assert_eq!(s.pixel(5, 85), Some(Srgba::WHITE));
    assert_eq!(s.pixel(75, 85), Some(Srgba::WHITE));
    assert_eq!(s.pixel(40, 140), Some(rgb(0, 128, 0)));
}

#[test]
fn filter_url_resolves_svg_blur_offset_drop_shadow_and_color_matrix() {
    let html = r##"
        <svg width="0" height="0" style="display:none">
            <defs>
                <filter id="fBlur"><feGaussianBlur stdDeviation="3" /></filter>
                <filter id="fOffset"><feOffset dx="16" dy="10" /></filter>
                <filter id="fDrop"><feDropShadow dx="12" dy="12" stdDeviation="2" flood-color="#0000ff" /></filter>
                <filter id="fSwap"><feColorMatrix type="matrix" values="0 0 1 0 0  0 1 0 0 0  1 0 0 0 0  0 0 0 1 0" /></filter>
            </defs>
        </svg>
        <div class="blur"></div>
        <div class="off"></div>
        <div class="drop"></div>
        <div class="swap"></div>
    "##;
    let css = format!(
        "{RESET}\
         div {{ position: absolute; width: 24px; height: 24px; background: #ff0000; }}\
         .blur {{ left: 10px; top: 10px; filter: url(#fBlur); }}\
         .off  {{ left: 60px; top: 10px; filter: url(#fOffset); }}\
         .drop {{ left: 10px; top: 60px; filter: url(#fDrop); }}\
         .swap {{ left: 60px; top: 60px; filter: url(#fSwap); }}"
    );
    let s = render_plain(html, &css, 120.0, 110.0);

    // 1. feGaussianBlur: outside box edge at (36, 22) has soft pink bleed.
    let blur_edge = s.pixel(36, 22).unwrap();
    assert!(
        blur_edge.r > 240 && blur_edge.g < 250 && blur_edge.g > 50,
        "expected blurred red edge bleed, got {blur_edge:?}"
    );

    // 2. feOffset (dx=16, dy=10): original top-left (62, 12) is now white,
    // shifted interior (85, 30) is red!
    assert_eq!(s.pixel(62, 12), Some(Srgba::WHITE));
    assert_eq!(s.pixel(85, 30), Some(rgb(255, 0, 0)));

    // 3. feDropShadow (dx=12, dy=12, blue): original box center (20, 70) is red,
    // shadow area at (38, 88) has blue tint over white canvas!
    assert_eq!(s.pixel(20, 70), Some(rgb(255, 0, 0)));
    let ds = s.pixel(38, 88).unwrap();
    assert!(
        ds.b > ds.r + 30,
        "expected blue drop shadow at (38,88), got {ds:?}"
    );

    // 4. feColorMatrix swaps R and B: red box becomes pure blue!
    assert_eq!(s.pixel(72, 72), Some(rgb(0, 0, 255)));
}

#[test]
fn mask_image_alpha_and_luminance_and_gradient_masks() {
    // Build a 30x10 mask image with 3 horizontal bands (all opaque in lum test):
    // x in 0..10: opaque white (255, 255, 255, 255) -> alpha=1, lum=1.0
    // x in 10..20: opaque pure green (0, 255, 0, 255) -> alpha=1, lum=0.7152
    // x in 20..30: opaque black (0, 0, 0, 255) -> alpha=1, lum=0.0
    let mut lum_pixels = Vec::with_capacity(30 * 10 * 4);
    for _y in 0..10 {
        for x in 0..30 {
            let px = if x < 10 {
                [255, 255, 255, 255]
            } else if x < 20 {
                [0, 255, 0, 255]
            } else {
                [0, 0, 0, 255]
            };
            lum_pixels.extend_from_slice(&px);
        }
    }
    let lum_mask = Arc::new(Image::new(30, 10, lum_pixels).unwrap());

    // Alpha mask: left half opaque black (a=255), right half transparent (a=0).
    let mut alpha_pixels = Vec::with_capacity(20 * 10 * 4);
    for _y in 0..10 {
        for x in 0..20 {
            alpha_pixels.extend_from_slice(if x < 10 {
                &[0, 0, 0, 255]
            } else {
                &[255, 255, 255, 0]
            });
        }
    }
    let alpha_mask = Arc::new(Image::new(20, 10, alpha_pixels).unwrap());

    let resources = PaintResources::default()
        .with_background_image("lum.png", lum_mask)
        .with_background_image("alpha.png", alpha_mask);

    let html = "<div class='a'></div><div class='l'></div><div class='g'></div>";
    let css = format!(
        "{RESET}\
         .a {{ width: 60px; height: 20px; background: #ff0000; mask-image: url('alpha.png'); mask-mode: alpha; }}\
         .l {{ width: 60px; height: 20px; background: #ff0000; mask-image: url('lum.png'); mask-mode: luminance; }}\
         .g {{ width: 60px; height: 20px; background: #0000ff; mask-image: linear-gradient(to right, rgba(0,0,0,1), rgba(0,0,0,0)); }}"
    );
    let s = build_and_render(html, &css, 60.0, 60.0, &resources).1;

    // Alpha mask: left (x=10, y=10) full red, right (x=50, y=10) white canvas.
    assert_eq!(s.pixel(10, 10), Some(rgb(255, 0, 0)));
    assert_eq!(s.pixel(50, 10), Some(Srgba::WHITE));

    // Luminance mask:
    // Left band (white mask, x=10, y=30): full red (255, 0, 0)
    // Middle band (green mask, x=30, y=30): red at 0.7152 alpha over white canvas ->
    //   g = b = round(255 * (1 - 0.7152)) = 73!
    // Right band (black mask, x=50, y=30): white canvas (255, 255, 255)!
    assert_eq!(s.pixel(10, 30), Some(rgb(255, 0, 0)));
    let mid_lum = s.pixel(30, 30).unwrap();
    assert_eq!(mid_lum.r, 255);
    assert!(
        (mid_lum.g as i32 - 73).abs() <= 4 && (mid_lum.b as i32 - 73).abs() <= 4,
        "expected ITU-R green luminance ~0.7152 -> g/b~73, got {mid_lum:?}"
    );
    assert_eq!(s.pixel(50, 30), Some(Srgba::WHITE));

    // Gradient mask (blue box masked left=opaque -> right=transparent):
    let gl = s.pixel(1, 50).unwrap();
    let gm = s.pixel(30, 50).unwrap();
    let gr = s.pixel(58, 50).unwrap();
    assert!(
        gl.b == 255 && gl.r < 15,
        "gradient mask left expected blue, got {gl:?}"
    );
    assert!(
        gm.b == 255 && gm.r > 110 && gm.r < 145,
        "gradient mask middle expected ~50% blue over white, got {gm:?}"
    );
    assert!(
        gr.r > 240 && gr.g > 240 && gr.b == 255,
        "gradient mask right expected white, got {gr:?}"
    );
}

// ---------------------------------------------------------------------------
// 3. render.images
// ---------------------------------------------------------------------------

/// Build a 40×20 split image: left half pure red, right half pure blue.
fn split_40x20_image() -> Arc<Image> {
    let mut pixels = Vec::with_capacity(40 * 20 * 4);
    for _y in 0..20 {
        for x in 0..40 {
            pixels.extend_from_slice(if x < 20 {
                &[255, 0, 0, 255]
            } else {
                &[0, 0, 255, 255]
            });
        }
    }
    Arc::new(Image::new(40, 20, pixels).unwrap())
}

fn render_img(
    html: &str,
    css: &str,
    width: f64,
    height: f64,
    img_bindings: &[(&str, Arc<Image>)],
) -> Surface {
    let (doc, styles) = common::page(html, css);
    let mut images = HashMap::new();
    for (id, img) in img_bindings {
        images.insert(find_id(&doc, id), Arc::clone(img));
    }
    let resources = PaintResources::default().with_images(images);
    let tree = BoxTree::build(
        &doc,
        doc.root(),
        &styles,
        LayoutLimits::default(),
        &CancellationToken::default(),
    )
    .unwrap();
    let viewport = CssSize::new(width, height).unwrap();
    let layout = BlockLayout::compute(
        &tree,
        viewport,
        LayoutLimits::default(),
        &CancellationToken::default(),
    )
    .unwrap();
    let list = DisplayList::build_with_resources(
        &doc,
        &tree,
        &layout,
        viewport,
        &resources,
        PaintLimits::default(),
        &CancellationToken::default(),
    )
    .unwrap();
    rasterize(
        &list,
        DeviceScale::new(1.0).unwrap(),
        RasterLimits::default(),
        &CancellationToken::default(),
    )
    .unwrap()
}

#[test]
fn object_fit_modes_and_object_position_clip_to_content_box() {
    let img = split_40x20_image();
    let html = r#"
        <img id="fill" />
        <img id="contain" />
        <img id="containTop" />
        <img id="cover" />
        <img id="none" />
        <img id="scaleLarge" />
        <img id="scaleSmall" />
    "#;
    let css = format!(
        "{RESET}\
         img {{ position: absolute; display: block; width: 80px; height: 80px; }}\
         #fill       {{ left:   0px; top:  0px; object-fit: fill; }}\
         #contain    {{ left:  80px; top:  0px; object-fit: contain; }}\
         #containTop {{ left: 160px; top:  0px; object-fit: contain; object-position: left top; }}\
         #cover      {{ left:   0px; top: 80px; object-fit: cover; }}\
         #none       {{ left:  80px; top: 80px; object-fit: none; }}\
         #scaleLarge {{ left: 160px; top: 80px; object-fit: scale-down; }}\
         #scaleSmall {{ left: 240px; top:  0px; width: 20px; height: 20px; object-fit: scale-down; }}"
    );
    let s = render_img(
        html,
        &css,
        280.0,
        160.0,
        &[
            ("fill", Arc::clone(&img)),
            ("contain", Arc::clone(&img)),
            ("containTop", Arc::clone(&img)),
            ("cover", Arc::clone(&img)),
            ("none", Arc::clone(&img)),
            ("scaleLarge", Arc::clone(&img)),
            ("scaleSmall", Arc::clone(&img)),
        ],
    );

    // 1. fill (0..80, 0..80): top edge is painted (red left, blue right).
    assert_eq!(s.pixel(10, 5), Some(rgb(255, 0, 0)));
    assert_eq!(s.pixel(70, 5), Some(rgb(0, 0, 255)));

    // 2. contain (80..160, 0..80): 40x20 scaled to 80x40 centered at y=20..60.
    assert_eq!(s.pixel(100, 10), Some(Srgba::WHITE)); // top letterbox
    assert_eq!(s.pixel(100, 40), Some(rgb(255, 0, 0))); // red left half
    assert_eq!(s.pixel(140, 40), Some(rgb(0, 0, 255))); // blue right half
    assert_eq!(s.pixel(100, 70), Some(Srgba::WHITE)); // bottom letterbox

    // 3. contain + object-position: left top (160..240, 0..80): image sits at y=0..40!
    assert_eq!(s.pixel(180, 10), Some(rgb(255, 0, 0)));
    assert_eq!(s.pixel(220, 10), Some(rgb(0, 0, 255)));
    assert_eq!(s.pixel(180, 50), Some(Srgba::WHITE));

    // 4. cover (0..80, 80..160): scaled to 160x80 centered -> fills 0..80, 80..160
    //    AND clips cleanly at x=80 (does not bleed into #none's white margin at x=85, y=90).
    assert_eq!(s.pixel(10, 90), Some(rgb(255, 0, 0)));
    assert_eq!(s.pixel(70, 90), Some(rgb(0, 0, 255)));
    assert_eq!(s.pixel(85, 90), Some(Srgba::WHITE));

    // 5. none (80..160, 80..160): natural 40x20 centered at x=100..140, y=110..130.
    assert_eq!(s.pixel(90, 120), Some(Srgba::WHITE));
    assert_eq!(s.pixel(110, 120), Some(rgb(255, 0, 0)));
    assert_eq!(s.pixel(130, 120), Some(rgb(0, 0, 255)));
    assert_eq!(s.pixel(150, 120), Some(Srgba::WHITE));

    // 6. scale-down in 80x80 (160..240, 80..160) behaves like `none` (40x20 centered).
    assert_eq!(s.pixel(170, 120), Some(Srgba::WHITE));
    assert_eq!(s.pixel(190, 120), Some(rgb(255, 0, 0)));

    // 7. scale-down in 20x20 (240..260, 0..20) behaves like `contain` (20x10 at y=5..15).
    assert_eq!(s.pixel(245, 2), Some(Srgba::WHITE));
    assert_eq!(s.pixel(245, 10), Some(rgb(255, 0, 0)));
    assert_eq!(s.pixel(255, 10), Some(rgb(0, 0, 255)));
    assert_eq!(s.pixel(245, 18), Some(Srgba::WHITE));
}

#[test]
fn image_rendering_pixelated_is_nearest_neighbor_while_auto_is_bilinear() {
    // 2×1 image: pixel 0 is pure red, pixel 1 is pure blue.
    let two_px = Arc::new(Image::new(2, 1, vec![255, 0, 0, 255, 0, 0, 255, 255]).unwrap());
    let html = "<div class='pix'><img id='p' /></div><img id='a' />";
    let css = format!(
        "{RESET}\
         .pix {{ image-rendering: pixelated; }}\
         img {{ display: block; width: 20px; height: 10px; }}\
         #a {{ image-rendering: auto; }}"
    );
    let s = render_img(
        html,
        &css,
        20.0,
        20.0,
        &[("p", Arc::clone(&two_px)), ("a", Arc::clone(&two_px))],
    );

    // #p inherits `image-rendering: pixelated` -> crisp step with ZERO purple pixels.
    for x in 0..10 {
        assert_eq!(
            s.pixel(x, 5),
            Some(rgb(255, 0, 0)),
            "pixelated left half x={x} must be pure red"
        );
    }
    for x in 10..20 {
        assert_eq!(
            s.pixel(x, 5),
            Some(rgb(0, 0, 255)),
            "pixelated right half x={x} must be pure blue"
        );
    }

    // #a has `image-rendering: auto` -> bilinear interpolation creates purple transition pixels.
    let mut blended_count = 0usize;
    for x in 0..20 {
        let p = s.pixel(x, 15).unwrap();
        if p.r > 10 && p.b > 10 {
            blended_count += 1;
        }
    }
    assert!(
        blended_count >= 4,
        "expected bilinear transition pixels for image-rendering: auto, got {blended_count}"
    );
}

// ---------------------------------------------------------------------------
// Unified animated GIF, WebP, and APNG playback
// ---------------------------------------------------------------------------

fn crc32(kind: &[u8], data: &[u8]) -> u32 {
    let mut c = 0xffff_ffffu32;
    for &b in kind.iter().chain(data) {
        c ^= u32::from(b);
        for _ in 0..8 {
            c = if (c & 1) != 0 {
                0xedb8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
    }
    c ^ 0xffff_ffff
}

fn adler32(data: &[u8]) -> u32 {
    let (mut s1, mut s2) = (1u32, 0u32);
    for &b in data {
        s1 = (s1 + u32::from(b)) % 65_521;
        s2 = (s2 + s1) % 65_521;
    }
    (s2 << 16) | s1
}

fn zlib_store(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len() + 11);
    out.extend_from_slice(&[0x78, 0x01, 0x01]);
    let len = raw.len() as u16;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&(!len).to_le_bytes());
    out.extend_from_slice(raw);
    out.extend_from_slice(&adler32(raw).to_be_bytes());
    out
}

fn push_png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
    out.extend_from_slice(&crc32(kind, body).to_be_bytes());
}

fn build_two_frame_apng(num_plays: u32, d0_ms: u16, d1_ms: u16) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    // 1x1 RGBA8
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&1u32.to_be_bytes());
    ihdr.extend_from_slice(&1u32.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    push_png_chunk(&mut out, b"IHDR", &ihdr);

    let mut actl = Vec::new();
    actl.extend_from_slice(&2u32.to_be_bytes());
    actl.extend_from_slice(&num_plays.to_be_bytes());
    push_png_chunk(&mut out, b"acTL", &actl);

    let fctl = |seq: u32, delay_ms: u16| {
        let mut b = Vec::with_capacity(26);
        b.extend_from_slice(&seq.to_be_bytes());
        b.extend_from_slice(&1u32.to_be_bytes());
        b.extend_from_slice(&1u32.to_be_bytes());
        b.extend_from_slice(&0u32.to_be_bytes());
        b.extend_from_slice(&0u32.to_be_bytes());
        b.extend_from_slice(&delay_ms.to_be_bytes());
        b.extend_from_slice(&1000u16.to_be_bytes());
        b.push(0); // dispose None
        b.push(0); // blend Source
        b
    };

    // Frame 0: red
    push_png_chunk(&mut out, b"fcTL", &fctl(0, d0_ms));
    push_png_chunk(&mut out, b"IDAT", &zlib_store(&[0, 255, 0, 0, 255]));

    // Frame 1: blue
    push_png_chunk(&mut out, b"fcTL", &fctl(1, d1_ms));
    let mut fdat = 2u32.to_be_bytes().to_vec();
    fdat.extend_from_slice(&zlib_store(&[0, 0, 0, 255, 255]));
    push_png_chunk(&mut out, b"fdAT", &fdat);

    push_png_chunk(&mut out, b"IEND", &[]);
    out
}

#[test]
fn unified_animated_gif_webp_and_apng_playback_respects_delays_and_loops() {
    let cancel = CancellationToken::default();
    let limits = DecodeLimits::default();

    // 1. Animated GIF
    let gif_bytes = include_bytes!("../../rustic-codecs/tests/images/animated-disposal-0.gif");
    let gif_anim = decode_animated_image(gif_bytes, limits, &cancel).expect("animated GIF");
    assert!(gif_anim.frames.len() >= 2, "GIF must have multiple frames");
    let first_gif = gif_anim.frame_at(0).unwrap();
    assert_eq!(first_gif, &gif_anim.frames[0]);
    let d0 = u64::from(gif_anim.frames[0].delay_ms.max(1));
    assert_eq!(gif_anim.frame_at(d0), Some(&gif_anim.frames[1]));

    // 2. Animated WebP
    let webp_bytes = include_bytes!("../../rustic-codecs/tests/images/animated-lossless.webp");
    let webp_anim = decode_animated_image(webp_bytes, limits, &cancel).expect("animated WebP");
    assert!(
        webp_anim.frames.len() >= 2,
        "WebP must have multiple frames"
    );
    let webp_d0 = if webp_anim.frames[0].delay_ms == 0 {
        100
    } else {
        u64::from(webp_anim.frames[0].delay_ms)
    };
    assert_eq!(webp_anim.frame_at(0), Some(&webp_anim.frames[0]));
    assert_eq!(webp_anim.frame_at(webp_d0), Some(&webp_anim.frames[1]));

    // 3. Animated APNG — infinite loop (num_plays = 0), delays 50ms + 150ms = 200ms cycle
    let apng_inf = decode_animated_image(&build_two_frame_apng(0, 50, 150), limits, &cancel)
        .expect("infinite APNG");
    assert_eq!(apng_inf.frames.len(), 2);
    assert_eq!(apng_inf.loop_count, 0);
    assert_eq!(apng_inf.total_duration_ms(), 200);
    assert_eq!(
        apng_inf.frame_at(0).unwrap().image.pixels,
        vec![255, 0, 0, 255]
    );
    assert_eq!(
        apng_inf.frame_at(49).unwrap().image.pixels,
        vec![255, 0, 0, 255]
    );
    assert_eq!(
        apng_inf.frame_at(50).unwrap().image.pixels,
        vec![0, 0, 255, 255]
    );
    assert_eq!(
        apng_inf.frame_at(199).unwrap().image.pixels,
        vec![0, 0, 255, 255]
    );
    // Wraps cleanly back to frame 0 on cycle 2 and cycle 10!
    assert_eq!(
        apng_inf.frame_at(200).unwrap().image.pixels,
        vec![255, 0, 0, 255]
    );
    assert_eq!(
        apng_inf.frame_at(2050).unwrap().image.pixels,
        vec![0, 0, 255, 255]
    );

    // 4. Animated APNG — finite loop_count = 2 (stops on final frame at >= 400ms)
    let apng_fin = decode_animated_image(&build_two_frame_apng(2, 50, 150), limits, &cancel)
        .expect("finite APNG");
    assert_eq!(apng_fin.loop_count, 2);
    assert_eq!(
        apng_fin.frame_at(210).unwrap().image.pixels,
        vec![255, 0, 0, 255]
    );
    assert_eq!(
        apng_fin.frame_at(400).unwrap().image.pixels,
        vec![0, 0, 255, 255]
    );
    assert_eq!(
        apng_fin.frame_at(10_000).unwrap().image.pixels,
        vec![0, 0, 255, 255]
    );
}
