//! HTML Canvas 2D text shaping, CSS font/letter-spacing parsing, `TextMetrics`,
//! and glyph outline extraction via `rustic-text`.

use std::sync::{Arc, OnceLock};

use rustic_css::{
    CssParser, DeclaredValue, FamilyName, FontSize, FontSizeKeyword, FontStretch, FontStyle,
    FontVariantCaps, FontWeight, Length, LengthPercentage, LengthUnit, PropertyId, PropertyName,
    PropertyValue, Spacing, parse_declaration,
};
use rustic_text::shape::{ShapeOptions, ShapedCluster, shape};
use rustic_text::{
    FaceQuery, FaceStyle, FamilyRef, FeatureSetting, FontDatabase, OutlinePoint, Variations,
};

use super::CanvasError;
use super::path::CanvasPath;
use super::state::{CanvasFont, DrawState, TextAlign, TextBaseline, TextDirection};

/// Full HTML Canvas 2D `TextMetrics` snapshot returned by `measure_text`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TextMetrics {
    /// Total advance width of the text in CSS pixels.
    pub width: f64,
    /// Distance leftward from the alignment point to the left ink edge.
    pub actual_bounding_box_left: f64,
    /// Distance rightward from the alignment point to the right ink edge.
    pub actual_bounding_box_right: f64,
    /// Distance upward from the active `textBaseline` to the font ascent box top.
    pub font_bounding_box_ascent: f64,
    /// Distance downward from the active `textBaseline` to the font descent box bottom.
    pub font_bounding_box_descent: f64,
    /// Distance upward from the active `textBaseline` to the top of the actual glyph ink.
    pub actual_bounding_box_ascent: f64,
    /// Distance downward from the active `textBaseline` to the bottom of the actual glyph ink.
    pub actual_bounding_box_descent: f64,
    /// Distance upward from the active `textBaseline` to the top of the em square.
    pub em_height_ascent: f64,
    /// Distance downward from the active `textBaseline` to the bottom of the em square.
    pub em_height_descent: f64,
    /// Distance upward from the active `textBaseline` to the hanging baseline.
    pub hanging_baseline: f64,
    /// Distance upward from the active `textBaseline` to the alphabetic baseline.
    pub alphabetic_baseline: f64,
    /// Distance upward from the active `textBaseline` to the ideographic baseline.
    pub ideographic_baseline: f64,
}

/// Shared default font database populated with Rustic's bundled CC0 test fonts.
pub fn default_font_database() -> Arc<FontDatabase> {
    static DEFAULT_FONTS: OnceLock<Arc<FontDatabase>> = OnceLock::new();
    Arc::clone(DEFAULT_FONTS.get_or_init(|| Arc::new(rustic_text::bundled::test_database())))
}

