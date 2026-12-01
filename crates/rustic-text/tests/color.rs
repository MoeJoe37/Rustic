//! Color glyphs (`text.color`, M9): `COLR` v0 and v1 paint graphs become
//! bounded drawing operations with `CPAL` colors resolved.
//!
//! Fixture: fonts/color/RusticColorTest.ttf (tools/generate_color_fonts.py).

use rustic_text::{
    ColorBrush, ColorComposite, ColorExtend, ColorOp, Coords, Face, FontLimits, Outline,
};

const COLOR: &[u8] = include_bytes!("fonts/color/RusticColorTest.ttf");
const RED: [u8; 4] = [255, 0, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];
const INK: [u8; 4] = [10, 20, 30, 255];

fn face() -> Face {
    Face::parse(COLOR.to_vec(), &FontLimits::default()).unwrap()
}

fn ops(c: char) -> Vec<ColorOp> {
    let face = face();
    let palette = face.palettes()[0].colors.clone();
    face.color_glyph(
        face.glyph_index(c).unwrap(),
        &Coords::DEFAULT,
        &palette,
        INK,
    )
    .unwrap()
    .unwrap()
}

fn bounds(o: &Outline) -> (f64, f64, f64, f64) {
    let b = o.bounds().unwrap();
    (b.x_min, b.y_min, b.x_max, b.y_max)
}

#[test]
fn palettes_carry_colors_and_background_flags() {
    let palettes = face().palettes();
    assert_eq!(palettes.len(), 3);
    assert_eq!(palettes[0].colors, vec![RED, BLUE, [0, 255, 0, 255]]);
    assert!(!palettes[0].light && !palettes[0].dark);
    assert!(palettes[1].dark && !palettes[1].light);
    assert!(palettes[2].light && !palettes[2].dark);
}

#[test]
fn colr_v0_layers_fill_each_glyph_in_its_palette_color() {
    let face = face();
    assert!(face.has_color_glyph(face.glyph_index('A').unwrap()));
    assert!(!face.has_color_glyph(rustic_text::GlyphId(0)));
    let ops = ops('A');
    assert_eq!(ops.len(), 6, "{ops:?}");
    let ColorOp::PushClip(sq) = &ops[0] else {
        panic!("{ops:?}")
    };
    assert_eq!(bounds(sq), (50.0, 0.0, 850.0, 800.0));
    assert!(matches!(&ops[1], ColorOp::Fill { brush: ColorBrush::Solid(c), .. } if *c == RED));
    assert_eq!(ops[2], ColorOp::PopClip);
    let ColorOp::PushClip(dot) = &ops[3] else {
        panic!("{ops:?}")
    };
    assert_eq!(bounds(dot), (300.0, 200.0, 700.0, 600.0));
    assert!(matches!(&ops[4], ColorOp::Fill { brush: ColorBrush::Solid(c), .. } if *c == BLUE));
}

#[test]
fn colr_v1_gradients_keep_their_geometry_and_color_lines() {
    let fill = |c| {
        ops(c)
            .into_iter()
            .find_map(|op| match op {
                ColorOp::Fill { brush, .. } => Some(brush),
                _ => None,
            })
            .unwrap()
    };
    match fill('B') {
        ColorBrush::Linear {
            p0,
            p1,
            stops,
            extend,
        } => {
            assert_eq!((p0, p1), ((100.0, 0.0), (900.0, 0.0)));
            assert_eq!(extend, ColorExtend::Pad);
            assert_eq!(stops.len(), 2);
            assert_eq!((stops[0].color, stops[1].color), (RED, BLUE));
            // Halfway, premultiplied: a dark purple.
            assert_eq!(
                ColorBrush::color_at(&stops, extend, 0.5),
                [128, 0, 128, 255]
            );
        }
        other => panic!("{other:?}"),
    }
    match fill('C') {
        ColorBrush::Radial { c0, r0, c1, r1, .. } => {
            assert_eq!(
                (c0, r0, c1, r1),
                ((500.0, 400.0), 0.0, (500.0, 400.0), 400.0)
            );
        }
        other => panic!("{other:?}"),
    }
    match fill('D') {
        ColorBrush::Sweep {
            center, start, end, ..
        } => {
            assert_eq!(center, (500.0, 400.0));
            assert_eq!((start, end), (0.0, 360.0));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn foreground_composites_and_transforms() {
    // Entry 0xFFFF is the text color.
    assert!(
        ops('F')
            .iter()
            .any(|op| matches!(op, ColorOp::Fill { brush: ColorBrush::Solid(c), .. } if *c == INK))
    );
    // A multiply composite opens a layer in that mode.
    assert!(ops('E').contains(&ColorOp::PushLayer(ColorComposite::Blend("multiply"))));
    let e = ops('E');
    let layers = e
        .iter()
        .filter(|op| matches!(op, ColorOp::PushLayer(_)))
        .count();
    let ends = e.iter().filter(|op| **op == ColorOp::PopLayer).count();
    assert_eq!(layers, ends);
    // PaintTranslate moves the clip glyph.
    let g = ops('G');
    let clip = g
        .iter()
        .find_map(|op| match op {
            ColorOp::PushClip(o) if o.bounds().unwrap().x_max > 800.0 => Some(o),
            _ => None,
        })
        .unwrap_or_else(|| panic!("{g:?}"));
    assert_eq!(bounds(clip), (500.0, 200.0, 900.0, 600.0));
}

#[test]
fn glyphs_without_color_have_none() {
    let face = face();
    let space = face.glyph_index(' ').unwrap();
    assert_eq!(
        face.color_glyph(space, &Coords::DEFAULT, &[], INK).unwrap(),
        None
    );
}

#[test]
fn svg_glyph_documents_are_found_by_glyph_and_gzip_decoded() {
    let face = face();
    let glyph = |c| face.glyph_index(c).unwrap();
    assert!(!face.has_svg_glyph(glyph('A')));
    let (h, i) = (glyph('H'), glyph('I'));
    assert!(face.has_svg_glyph(h) && face.has_svg_glyph(i));
    assert!(!face.has_color_glyph(h));
    let plain = face
        .svg_document(face.svg_glyph_document(h).unwrap())
        .unwrap();
    let text = String::from_utf8(plain).unwrap();
    assert!(text.contains(&format!("id=\"glyph{}\"", h.0)), "{text}");
    // The second document is stored gzip-compressed.
    let compressed = face
        .svg_document(face.svg_glyph_document(i).unwrap())
        .unwrap();
    let text = String::from_utf8(compressed).unwrap();
    assert!(
        text.starts_with("<svg") && text.contains("evenodd"),
        "{text}"
    );
    assert!(face.svg_document(9).is_err());
}
