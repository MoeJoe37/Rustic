//! Resolution of CSS `clip-path: url(#id)` and `filter: url(#id)` against
//! inline SVG `<clipPath>` and `<filter>` elements in the document DOM.

use rustic_css::{Color, CssParser};
use rustic_dom::{Document, Element, NodeId, NodeKind};
use rustic_layout::CssRect;

use crate::color::{Srgba, srgba};
use crate::display::FilterOp;

/// Maximum DOM nodes visited while searching for a referenced SVG `#id`.
const MAX_DOM_VISIT: usize = 50_000;

/// Maximum child shapes collected from a `<clipPath>` element.
const MAX_CLIP_SHAPES: usize = 256;

/// Maximum vertices collected from one `<polygon>` element.
const MAX_POLYGON_POINTS: usize = 4096;

/// Maximum filter primitives collected from a `<filter>` element.
const MAX_FILTER_PRIMITIVES: usize = 32;

/// Number of line segments used to approximate an SVG circle or ellipse.
const ELLIPSE_SEGMENTS: usize = 64;

/// Extract the `#fragment` identifier from a CSS `url(...)` string.
fn fragment_id(url: &str) -> Option<&str> {
    let (_, frag) = url.split_once('#')?;
    (!frag.is_empty()).then_some(frag)
}

/// Look up an attribute value ASCII case-insensitively on an element.
fn attr_ci(el: &Element, name: &str) -> Option<String> {
    el.attributes()
        .iter()
        .find(|a| a.name().local().eq_ignore_ascii_case(name))
        .map(|a| String::from_utf16_lossy(a.value().as_units()))
}

/// Bounded iterative search for the first element with `id == target`.
fn find_element_by_id(document: &Document, target: &str) -> Option<NodeId> {
    let mut stack = vec![document.root()];
    let mut visited = 0usize;
    while let Some(node_id) = stack.pop() {
        visited += 1;
        if visited > MAX_DOM_VISIT {
            return None;
        }
        let Ok(node) = document.node(node_id) else {
            continue;
        };
        if let NodeKind::Element(el) = node.kind() {
            if attr_ci(el, "id").as_deref() == Some(target) {
                return Some(node_id);
            }
        }
        if let Ok(children) = document.children(node_id) {
            let kids: Vec<NodeId> = children.collect();
            for kid in kids.into_iter().rev() {
                stack.push(kid);
            }
        }
    }
    None
}

/// Parse a finite SVG number (optional trailing `px` or `%` stripped for simple coordinates).
fn parse_number(text: &str) -> Option<f64> {
    let trimmed = text.trim();
    let numeric = trimmed
        .strip_suffix("px")
        .or_else(|| trimmed.strip_suffix("PX"))
        .unwrap_or(trimmed)
        .trim();
    let v: f64 = numeric.parse().ok()?;
    v.is_finite().then_some(v)
}

/// Parse a coordinate that may be a percentage of `basis`.
fn parse_coord(text: &str, basis: f64) -> Option<f64> {
    let trimmed = text.trim();
    if let Some(pct) = trimmed.strip_suffix('%') {
        let v: f64 = pct.trim().parse().ok()?;
        let out = v / 100.0 * basis;
        return out.is_finite().then_some(out);
    }
    parse_number(trimmed)
}

/// Parse whitespace- and/or comma-separated finite numbers.
fn parse_number_list(text: &str, max_count: usize) -> Vec<f64> {
    let mut out = Vec::new();
    for token in text.split(|c: char| c.is_ascii_whitespace() || c == ',') {
        if token.is_empty() {
            continue;
        }
        if out.len() >= max_count {
            break;
        }
        if let Some(v) = parse_number(token) {
            out.push(v);
        }
    }
    out
}

fn ellipse_polygon(cx: f64, cy: f64, rx: f64, ry: f64) -> Vec<(f64, f64)> {
    let mut pts = Vec::with_capacity(ELLIPSE_SEGMENTS);
    let step = std::f64::consts::TAU / ELLIPSE_SEGMENTS as f64;
    for i in 0..ELLIPSE_SEGMENTS {
        let theta = i as f64 * step;
        pts.push((cx + rx * theta.cos(), cy + ry * theta.sin()));
    }
    pts
}