/// Parse a CSS `font` shorthand string for HTML Canvas 2D `ctx.font`.
///
/// Rejects CSS-wide keywords (`inherit`, `initial`, `unset`, `revert`),
/// `!important`, `var(...)`, and invalid font shorthand syntax per HTML Canvas 2D.
pub fn parse_canvas_font(input: &str) -> Option<CanvasFont> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parser = CssParser::default();
    let parsed = parser.declaration(&format!("font: {trimmed}")).ok()?;
    let decl = parsed.value?;
    if decl.important {
        return None;
    }
    let longhands = parse_declaration(&decl).ok()?;

    let mut italic = false;
    let mut oblique = false;
    let mut small_caps = false;
    let mut weight = 400.0_f64;
    let mut stretch = 100.0_f64;
    let mut size_px: Option<f64> = None;
    let mut families: Option<Vec<String>> = None;

    for prop in longhands {
        let PropertyName::Longhand(id) = prop.property else {
            return None;
        };
        let DeclaredValue::Value(val) = prop.value else {
            // Reject CSS-wide keywords (inherit/initial/unset/revert) and unparsed var().
            return None;
        };
        match (id, val) {
            (PropertyId::FontStyle, PropertyValue::FontStyle(style)) => match style {
                FontStyle::Normal => {
                    italic = false;
                    oblique = false;
                }
                FontStyle::Italic => {
                    italic = true;
                    oblique = false;
                }
                FontStyle::Oblique => {
                    italic = false;
                    oblique = true;
                }
            },
            (PropertyId::FontVariantCaps, PropertyValue::FontVariantCaps(caps)) => {
                small_caps = caps == FontVariantCaps::SmallCaps;
            }
            (PropertyId::FontWeight, PropertyValue::FontWeight(w)) => {
                weight = match w {
                    FontWeight::Normal => 400.0,
                    FontWeight::Bold | FontWeight::Bolder => 700.0,
                    FontWeight::Lighter => 100.0,
                    FontWeight::Number(n) if n.is_finite() => n.clamp(1.0, 1000.0),
                    FontWeight::Number(_) => return None,
                };
            }
            (PropertyId::FontStretch, PropertyValue::FontStretch(s)) => {
                stretch = match s {
                    FontStretch::Keyword(k) => k.percentage(),
                    FontStretch::Percentage(p) if p.is_finite() && p >= 0.0 => p,
                    FontStretch::Percentage(_) => return None,
                };
            }
            (PropertyId::FontSize, PropertyValue::FontSize(sz)) => {
                size_px = Some(resolve_font_size(&sz)?);
            }
            (PropertyId::FontFamily, PropertyValue::FontFamily(fams)) => {
                if fams.is_empty() {
                    return None;
                }
                let mut list = Vec::with_capacity(fams.len());
                for f in fams {
                    match f {
                        FamilyName::Named(name) => list.push(name),
                        FamilyName::Generic(g) => list.push(g.name().to_owned()),
                    }
                }
                families = Some(list);
            }
            (PropertyId::LineHeight, _) => {}
            _ => return None,
        }
    }

    let size_px = size_px?;
    let families = families?;
    if !size_px.is_finite() || size_px < 0.0 {
        return None;
    }

    let serialized = serialize_canvas_font(italic, oblique, small_caps, weight, size_px, &families);
    Some(CanvasFont {
        size_px,
        weight,
        italic,
        oblique,
        small_caps,
        stretch,
        families,
        serialized,
    })
}

/// Parse a CSS `<length>` string for HTML Canvas 2D `ctx.letterSpacing`.
///
/// Relative font units (`em`, `ex`, `ch`, `cap`, `ic`, `lh`) resolve against
/// `font_size_px`; root units (`rem`, `rex`, etc.) resolve against `10.0` px.
pub fn parse_letter_spacing(input: &str, font_size_px: f64) -> Option<f64> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parser = CssParser::default();
    let parsed = parser
        .declaration(&format!("letter-spacing: {trimmed}"))
        .ok()?;
    let decl = parsed.value?;
    if decl.important {
        return None;
    }
    let longhands = parse_declaration(&decl).ok()?;
    let [prop] = longhands.as_slice() else {
        return None;
    };
    let DeclaredValue::Value(PropertyValue::Spacing(Spacing::LengthPercentage(
        LengthPercentage::Length(len),
    ))) = &prop.value
    else {
        return None;
    };
    let px = resolve_length(*len, font_size_px, 10.0)?;
    px.is_finite().then_some(px)
}

fn resolve_font_size(size: &FontSize) -> Option<f64> {
    const BASE_PX: f64 = 10.0;
    const MEDIUM_PX: f64 = 16.0;
    let px = match size {
        FontSize::Keyword(k) => match k {
            FontSizeKeyword::XxSmall => MEDIUM_PX * 3.0 / 5.0,
            FontSizeKeyword::XSmall => MEDIUM_PX * 3.0 / 4.0,
            FontSizeKeyword::Small => MEDIUM_PX * 8.0 / 9.0,
            FontSizeKeyword::Medium => MEDIUM_PX,
            FontSizeKeyword::Large => MEDIUM_PX * 6.0 / 5.0,
            FontSizeKeyword::XLarge => MEDIUM_PX * 3.0 / 2.0,
            FontSizeKeyword::XxLarge => MEDIUM_PX * 2.0,
            FontSizeKeyword::XxxLarge => MEDIUM_PX * 3.0,
            FontSizeKeyword::Larger => BASE_PX * 1.2,
            FontSizeKeyword::Smaller => BASE_PX / 1.2,
        },
        FontSize::LengthPercentage(lp) => match lp {
            LengthPercentage::Length(len) => resolve_length(*len, BASE_PX, BASE_PX)?,
            LengthPercentage::Percentage(p) => (p / 100.0) * BASE_PX,
            LengthPercentage::Calc(_) => return None,
        },
    };
    (px.is_finite() && px >= 0.0).then_some(px)
}

fn resolve_length(len: Length, em_px: f64, rem_px: f64) -> Option<f64> {
    if let Some(abs) = len.to_px() {
        return abs.is_finite().then_some(abs);
    }
    let v = match len.unit {
        LengthUnit::Em => len.value * em_px,
        LengthUnit::Rem => len.value * rem_px,
        LengthUnit::Ex | LengthUnit::Ch => len.value * em_px * 0.5,
        LengthUnit::Rex | LengthUnit::Rch => len.value * rem_px * 0.5,
        LengthUnit::Cap => len.value * em_px * 0.7,
        LengthUnit::Rcap => len.value * rem_px * 0.7,
        LengthUnit::Ic | LengthUnit::Lh => len.value * em_px,
        LengthUnit::Ric | LengthUnit::Rlh => len.value * rem_px,
        _ => return None,
    };
    v.is_finite().then_some(v)
}