fn rounded_rect_polygon(x: f64, y: f64, w: f64, h: f64, rx: f64, ry: f64) -> Vec<(f64, f64)> {
    let rx = rx.max(0.0).min(w * 0.5);
    let ry = ry.max(0.0).min(h * 0.5);
    if rx <= 1e-6 || ry <= 1e-6 {
        return vec![(x, y), (x + w, y), (x + w, y + h), (x, y + h)];
    }
    let quarter = 8usize;
    let mut pts = Vec::with_capacity(quarter * 4 + 4);
    let corners = [
        (x + w - rx, y + ry, -std::f64::consts::FRAC_PI_2, 0.0),
        (x + w - rx, y + h - ry, 0.0, std::f64::consts::FRAC_PI_2),
        (
            x + rx,
            y + h - ry,
            std::f64::consts::FRAC_PI_2,
            std::f64::consts::PI,
        ),
        (
            x + rx,
            y + ry,
            std::f64::consts::PI,
            3.0 * std::f64::consts::FRAC_PI_2,
        ),
    ];
    for (cx, cy, a0, a1) in corners {
        for i in 0..=quarter {
            let t = i as f64 / quarter as f64;
            let a = a0 + (a1 - a0) * t;
            pts.push((cx + rx * a.cos(), cy + ry * a.sin()));
        }
    }
    pts
}

/// Resolved SVG `<clipPath>` contours plus `even_odd` fill rule flag.
pub(crate) type ClipContours = (Vec<Vec<(f64, f64)>>, bool);

/// Resolve a CSS `clip-path: url(#id)` against an inline SVG `<clipPath>`
/// element in `document`, returning flattened CSS-pixel polygon contours and
/// whether the `evenodd` fill rule applies.
pub(crate) fn resolve_svg_clip_path(
    document: &Document,
    url: &str,
    reference_box: CssRect,
) -> Option<ClipContours> {
    let id = fragment_id(url)?;
    let clip_node = find_element_by_id(document, id)?;
    let Ok(node) = document.node(clip_node) else {
        return None;
    };
    let NodeKind::Element(clip_el) = node.kind() else {
        return None;
    };
    if !clip_el.name().local().eq_ignore_ascii_case("clippath") {
        return None;
    }

    let ox = reference_box.origin().x.get();
    let oy = reference_box.origin().y.get();
    let bw = reference_box.size().width().get();
    let bh = reference_box.size().height().get();
    let object_bbox = attr_ci(clip_el, "clipPathUnits")
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("objectBoundingBox"));
    let (sx, sy) = if object_bbox { (bw, bh) } else { (1.0, 1.0) };
    let basis_x = if object_bbox { 1.0 } else { bw };
    let basis_y = if object_bbox { 1.0 } else { bh };

    let mut contours: Vec<Vec<(f64, f64)>> = Vec::new();
    let mut even_odd = false;
    let Ok(children) = document.children(clip_node) else {
        return None;
    };
    for child_id in children.take(MAX_CLIP_SHAPES) {
        let Ok(child_node) = document.node(child_id) else {
            continue;
        };
        let NodeKind::Element(el) = child_node.kind() else {
            continue;
        };
        if attr_ci(el, "clip-rule").is_some_and(|v| v.trim().eq_ignore_ascii_case("evenodd")) {
            even_odd = true;
        }
        let local = el.name().local().to_ascii_lowercase();
        let poly = match local.as_str() {
            "rect" => {
                let x = attr_ci(el, "x")
                    .and_then(|v| parse_coord(&v, basis_x))
                    .unwrap_or(0.0);
                let y = attr_ci(el, "y")
                    .and_then(|v| parse_coord(&v, basis_y))
                    .unwrap_or(0.0);
                let w = attr_ci(el, "width")
                    .and_then(|v| parse_coord(&v, basis_x))
                    .unwrap_or(0.0);
                let h = attr_ci(el, "height")
                    .and_then(|v| parse_coord(&v, basis_y))
                    .unwrap_or(0.0);
                if !(w > 0.0 && h > 0.0) {
                    continue;
                }
                let rx_opt = attr_ci(el, "rx").and_then(|v| parse_coord(&v, basis_x));
                let ry_opt = attr_ci(el, "ry").and_then(|v| parse_coord(&v, basis_y));
                let (rx, ry) = match (rx_opt, ry_opt) {
                    (Some(a), Some(b)) => (a, b),
                    (Some(a), None) => (a, a),
                    (None, Some(b)) => (b, b),
                    (None, None) => (0.0, 0.0),
                };
                rounded_rect_polygon(x, y, w, h, rx, ry)
            }
            "circle" => {
                let cx = attr_ci(el, "cx")
                    .and_then(|v| parse_coord(&v, basis_x))
                    .unwrap_or(0.0);
                let cy = attr_ci(el, "cy")
                    .and_then(|v| parse_coord(&v, basis_y))
                    .unwrap_or(0.0);
                let r = attr_ci(el, "r")
                    .and_then(|v| {
                        parse_coord(&v, ((basis_x * basis_x + basis_y * basis_y) * 0.5).sqrt())
                    })
                    .unwrap_or(0.0);
                if r <= 0.0 || !r.is_finite() {
                    continue;
                }
                ellipse_polygon(cx, cy, r, r)
            }
            "ellipse" => {
                let cx = attr_ci(el, "cx")
                    .and_then(|v| parse_coord(&v, basis_x))
                    .unwrap_or(0.0);
                let cy = attr_ci(el, "cy")
                    .and_then(|v| parse_coord(&v, basis_y))
                    .unwrap_or(0.0);
                let rx = attr_ci(el, "rx")
                    .and_then(|v| parse_coord(&v, basis_x))
                    .unwrap_or(0.0);
                let ry = attr_ci(el, "ry")
                    .and_then(|v| parse_coord(&v, basis_y))
                    .unwrap_or(0.0);
                if !(rx > 0.0 && ry > 0.0) {
                    continue;
                }
                ellipse_polygon(cx, cy, rx, ry)
            }
            "polygon" => {
                let Some(raw) = attr_ci(el, "points") else {
                    continue;
                };
                let nums = parse_number_list(&raw, MAX_POLYGON_POINTS * 2);
                let pts: Vec<(f64, f64)> = nums
                    .chunks_exact(2)
                    .map(|pair| (pair[0], pair[1]))
                    .collect();
                if pts.len() < 3 {
                    continue;
                }
                pts
            }
            _ => continue,
        };
        let mapped: Vec<(f64, f64)> = poly
            .into_iter()
            .map(|(px, py)| (ox + px * sx, oy + py * sy))
            .collect();
        if mapped.len() >= 3 {
            contours.push(mapped);
        }
    }
    (!contours.is_empty()).then_some((contours, even_odd))
}