fn serialize_canvas_font(
    italic: bool,
    oblique: bool,
    small_caps: bool,
    weight: f64,
    size_px: f64,
    families: &[String],
) -> String {
    let mut parts = Vec::new();
    if italic {
        parts.push("italic".to_owned());
    } else if oblique {
        parts.push("oblique".to_owned());
    }
    if small_caps {
        parts.push("small-caps".to_owned());
    }
    if (weight - 400.0).abs() > 0.5 {
        if (weight - 700.0).abs() < 0.5 {
            parts.push("bold".to_owned());
        } else {
            parts.push(format!("{}", weight.round() as i64));
        }
    }
    if (size_px.fract()).abs() < 1e-6 {
        parts.push(format!("{}px", size_px.round() as i64));
    } else {
        parts.push(format!("{size_px}px"));
    }
    let family_list: Vec<String> = families
        .iter()
        .map(|f| {
            if rustic_text::bundled::GENERIC_FAMILIES.contains(&f.as_str())
                || (!f.is_empty()
                    && f.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
            {
                f.clone()
            } else {
                let escaped = f.replace('\\', "\\\\").replace('"', "\\\"");
                format!("\"{escaped}\"")
            }
        })
        .collect();
    parts.push(family_list.join(", "));
    parts.join(" ")
}

struct FontBoxMetrics {
    ascent: f64,
    descent: f64,
    em_ascent: f64,
    em_descent: f64,
    hanging: f64,
    ideographic: f64,
}

impl FontBoxMetrics {
    fn from_face_or_fallback(fonts: &FontDatabase, chain: &[usize], size_px: f64) -> Self {
        if let Some(face) = chain.first().and_then(|&idx| fonts.face(idx)) {
            let m = face.metrics();
            let upm = f64::from(m.units_per_em.max(1));
            let scale = size_px / upm;
            let ascent = f64::from(m.ascent.max(0)) * scale;
            let descent = f64::from((-m.descent).max(0)) * scale;
            let total = ascent + descent;
            let (em_ascent, em_descent) = if total > 0.0 {
                (size_px * (ascent / total), size_px * (descent / total))
            } else {
                (size_px * 0.8, size_px * 0.2)
            };
            Self {
                ascent,
                descent,
                em_ascent,
                em_descent,
                hanging: ascent * 0.8,
                ideographic: -descent,
            }
        } else {
            let ascent = size_px * 0.8;
            let descent = size_px * 0.2;
            Self {
                ascent,
                descent,
                em_ascent: ascent,
                em_descent: descent,
                hanging: ascent * 0.8,
                ideographic: -descent,
            }
        }
    }

    /// Vertical offset in Canvas y-down coordinates from the requested `y` to the
    /// alphabetic baseline. Positive means the alphabetic baseline lies below `y`.
    fn baseline_y_offset(&self, baseline: TextBaseline) -> f64 {
        match baseline {
            TextBaseline::Alphabetic => 0.0,
            TextBaseline::Top => self.em_ascent,
            TextBaseline::Hanging => self.hanging,
            TextBaseline::Middle => (self.em_ascent - self.em_descent) * 0.5,
            TextBaseline::Ideographic => self.ideographic,
            TextBaseline::Bottom => -self.em_descent,
        }
    }
}

fn build_fallback_chain(fonts: &FontDatabase, font: &CanvasFont) -> Vec<usize> {
    let query = FaceQuery {
        weight: font.weight,
        style: if font.italic {
            FaceStyle::Italic
        } else if font.oblique {
            FaceStyle::Oblique
        } else {
            FaceStyle::Normal
        },
        stretch: font.stretch,
    };
    fonts.fallback_chain(
        font.families.iter().map(|f| {
            if rustic_text::bundled::GENERIC_FAMILIES.contains(&f.as_str()) {
                FamilyRef::Generic(f)
            } else {
                FamilyRef::Named(f)
            }
        }),
        &query,
    )
}

fn shape_canvas_text(
    fonts: &FontDatabase,
    state: &DrawState,
    text: &str,
) -> (Vec<usize>, Vec<ShapedCluster>) {
    let chain = build_fallback_chain(fonts, &state.font);
    if text.is_empty() || state.font.size_px <= 0.0 || chain.is_empty() {
        return (chain, Vec::new());
    }
    let chars: Vec<char> = text.chars().collect();
    let smcp = [FeatureSetting {
        tag: *b"smcp",
        value: 1,
    }];
    let features: &[FeatureSetting] = if state.font.small_caps { &smcp } else { &[] };
    let variations = Variations {
        weight: Some(state.font.weight),
        stretch: Some(state.font.stretch),
        ..Variations::default()
    };
    let options = ShapeOptions {
        size: state.font.size_px,
        rtl: state.direction == TextDirection::Rtl,
        letter_spacing: state.letter_spacing,
        word_spacing: 0.0,
        vertical: false,
        variations,
        features,
    };
    let clusters = shape(fonts, &chain, &chars, &options).unwrap_or_default();
    (chain, clusters)
}

fn alignment_offset(align: TextAlign, direction: TextDirection, width: f64) -> f64 {
    let rtl = direction == TextDirection::Rtl;
    match align {
        TextAlign::Left => 0.0,
        TextAlign::Right => -width,
        TextAlign::Center => -width * 0.5,
        TextAlign::Start => {
            if rtl {
                -width
            } else {
                0.0
            }
        }
        TextAlign::End => {
            if rtl {
                0.0
            } else {
                -width
            }
        }
    }
}

/// Measure `text` using `fonts` and the text properties in `state`, returning
/// full HTML Canvas 2D [`TextMetrics`].
pub(crate) fn measure_text_impl(
    fonts: &FontDatabase,
    state: &DrawState,
    text: &str,
) -> TextMetrics {
    let (chain, clusters) = shape_canvas_text(fonts, state, text);
    let box_metrics = FontBoxMetrics::from_face_or_fallback(fonts, &chain, state.font.size_px);
    let baseline_y = box_metrics.baseline_y_offset(state.text_baseline);

    let mut total_advance = 0.0_f64;
    let mut ink_min_x = f64::INFINITY;
    let mut ink_max_x = f64::NEG_INFINITY;
    let mut ink_min_y = f64::INFINITY; // font y-up: minimum (below baseline is negative)
    let mut ink_max_y = f64::NEG_INFINITY; // font y-up: maximum (above baseline is positive)

    if !clusters.is_empty() {
        let mut pen_x = 0.0_f64;
        for cluster in &clusters {
            if let Some(face) = fonts.face(cluster.face) {
                let scale = state.font.size_px / f64::from(face.units_per_em().max(1));
                let mut gx = pen_x;
                for glyph in &cluster.glyphs {
                    if let Ok(outline) = face.outline_at(glyph.glyph, &cluster.coords) {
                        if let Some(bounds) = outline.bounds() {
                            let ox = gx + glyph.x_offset;
                            let oy = glyph.y_offset;
                            ink_min_x = ink_min_x.min(ox + bounds.x_min * scale);
                            ink_max_x = ink_max_x.max(ox + bounds.x_max * scale);
                            ink_min_y = ink_min_y.min(oy + bounds.y_min * scale);
                            ink_max_y = ink_max_y.max(oy + bounds.y_max * scale);
                        }
                    }
                    gx += glyph.advance;
                }
            }
            pen_x += cluster.advance;
        }
        total_advance = pen_x;
    } else if !text.is_empty() && state.font.size_px > 0.0 && chain.is_empty() {
        // Fallback metric estimation when the caller provides an empty FontDatabase.
        let count = text.chars().count();
        let char_w = state.font.size_px * 0.5;
        total_advance =
            count as f64 * char_w + (count.saturating_sub(1) as f64) * state.letter_spacing;
        ink_min_x = 0.0;
        ink_max_x = total_advance;
        ink_min_y = 0.0;
        ink_max_y = box_metrics.ascent * 0.8;
    }

    let align_x = alignment_offset(state.text_align, state.direction, total_advance);
    let (actual_left, actual_right, actual_ascent, actual_descent) =
        if ink_min_x.is_finite() && ink_max_x.is_finite() {
            let left = -(align_x + ink_min_x);
            let right = align_x + ink_max_x;
            let ascent = ink_max_y - baseline_y;
            let descent = -ink_min_y + baseline_y;
            (left, right, ascent, descent)
        } else {
            (0.0, 0.0, 0.0, 0.0)
        };

    TextMetrics {
        width: total_advance,
        actual_bounding_box_left: actual_left,
        actual_bounding_box_right: actual_right,
        font_bounding_box_ascent: box_metrics.ascent - baseline_y,
        font_bounding_box_descent: box_metrics.descent + baseline_y,
        actual_bounding_box_ascent: actual_ascent,
        actual_bounding_box_descent: actual_descent,
        em_height_ascent: box_metrics.em_ascent - baseline_y,
        em_height_descent: box_metrics.em_descent + baseline_y,
        hanging_baseline: box_metrics.hanging - baseline_y,
        alphabetic_baseline: -baseline_y,
        ideographic_baseline: box_metrics.ideographic - baseline_y,
    }
}

/// Shape `text` and build its user-space vector [`CanvasPath`] anchored at `(x, y)`
/// with alignment, baseline, direction, letter spacing and optional `max_width`
/// horizontal compression.
pub(crate) fn build_text_path(
    fonts: &FontDatabase,
    state: &DrawState,
    text: &str,
    x: f64,
    y: f64,
    max_width: Option<f64>,
    max_points: usize,
) -> Result<Option<CanvasPath>, CanvasError> {
    if !(x.is_finite() && y.is_finite()) || text.is_empty() || state.font.size_px <= 0.0 {
        return Ok(None);
    }
    if let Some(mw) = max_width {
        if !mw.is_finite() || mw <= 0.0 {
            return Ok(None);
        }
    }

    let (chain, clusters) = shape_canvas_text(fonts, state, text);
    if clusters.is_empty() {
        return Ok(None);
    }
    let box_metrics = FontBoxMetrics::from_face_or_fallback(fonts, &chain, state.font.size_px);
    let baseline_y = y + box_metrics.baseline_y_offset(state.text_baseline);

    let natural_width: f64 = clusters.iter().map(|c| c.advance).sum();
    let (scale_x, rendered_width) = match max_width {
        Some(mw) if natural_width > mw && natural_width > 0.0 => (mw / natural_width, mw),
        _ => (1.0, natural_width),
    };
    let start_x = x + alignment_offset(state.text_align, state.direction, rendered_width);

    let mut path = CanvasPath::new();
    let mut point_budget = 0usize;
    let mut pen_x = 0.0_f64;

    for cluster in &clusters {
        if let Some(face) = fonts.face(cluster.face) {
            let scale = state.font.size_px / f64::from(face.units_per_em().max(1));
            let mut gx = pen_x;
            for glyph in &cluster.glyphs {
                if let Ok(outline) = face.outline_at(glyph.glyph, &cluster.coords) {
                    let origin_x = gx + glyph.x_offset;
                    let origin_y = glyph.y_offset;
                    for contour in outline.contours() {
                        append_glyph_contour(
                            &mut path,
                            contour,
                            scale,
                            scale_x,
                            start_x,
                            origin_x,
                            baseline_y - origin_y,
                            &mut point_budget,
                            max_points,
                        )?;
                    }
                }
                gx += glyph.advance;
            }
        }
        pen_x += cluster.advance;
    }

    if path.is_empty() {
        Ok(None)
    } else {
        Ok(Some(path))
    }
}

/// Convert a closed TrueType quadratic contour (font units, y-up) into exact
/// `move_to`/`line_to`/`quadratic_curve_to`/`close_path` commands on `path`.
#[allow(
    clippy::too_many_arguments,
    reason = "glyph contour placement requires path, contour, scale, horizontal compression, origin and budget"
)]
fn append_glyph_contour(
    path: &mut CanvasPath,
    contour: &[OutlinePoint],
    scale: f64,
    scale_x: f64,
    start_x: f64,
    origin_x: f64,
    baseline_y: f64,
    point_budget: &mut usize,
    max_points: usize,
) -> Result<(), CanvasError> {
    let n = contour.len();
    if n == 0 {
        return Ok(());
    }
    *point_budget = point_budget.checked_add(n).ok_or(CanvasError::PointLimit)?;
    if *point_budget > max_points {
        return Err(CanvasError::PointLimit);
    }

    let map = |p: &OutlinePoint| {
        let ux = start_x + (origin_x + p.x * scale) * scale_x;
        let uy = baseline_y - p.y * scale;
        (ux, uy)
    };
    let mid = |a: (f64, f64), b: (f64, f64)| ((a.0 + b.0) * 0.5, (a.1 + b.1) * 0.5);

    let start_index = contour.iter().position(|p| p.on_curve);
    let start = match start_index {
        Some(i) => map(&contour[i]),
        None => mid(map(&contour[0]), map(&contour[n - 1])),
    };
    let first = start_index.map_or(0, |i| i + 1);

    path.move_to(start.0, start.1);
    let mut control: Option<(f64, f64)> = None;

    for k in 0..n {
        let pt = &contour[(first + k) % n];
        let p = map(pt);
        match (pt.on_curve, control) {
            (true, None) => {
                path.line_to(p.0, p.1);
            }
            (true, Some(c)) => {
                path.quadratic_curve_to(c.0, c.1, p.0, p.1);
                control = None;
            }
            (false, None) => {
                control = Some(p);
            }
            (false, Some(c)) => {
                let m = mid(c, p);
                path.quadratic_curve_to(c.0, c.1, m.0, m.1);
                control = Some(p);
            }
        }
    }
    if let Some(c) = control {
        path.quadratic_curve_to(c.0, c.1, start.0, start.1);
    }
    path.close_path();
    Ok(())
}