/// Parse an SVG color attribute (`flood-color`) into straight-alpha [`Srgba`].
fn parse_svg_color(raw: &str, current: Srgba) -> Option<Srgba> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("currentcolor") {
        return Some(current);
    }
    let parsed = CssParser::default().component_values(trimmed).ok()?;
    let non_ws: Vec<_> = parsed.value.iter().filter(|v| !v.is_whitespace()).collect();
    let [single] = non_ws.as_slice() else {
        return None;
    };
    let color = Color::parse(single)?;
    if color == Color::CurrentColor {
        Some(current)
    } else {
        srgba(&color)
    }
}

/// Resolve a CSS `filter: url(#id)` against an inline SVG `<filter>` element
/// in `document` into [`FilterOp`] operations.
pub(crate) fn resolve_svg_filter(
    document: &Document,
    url: &str,
    current_color: Srgba,
) -> Vec<FilterOp> {
    let Some(id) = fragment_id(url) else {
        return Vec::new();
    };
    let Some(filter_node) = find_element_by_id(document, id) else {
        return Vec::new();
    };
    let Ok(node) = document.node(filter_node) else {
        return Vec::new();
    };
    let NodeKind::Element(filter_el) = node.kind() else {
        return Vec::new();
    };
    if !filter_el.name().local().eq_ignore_ascii_case("filter") {
        return Vec::new();
    }
    let Ok(children) = document.children(filter_node) else {
        return Vec::new();
    };

    let mut ops = Vec::new();
    for child_id in children.take(MAX_FILTER_PRIMITIVES) {
        let Ok(child_node) = document.node(child_id) else {
            continue;
        };
        let NodeKind::Element(el) = child_node.kind() else {
            continue;
        };
        let local = el.name().local().to_ascii_lowercase();
        match local.as_str() {
            "fegaussianblur" => {
                let nums = attr_ci(el, "stdDeviation")
                    .map(|v| parse_number_list(&v, 2))
                    .unwrap_or_default();
                let sigma = match nums.as_slice() {
                    [s] => s.max(0.0),
                    [sx, sy] => (sx.max(0.0) + sy.max(0.0)) * 0.5,
                    _ => 0.0,
                };
                if sigma > 0.0 {
                    ops.push(FilterOp::Blur(sigma));
                }
            }
            "feoffset" => {
                let dx = attr_ci(el, "dx")
                    .as_deref()
                    .and_then(parse_number)
                    .unwrap_or(0.0);
                let dy = attr_ci(el, "dy")
                    .as_deref()
                    .and_then(parse_number)
                    .unwrap_or(0.0);
                if dx != 0.0 || dy != 0.0 {
                    ops.push(FilterOp::Offset { dx, dy });
                }
            }
            "fedropshadow" => {
                let dx = attr_ci(el, "dx")
                    .as_deref()
                    .and_then(parse_number)
                    .unwrap_or(2.0);
                let dy = attr_ci(el, "dy")
                    .as_deref()
                    .and_then(parse_number)
                    .unwrap_or(2.0);
                let nums = attr_ci(el, "stdDeviation")
                    .map(|v| parse_number_list(&v, 2))
                    .unwrap_or_default();
                let sigma = match nums.as_slice() {
                    [] => 2.0,
                    [s] => s.max(0.0),
                    [sx, sy] => (sx.max(0.0) + sy.max(0.0)) * 0.5,
                    _ => 2.0,
                };
                let mut col = attr_ci(el, "flood-color")
                    .and_then(|v| parse_svg_color(&v, current_color))
                    .unwrap_or(Srgba {
                        r: 0,
                        g: 0,
                        b: 0,
                        a: 255,
                    });
                let opacity = attr_ci(el, "flood-opacity")
                    .as_deref()
                    .and_then(parse_number)
                    .unwrap_or(1.0)
                    .clamp(0.0, 1.0);
                col.a = (f64::from(col.a) * opacity).round().clamp(0.0, 255.0) as u8;
                ops.push(FilterOp::DropShadow {
                    dx,
                    dy,
                    sigma,
                    color: col,
                });
            }
            "fecolormatrix" => {
                let kind = attr_ci(el, "type")
                    .map(|v| v.trim().to_ascii_lowercase())
                    .unwrap_or_else(|| "matrix".to_owned());
                let vals = attr_ci(el, "values")
                    .map(|v| parse_number_list(&v, 20))
                    .unwrap_or_default();
                let matrix = match kind.as_str() {
                    "matrix" => {
                        if vals.len() == 20 {
                            let mut m = [0.0; 20];
                            m.copy_from_slice(&vals);
                            Some(m)
                        } else {
                            None
                        }
                    }
                    "saturate" => {
                        let s = vals.first().copied().unwrap_or(1.0);
                        Some([
                            0.213 + 0.787 * s,
                            0.715 - 0.715 * s,
                            0.072 - 0.072 * s,
                            0.0,
                            0.0,
                            0.213 - 0.213 * s,
                            0.715 + 0.285 * s,
                            0.072 - 0.072 * s,
                            0.0,
                            0.0,
                            0.213 - 0.213 * s,
                            0.715 - 0.715 * s,
                            0.072 + 0.928 * s,
                            0.0,
                            0.0,
                            0.0,
                            0.0,
                            0.0,
                            1.0,
                            0.0,
                        ])
                    }
                    "huerotate" => {
                        let deg = vals.first().copied().unwrap_or(0.0);
                        let (sin, cos) = crate::matrix::sin_cos_degrees(deg);
                        Some([
                            0.213 + cos * 0.787 - sin * 0.213,
                            0.715 - cos * 0.715 - sin * 0.715,
                            0.072 - cos * 0.072 + sin * 0.928,
                            0.0,
                            0.0,
                            0.213 - cos * 0.213 + sin * 0.143,
                            0.715 + cos * 0.285 + sin * 0.140,
                            0.072 - cos * 0.072 - sin * 0.283,
                            0.0,
                            0.0,
                            0.213 - cos * 0.213 - sin * 0.787,
                            0.715 - cos * 0.715 + sin * 0.715,
                            0.072 + cos * 0.928 + sin * 0.072,
                            0.0,
                            0.0,
                            0.0,
                            0.0,
                            0.0,
                            1.0,
                            0.0,
                        ])
                    }
                    "luminancetoalpha" => Some([
                        0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
                        0.2125, 0.7154, 0.0721, 0.0, 0.0,
                    ]),
                    _ => None,
                };
                if let Some(m) = matrix {
                    ops.push(FilterOp::Color(m));
                }
            }
            _ => {}
        }
    }
    ops
}
