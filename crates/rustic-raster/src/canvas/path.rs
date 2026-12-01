//! HTML Canvas 2D vector paths (`Path2D` and context current path):
//! construction primitives, SVG path data parsing, adaptive iterative curve
//! flattening, stroke expansion with dashes/caps/joins, and analytic hit tests.

use std::f64::consts::{FRAC_PI_2, PI, TAU};

use super::CanvasError;
use super::state::{Affine2D, FillRule, LineCap, LineJoin, StrokeStyle, sin_cos_rad};

/// Default maximum flattened points allowed for one path operation.
pub const DEFAULT_MAX_PATH_POINTS: usize = 2_000_000;

/// Maximum segments generated for a single quadratic or cubic curve.
const MAX_CURVE_SEGMENTS: usize = 256;

/// Flatness tolerance in device pixels when flattening Bézier curves.
const FLATNESS_PX: f64 = 0.1;

/// Corner radii `(x, y)` for [`CanvasPath::round_rect`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CornerRadii {
    /// Horizontal corner radius.
    pub x: f64,
    /// Vertical corner radius.
    pub y: f64,
}

impl CornerRadii {
    /// Square corner (zero radius).
    pub const ZERO: Self = Self { x: 0.0, y: 0.0 };

    /// Circular corner with equal horizontal and vertical radius `r`.
    pub const fn uniform(r: f64) -> Self {
        Self { x: r, y: r }
    }

    /// Elliptical corner with radii `(x, y)`.
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
}

/// One vector command inside a [`CanvasPath`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PathVerb {
    /// Start a new subpath at `(x, y)`.
    MoveTo(f64, f64),
    /// Straight line to `(x, y)`.
    LineTo(f64, f64),
    /// Quadratic Bézier curve with control `(cpx, cpy)` to `(x, y)`.
    QuadTo(f64, f64, f64, f64),
    /// Cubic Bézier curve with controls `(cp1x, cp1y)`, `(cp2x, cp2y)` to `(x, y)`.
    CubicTo(f64, f64, f64, f64, f64, f64),
    /// Close the current subpath back to its starting point.
    Close,
}

/// One flattened subpath polyline.
#[derive(Clone, Debug, PartialEq)]
pub struct FlattenedSubpath {
    /// Polyline vertices.
    pub points: Vec<(f64, f64)>,
    /// Whether the subpath was explicitly closed with `close_path`.
    pub closed: bool,
}

/// A 2D vector path usable both as the current path on [`super::Canvas2d`] and
/// as a standalone `Path2D` object.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CanvasPath {
    verbs: Vec<PathVerb>,
    current: Option<(f64, f64)>,
    subpath_start: Option<(f64, f64)>,
}

impl CanvasPath {
    /// Construct an empty path.
    pub fn new() -> Self {
        Self::default()
    }

    /// Clear all verbs and reset the current point.
    pub fn clear(&mut self) {
        self.verbs.clear();
        self.current = None;
        self.subpath_start = None;
    }

    /// Whether the path contains no commands.
    pub fn is_empty(&self) -> bool {
        self.verbs.is_empty()
    }

    /// Read-only slice of recorded vector commands.
    pub fn verbs(&self) -> &[PathVerb] {
        &self.verbs
    }

    /// The current pen position, if a subpath has been started.
    pub fn current_point(&self) -> Option<(f64, f64)> {
        self.current
    }

    /// Return a new path with every point transformed by `transform`.
    pub fn transformed(&self, transform: Affine2D) -> Self {
        if !transform.is_finite() {
            return Self::new();
        }
        let mut out = Self::new();
        out.add_path(self, transform);
        out
    }

    /// Start a new subpath at `(x, y)`. Non-finite inputs are ignored.
    pub fn move_to(&mut self, x: f64, y: f64) {
        if !(x.is_finite() && y.is_finite()) {
            return;
        }
        self.verbs.push(PathVerb::MoveTo(x, y));
        self.current = Some((x, y));
        self.subpath_start = Some((x, y));
    }

    /// Connect the current point to `(x, y)` with a straight line, or start a
    /// new subpath if none exists. Non-finite inputs are ignored.
    pub fn line_to(&mut self, x: f64, y: f64) {
        if !(x.is_finite() && y.is_finite()) {
            return;
        }
        if self.current.is_none() {
            self.move_to(x, y);
            return;
        }
        self.verbs.push(PathVerb::LineTo(x, y));
        self.current = Some((x, y));
    }

    /// Append a quadratic Bézier curve with control point `(cpx, cpy)` to `(x, y)`.
    /// Non-finite inputs are ignored.
    pub fn quadratic_curve_to(&mut self, cpx: f64, cpy: f64, x: f64, y: f64) {
        if !(cpx.is_finite() && cpy.is_finite() && x.is_finite() && y.is_finite()) {
            return;
        }
        if self.current.is_none() {
            self.move_to(cpx, cpy);
        }
        self.verbs.push(PathVerb::QuadTo(cpx, cpy, x, y));
        self.current = Some((x, y));
    }

    /// Append a cubic Bézier curve with control points `(cp1x, cp1y)` and
    /// `(cp2x, cp2y)` to `(x, y)`. Non-finite inputs are ignored.
    pub fn bezier_curve_to(&mut self, cp1x: f64, cp1y: f64, cp2x: f64, cp2y: f64, x: f64, y: f64) {
        if !(cp1x.is_finite()
            && cp1y.is_finite()
            && cp2x.is_finite()
            && cp2y.is_finite()
            && x.is_finite()
            && y.is_finite())
        {
            return;
        }
        if self.current.is_none() {
            self.move_to(cp1x, cp1y);
        }
        self.verbs
            .push(PathVerb::CubicTo(cp1x, cp1y, cp2x, cp2y, x, y));
        self.current = Some((x, y));
    }

    /// Close the current subpath back to its start and begin a new subpath at
    /// that starting point.
    pub fn close_path(&mut self) {
        if let Some(start) = self.subpath_start {
            self.verbs.push(PathVerb::Close);
            self.current = Some(start);
        }
    }

    /// Append a closed axis-aligned rectangle `(x, y, width, height)`.
    /// Non-finite arguments are ignored.
    pub fn rect(&mut self, x: f64, y: f64, width: f64, height: f64) {
        if !(x.is_finite() && y.is_finite() && width.is_finite() && height.is_finite()) {
            return;
        }
        self.move_to(x, y);
        self.line_to(x + width, y);
        self.line_to(x + width, y + height);
        self.line_to(x, y + height);
        self.close_path();
        self.move_to(x, y);
    }

    /// Append a closed rounded rectangle with 1 to 4 corner radii
    /// (upper-left, upper-right, lower-right, lower-left).
    ///
    /// Returns [`CanvasError::InvalidArgument`] if `radii` is empty, has more
    /// than 4 entries, or contains a negative radius. Non-finite coordinates
    /// or radii are ignored with `Ok(())` per HTML Canvas 2D.
    pub fn round_rect(
        &mut self,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        radii: &[CornerRadii],
    ) -> Result<(), CanvasError> {
        if radii.is_empty() || radii.len() > 4 {
            return Err(CanvasError::InvalidArgument);
        }
        if !(x.is_finite() && y.is_finite() && width.is_finite() && height.is_finite()) {
            return Ok(());
        }
        for r in radii {
            if !(r.x.is_finite() && r.y.is_finite()) {
                return Ok(());
            }
            if r.x < 0.0 || r.y < 0.0 {
                return Err(CanvasError::InvalidArgument);
            }
        }
        let [mut ul, mut ur, mut lr, mut ll] = match radii {
            [a] => [*a, *a, *a, *a],
            [a, b] => [*a, *b, *a, *b],
            [a, b, c] => [*a, *b, *c, *b],
            [a, b, c, d] => [*a, *b, *c, *d],
            _ => unreachable!("checked radii length in 1..=4"),
        };

        let mut x0 = x;
        let mut y0 = y;
        let mut w = width;
        let mut h = height;
        let flip_x = w < 0.0;
        let flip_y = h < 0.0;
        if flip_x {
            x0 += w;
            w = -w;
            std::mem::swap(&mut ul, &mut ur);
            std::mem::swap(&mut ll, &mut lr);
        }
        if flip_y {
            y0 += h;
            h = -h;
            std::mem::swap(&mut ul, &mut ll);
            std::mem::swap(&mut ur, &mut lr);
        }

        if w == 0.0 || h == 0.0 {
            self.rect(x, y, width, height);
            return Ok(());
        }

        // Scale down overlapping corner radii (CSS Backgrounds 3 / HTML Canvas).
        let mut scale = 1.0_f64;
        for (sum, side) in [
            (ul.x + ur.x, w),
            (lr.x + ll.x, w),
            (ul.y + ll.y, h),
            (ur.y + lr.y, h),
        ] {
            if sum > 0.0 {
                scale = scale.min(side / sum);
            }
        }
        for r in [&mut ul, &mut ur, &mut lr, &mut ll] {
            r.x *= scale;
            r.y *= scale;
        }

        let x1 = x0 + w;
        let y1 = y0 + h;
        let reverse_winding = flip_x ^ flip_y;

        if !reverse_winding {
            // Clockwise starting at top edge after upper-left corner.
            self.move_to(x0 + ul.x, y0);
            self.line_to(x1 - ur.x, y0);
            if ur.x > 0.0 && ur.y > 0.0 {
                self.emit_elliptical_arc(
                    x1 - ur.x,
                    y0 + ur.y,
                    ur.x,
                    ur.y,
                    0.0,
                    -FRAC_PI_2,
                    FRAC_PI_2,
                );
            } else {
                self.line_to(x1, y0);
            }
            self.line_to(x1, y1 - lr.y);
            if lr.x > 0.0 && lr.y > 0.0 {
                self.emit_elliptical_arc(x1 - lr.x, y1 - lr.y, lr.x, lr.y, 0.0, 0.0, FRAC_PI_2);
            } else {
                self.line_to(x1, y1);
            }
            self.line_to(x0 + ll.x, y1);
            if ll.x > 0.0 && ll.y > 0.0 {
                self.emit_elliptical_arc(
                    x0 + ll.x,
                    y1 - ll.y,
                    ll.x,
                    ll.y,
                    0.0,
                    FRAC_PI_2,
                    FRAC_PI_2,
                );
            } else {
                self.line_to(x0, y1);
            }
            self.line_to(x0, y0 + ul.y);
            if ul.x > 0.0 && ul.y > 0.0 {
                self.emit_elliptical_arc(x0 + ul.x, y0 + ul.y, ul.x, ul.y, 0.0, PI, FRAC_PI_2);
            } else {
                self.line_to(x0, y0);
            }
        } else {
            // Counterclockwise for single-axis negative width or height.
            self.move_to(x0, y0 + ul.y);
            self.line_to(x0, y1 - ll.y);
            if ll.x > 0.0 && ll.y > 0.0 {
                self.emit_elliptical_arc(x0 + ll.x, y1 - ll.y, ll.x, ll.y, 0.0, PI, -FRAC_PI_2);
            } else {
                self.line_to(x0, y1);
            }
            self.line_to(x1 - lr.x, y1);
            if lr.x > 0.0 && lr.y > 0.0 {
                self.emit_elliptical_arc(
                    x1 - lr.x,
                    y1 - lr.y,
                    lr.x,
                    lr.y,
                    0.0,
                    FRAC_PI_2,
                    -FRAC_PI_2,
                );
            } else {
                self.line_to(x1, y1);
            }
            self.line_to(x1, y0 + ur.y);
            if ur.x > 0.0 && ur.y > 0.0 {
                self.emit_elliptical_arc(x1 - ur.x, y0 + ur.y, ur.x, ur.y, 0.0, 0.0, -FRAC_PI_2);
            } else {
                self.line_to(x1, y0);
            }
            self.line_to(x0 + ul.x, y0);
            if ul.x > 0.0 && ul.y > 0.0 {
                self.emit_elliptical_arc(
                    x0 + ul.x,
                    y0 + ul.y,
                    ul.x,
                    ul.y,
                    0.0,
                    -FRAC_PI_2,
                    -FRAC_PI_2,
                );
            } else {
                self.line_to(x0, y0);
            }
        }
        self.close_path();
        self.move_to(x, y);
        Ok(())
    }

    /// Append a circular arc centered at `(x, y)` with `radius`.
    /// Returns [`CanvasError::InvalidArgument`] when `radius < 0.0`.
    pub fn arc(
        &mut self,
        x: f64,
        y: f64,
        radius: f64,
        start_angle: f64,
        end_angle: f64,
        counterclockwise: bool,
    ) -> Result<(), CanvasError> {
        if !(x.is_finite()
            && y.is_finite()
            && radius.is_finite()
            && start_angle.is_finite()
            && end_angle.is_finite())
        {
            return Ok(());
        }
        if radius < 0.0 {
            return Err(CanvasError::InvalidArgument);
        }
        self.ellipse(
            x,
            y,
            radius,
            radius,
            0.0,
            start_angle,
            end_angle,
            counterclockwise,
        )
    }

    /// Append an elliptical arc centered at `(x, y)` with radii `(radius_x, radius_y)`
    /// rotated by `rotation` radians.
    /// Returns [`CanvasError::InvalidArgument`] if either radius is negative.
    #[allow(
        clippy::too_many_arguments,
        reason = "matches the HTML Canvas 2D ellipse() signature directly"
    )]
    pub fn ellipse(
        &mut self,
        x: f64,
        y: f64,
        radius_x: f64,
        radius_y: f64,
        rotation: f64,
        start_angle: f64,
        end_angle: f64,
        counterclockwise: bool,
    ) -> Result<(), CanvasError> {
        if !(x.is_finite()
            && y.is_finite()
            && radius_x.is_finite()
            && radius_y.is_finite()
            && rotation.is_finite()
            && start_angle.is_finite()
            && end_angle.is_finite())
        {
            return Ok(());
        }
        if radius_x < 0.0 || radius_y < 0.0 {
            return Err(CanvasError::InvalidArgument);
        }

        let sweep = if !counterclockwise && end_angle - start_angle >= TAU {
            TAU
        } else if counterclockwise && start_angle - end_angle >= TAU {
            -TAU
        } else {
            let mut delta = (end_angle - start_angle) % TAU;
            if !counterclockwise {
                if delta < 0.0 {
                    delta += TAU;
                }
            } else if delta > 0.0 {
                delta -= TAU;
            }
            delta
        };

        let (sin_r, cos_r) = sin_cos_rad(rotation);
        let (sin_s, cos_s) = sin_cos_rad(start_angle);
        let sx = x + cos_r * radius_x * cos_s - sin_r * radius_y * sin_s;
        let sy = y + sin_r * radius_x * cos_s + cos_r * radius_y * sin_s;
        if self.current.is_some() {
            self.line_to(sx, sy);
        } else {
            self.move_to(sx, sy);
        }
        if sweep != 0.0 && (radius_x > 0.0 || radius_y > 0.0) {
            self.emit_elliptical_arc(x, y, radius_x, radius_y, rotation, start_angle, sweep);
        }
        Ok(())
    }

    /// Append a circular arc tangent to `(current -> (x1, y1))` and `((x1, y1) -> (x2, y2))`
    /// with the given `radius`.
    /// Returns [`CanvasError::InvalidArgument`] when `radius < 0.0`.
    pub fn arc_to(
        &mut self,
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        radius: f64,
    ) -> Result<(), CanvasError> {
        if !(x1.is_finite()
            && y1.is_finite()
            && x2.is_finite()
            && y2.is_finite()
            && radius.is_finite())
        {
            return Ok(());
        }
        if radius < 0.0 {
            return Err(CanvasError::InvalidArgument);
        }
        let Some((x0, y0)) = self.current else {
            self.move_to(x1, y1);
            return Ok(());
        };
        let v1x = x0 - x1;
        let v1y = y0 - y1;
        let v2x = x2 - x1;
        let v2y = y2 - y1;
        let len1 = (v1x * v1x + v1y * v1y).sqrt();
        let len2 = (v2x * v2x + v2y * v2y).sqrt();
        if len1 == 0.0 || len2 == 0.0 || radius == 0.0 {
            self.line_to(x1, y1);
            return Ok(());
        }
        let u1x = v1x / len1;
        let u1y = v1y / len1;
        let u2x = v2x / len2;
        let u2y = v2y / len2;
        let cross = u1x * u2y - u1y * u2x;
        if cross.abs() < 1e-12 {
            self.line_to(x1, y1);
            return Ok(());
        }
        let dot = (u1x * u2x + u1y * u2y).clamp(-1.0, 1.0);
        let half_angle = dot.acos() * 0.5;
        let (sin_h, cos_h) = sin_cos_rad(half_angle);
        if sin_h.abs() < 1e-12 {
            self.line_to(x1, y1);
            return Ok(());
        }
        let tangent_dist = radius * cos_h / sin_h;
        let t1 = (x1 + u1x * tangent_dist, y1 + u1y * tangent_dist);
        let t2 = (x1 + u2x * tangent_dist, y1 + u2y * tangent_dist);

        let bx = u1x + u2x;
        let by = u1y + u2y;
        let blen = (bx * bx + by * by).sqrt();
        if blen == 0.0 {
            self.line_to(x1, y1);
            return Ok(());
        }
        let center_dist = radius / sin_h;
        let cx = x1 + (bx / blen) * center_dist;
        let cy = y1 + (by / blen) * center_dist;

        let start_angle = (t1.1 - cy).atan2(t1.0 - cx);
        let end_angle = (t2.1 - cy).atan2(t2.0 - cx);
        let counterclockwise = cross > 0.0;
        self.line_to(t1.0, t1.1);
        self.arc(cx, cy, radius, start_angle, end_angle, counterclockwise)
    }

    /// Append all commands from `other`, transformed by `transform`.
    pub fn add_path(&mut self, other: &CanvasPath, transform: Affine2D) {
        if !transform.is_finite() {
            return;
        }
        for &verb in &other.verbs {
            match verb {
                PathVerb::MoveTo(x, y) => {
                    let (tx, ty) = transform.apply(x, y);
                    self.move_to(tx, ty);
                }
                PathVerb::LineTo(x, y) => {
                    let (tx, ty) = transform.apply(x, y);
                    self.line_to(tx, ty);
                }
                PathVerb::QuadTo(cx, cy, x, y) => {
                    let (tcx, tcy) = transform.apply(cx, cy);
                    let (tx, ty) = transform.apply(x, y);
                    self.quadratic_curve_to(tcx, tcy, tx, ty);
                }
                PathVerb::CubicTo(c1x, c1y, c2x, c2y, x, y) => {
                    let (tc1x, tc1y) = transform.apply(c1x, c1y);
                    let (tc2x, tc2y) = transform.apply(c2x, c2y);
                    let (tx, ty) = transform.apply(x, y);
                    self.bezier_curve_to(tc1x, tc1y, tc2x, tc2y, tx, ty);
                }
                PathVerb::Close => self.close_path(),
            }
        }
    }

    /// Parse an SVG 2 path data string (`d` attribute) into a [`CanvasPath`],
    /// preserving exact lines, quadratic/cubic Béziers, and elliptical arcs
    /// converted to cubic Béziers. Parsing stops at the first syntax error,
    /// retaining commands parsed up to that point.
    pub fn from_svg_d(d: &str) -> Self {
        let mut path = Self::new();
        let mut s = SvgScanner::new(d);
        let mut current = (0.0_f64, 0.0_f64);
        let mut start = (0.0_f64, 0.0_f64);
        let mut last_cubic_ctrl: Option<(f64, f64)> = None;
        let mut last_quad_ctrl: Option<(f64, f64)> = None;
        let mut command: Option<u8> = None;

        while let Some(next) = s.peek() {
            let letter = if next.is_ascii_alphabetic() {
                s.at += 1;
                next
            } else {
                match command {
                    Some(b'M') => b'L',
                    Some(b'm') => b'l',
                    Some(c) if c != b'Z' && c != b'z' => c,
                    _ => break,
                }
            };
            command = Some(letter);
            let relative = letter.is_ascii_lowercase();
            let base = if relative { current } else { (0.0, 0.0) };
            let pair = |s: &mut SvgScanner<'_>| -> Option<(f64, f64)> {
                let x = s.number()?;
                let y = s.number()?;
                Some((base.0 + x, base.1 + y))
            };
            let mut cubic_ctrl = None;
            let mut quad_ctrl = None;
            match letter.to_ascii_uppercase() {
                b'M' => {
                    let Some(p) = pair(&mut s) else { break };
                    path.move_to(p.0, p.1);
                    current = p;
                    start = p;
                }
                b'L' => {
                    let Some(p) = pair(&mut s) else { break };
                    path.line_to(p.0, p.1);
                    current = p;
                }
                b'H' => {
                    let Some(x) = s.number() else { break };
                    let p = (if relative { current.0 + x } else { x }, current.1);
                    path.line_to(p.0, p.1);
                    current = p;
                }
                b'V' => {
                    let Some(y) = s.number() else { break };
                    let p = (current.0, if relative { current.1 + y } else { y });
                    path.line_to(p.0, p.1);
                    current = p;
                }
                b'C' | b'S' => {
                    let c1 = if letter.eq_ignore_ascii_case(&b'C') {
                        let Some(c1) = pair(&mut s) else { break };
                        c1
                    } else {
                        last_cubic_ctrl
                            .map_or(current, |c| (2.0 * current.0 - c.0, 2.0 * current.1 - c.1))
                    };
                    let (Some(c2), Some(p)) = (pair(&mut s), pair(&mut s)) else {
                        break;
                    };
                    path.bezier_curve_to(c1.0, c1.1, c2.0, c2.1, p.0, p.1);
                    cubic_ctrl = Some(c2);
                    current = p;
                }
                b'Q' | b'T' => {
                    let c = if letter.eq_ignore_ascii_case(&b'Q') {
                        let Some(c) = pair(&mut s) else { break };
                        c
                    } else {
                        last_quad_ctrl
                            .map_or(current, |q| (2.0 * current.0 - q.0, 2.0 * current.1 - q.1))
                    };
                    let Some(p) = pair(&mut s) else { break };
                    path.quadratic_curve_to(c.0, c.1, p.0, p.1);
                    quad_ctrl = Some(c);
                    current = p;
                }
                b'A' => {
                    let (Some(rx), Some(ry), Some(angle)) = (s.number(), s.number(), s.number())
                    else {
                        break;
                    };
                    let (Some(large), Some(sweep)) = (s.flag(), s.flag()) else {
                        break;
                    };
                    let Some(p) = pair(&mut s) else { break };
                    path.svg_arc_to(current, p, rx, ry, angle, large, sweep);
                    current = p;
                }
                b'Z' => {
                    path.close_path();
                    current = start;
                }
                _ => break,
            }
            last_cubic_ctrl = cubic_ctrl;
            last_quad_ctrl = quad_ctrl;
        }
        path
    }

    /// Emit cubic Bézier segments approximating an elliptical arc starting at
    /// `start_angle` with signed angular extent `sweep`.
    #[allow(
        clippy::too_many_arguments,
        reason = "elliptical arc geometric parameters"
    )]
    fn emit_elliptical_arc(
        &mut self,
        cx: f64,
        cy: f64,
        rx: f64,
        ry: f64,
        rotation: f64,
        start_angle: f64,
        sweep: f64,
    ) {
        let segments = (sweep.abs() / FRAC_PI_2).ceil().clamp(1.0, 8.0) as usize;
        let step = sweep / segments as f64;
        let (sin_r, cos_r) = sin_cos_rad(rotation);
        let (sin_q, cos_q) = sin_cos_rad(step * 0.25);
        let k = (4.0 / 3.0) * (sin_q / cos_q);

        let map = |ux: f64, uy: f64| -> (f64, f64) {
            let ex = rx * ux;
            let ey = ry * uy;
            (cx + cos_r * ex - sin_r * ey, cy + sin_r * ex + cos_r * ey)
        };

        for i in 0..segments {
            let t0 = start_angle + step * i as f64;
            let t1 = start_angle + step * (i + 1) as f64;
            let (s0, c0) = sin_cos_rad(t0);
            let (s1, c1) = sin_cos_rad(t1);
            let p1 = map(c0 - k * s0, s0 + k * c0);
            let p2 = map(c1 + k * s1, s1 - k * c1);
            let p3 = map(c1, s1);
            self.bezier_curve_to(p1.0, p1.1, p2.0, p2.1, p3.0, p3.1);
        }
    }

    /// SVG 2 §9.5 endpoint-to-center arc conversion, emitted as exact cubic Béziers.
    #[allow(
        clippy::too_many_arguments,
        reason = "SVG elliptical arc command parameters"
    )]
    fn svg_arc_to(
        &mut self,
        from: (f64, f64),
        to: (f64, f64),
        rx: f64,
        ry: f64,
        angle_deg: f64,
        large: bool,
        sweep: bool,
    ) {
        let (mut rx, mut ry) = (rx.abs(), ry.abs());
        if from == to {
            return;
        }
        if rx == 0.0 || ry == 0.0 {
            self.line_to(to.0, to.1);
            return;
        }
        let rotation = angle_deg * (PI / 180.0);
        let (sin, cos) = sin_cos_rad(rotation);
        let (dx, dy) = ((from.0 - to.0) * 0.5, (from.1 - to.1) * 0.5);
        let (x1, y1) = (cos * dx + sin * dy, -sin * dx + cos * dy);
        let lambda = (x1 * x1) / (rx * rx) + (y1 * y1) / (ry * ry);
        if lambda > 1.0 {
            let k = lambda.sqrt();
            rx *= k;
            ry *= k;
        }
        let num = rx * rx * ry * ry - rx * rx * y1 * y1 - ry * ry * x1 * x1;
        let den = rx * rx * y1 * y1 + ry * ry * x1 * x1;
        let mut root = if den > 0.0 {
            (num / den).max(0.0).sqrt()
        } else {
            0.0
        };
        if large == sweep {
            root = -root;
        }
        let (cx1, cy1) = (root * rx * y1 / ry, -root * ry * x1 / rx);
        let cx = cos * cx1 - sin * cy1 + (from.0 + to.0) * 0.5;
        let cy = sin * cx1 + cos * cy1 + (from.1 + to.1) * 0.5;

        let vector_angle = |ux: f64, uy: f64, vx: f64, vy: f64| -> f64 {
            let dot = ux * vx + uy * vy;
            let len = (ux * ux + uy * uy).sqrt() * (vx * vx + vy * vy).sqrt();
            if len == 0.0 {
                return 0.0;
            }
            let a = (dot / len).clamp(-1.0, 1.0).acos();
            if ux * vy - uy * vx < 0.0 { -a } else { a }
        };
        let theta = vector_angle(1.0, 0.0, (x1 - cx1) / rx, (y1 - cy1) / ry);
        let mut delta = vector_angle(
            (x1 - cx1) / rx,
            (y1 - cy1) / ry,
            (-x1 - cx1) / rx,
            (-y1 - cy1) / ry,
        );
        if !sweep && delta > 0.0 {
            delta -= TAU;
        } else if sweep && delta < 0.0 {
            delta += TAU;
        }
        self.emit_elliptical_arc(cx, cy, rx, ry, rotation, theta, delta);
        // Snap exact endpoint to avoid floating-point drift on subsequent relative commands.
        if let Some(PathVerb::CubicTo(_, _, _, _, ex, ey)) = self.verbs.last_mut() {
            *ex = to.0;
            *ey = to.1;
        }
        self.current = Some(to);
    }

    /// Flatten this path after transforming every command by `transform`,
    /// enforcing a strict `max_points` point budget.
    pub fn flatten(
        &self,
        transform: Affine2D,
        max_points: usize,
    ) -> Result<Vec<FlattenedSubpath>, CanvasError> {
        if !transform.is_finite() {
            return Ok(Vec::new());
        }
        let mut subpaths: Vec<FlattenedSubpath> = Vec::new();
        let mut points: Vec<(f64, f64)> = Vec::new();
        let mut total_points = 0usize;
        let mut current = (0.0, 0.0);
        let mut subpath_start = (0.0, 0.0);

        let push_point = |pts: &mut Vec<(f64, f64)>,
                          total: &mut usize,
                          p: (f64, f64)|
         -> Result<(), CanvasError> {
            *total = total.checked_add(1).ok_or(CanvasError::PointLimit)?;
            if *total > max_points {
                return Err(CanvasError::PointLimit);
            }
            pts.push(p);
            Ok(())
        };

        for &verb in &self.verbs {
            match verb {
                PathVerb::MoveTo(x, y) => {
                    if !points.is_empty() {
                        subpaths.push(FlattenedSubpath {
                            points: std::mem::take(&mut points),
                            closed: false,
                        });
                    }
                    let p = transform.apply(x, y);
                    push_point(&mut points, &mut total_points, p)?;
                    current = p;
                    subpath_start = p;
                }
                PathVerb::LineTo(x, y) => {
                    let p = transform.apply(x, y);
                    if points.is_empty() {
                        push_point(&mut points, &mut total_points, current)?;
                    }
                    push_point(&mut points, &mut total_points, p)?;
                    current = p;
                }
                PathVerb::QuadTo(cx, cy, x, y) => {
                    let c = transform.apply(cx, cy);
                    let p = transform.apply(x, y);
                    if points.is_empty() {
                        push_point(&mut points, &mut total_points, current)?;
                    }
                    flatten_quad(current, c, p, &mut points, &mut total_points, max_points)?;
                    current = p;
                }
                PathVerb::CubicTo(c1x, c1y, c2x, c2y, x, y) => {
                    let c1 = transform.apply(c1x, c1y);
                    let c2 = transform.apply(c2x, c2y);
                    let p = transform.apply(x, y);
                    if points.is_empty() {
                        push_point(&mut points, &mut total_points, current)?;
                    }
                    flatten_cubic(
                        current,
                        c1,
                        c2,
                        p,
                        &mut points,
                        &mut total_points,
                        max_points,
                    )?;
                    current = p;
                }
                PathVerb::Close => {
                    if !points.is_empty() {
                        subpaths.push(FlattenedSubpath {
                            points: std::mem::take(&mut points),
                            closed: true,
                        });
                    }
                    current = subpath_start;
                }
            }
        }
        if !points.is_empty() {
            subpaths.push(FlattenedSubpath {
                points,
                closed: false,
            });
        }
        Ok(subpaths)
    }

    /// Analytic hit test against the interior of this path in its local
    /// coordinate space using `rule`.
    pub fn is_point_in_path(&self, x: f64, y: f64, rule: FillRule) -> bool {
        if !(x.is_finite() && y.is_finite()) {
            return false;
        }
        let Ok(subpaths) = self.flatten(Affine2D::IDENTITY, DEFAULT_MAX_PATH_POINTS) else {
            return false;
        };
        let polygons: Vec<&[(f64, f64)]> = subpaths
            .iter()
            .filter(|s| s.points.len() >= 3)
            .map(|s| s.points.as_slice())
            .collect();
        point_in_polygons(&polygons, x, y, rule)
    }

    /// Analytic hit test against the stroked outline of this path in its local
    /// coordinate space using `style`.
    pub fn is_point_in_stroke(&self, x: f64, y: f64, style: &StrokeStyle) -> bool {
        if !(x.is_finite() && y.is_finite())
            || !style.line_width.is_finite()
            || style.line_width <= 0.0
        {
            return false;
        }
        let Ok(polygons) = self.expand_stroke(style, Affine2D::IDENTITY, DEFAULT_MAX_PATH_POINTS)
        else {
            return false;
        };
        let refs: Vec<&[(f64, f64)]> = polygons.iter().map(Vec::as_slice).collect();
        point_in_polygons(&refs, x, y, FillRule::NonZero)
    }

    /// Expand the stroke of this user-space path into positively wound
    /// device-space polygons (transformed by `ctm`), enforcing `max_points`.
    pub(crate) fn expand_stroke(
        &self,
        style: &StrokeStyle,
        ctm: Affine2D,
        max_points: usize,
    ) -> Result<Vec<Vec<(f64, f64)>>, CanvasError> {
        if !style.line_width.is_finite() || style.line_width <= 0.0 || !ctm.is_finite() {
            return Ok(Vec::new());
        }
        let scale = ctm.max_scale();
        // Flatten in scaled user space so curves stay smooth under large CTM scales,
        // then scale back to user space for stroke expansion.
        let flat_scale = Affine2D::scale(scale, scale);
        let mut subpaths = self.flatten(flat_scale, max_points)?;
        let inv_scale = 1.0 / scale;
        for sp in &mut subpaths {
            for p in &mut sp.points {
                p.0 *= inv_scale;
                p.1 *= inv_scale;
            }
        }
        expand_flattened_stroke(&subpaths, style, ctm, scale, max_points)
    }
}

/// Flatten a quadratic Bézier curve using exact chord deviation (Wang's formula).
fn flatten_quad(
    p0: (f64, f64),
    c: (f64, f64),
    p1: (f64, f64),
    out: &mut Vec<(f64, f64)>,
    total: &mut usize,
    max_points: usize,
) -> Result<(), CanvasError> {
    let dx = p0.0 - 2.0 * c.0 + p1.0;
    let dy = p0.1 - 2.0 * c.1 + p1.1;
    let dev = (dx * dx + dy * dy).sqrt() * 0.25;
    let n = (dev / FLATNESS_PX).sqrt().ceil();
    let n = if n.is_finite() && n >= 1.0 {
        (n as usize).min(MAX_CURVE_SEGMENTS)
    } else {
        1
    };
    *total = total.checked_add(n).ok_or(CanvasError::PointLimit)?;
    if *total > max_points {
        return Err(CanvasError::PointLimit);
    }
    for k in 1..=n {
        let t = k as f64 / n as f64;
        let u = 1.0 - t;
        out.push((
            u * u * p0.0 + 2.0 * u * t * c.0 + t * t * p1.0,
            u * u * p0.1 + 2.0 * u * t * c.1 + t * t * p1.1,
        ));
    }
    Ok(())
}

/// Flatten a cubic Bézier curve using Wang's formula (iterative, bounded).
fn flatten_cubic(
    p0: (f64, f64),
    c1: (f64, f64),
    c2: (f64, f64),
    p3: (f64, f64),
    out: &mut Vec<(f64, f64)>,
    total: &mut usize,
    max_points: usize,
) -> Result<(), CanvasError> {
    let d1x = p0.0 - 2.0 * c1.0 + c2.0;
    let d1y = p0.1 - 2.0 * c1.1 + c2.1;
    let d2x = c1.0 - 2.0 * c2.0 + p3.0;
    let d2y = c1.1 - 2.0 * c2.1 + p3.1;
    let m = (d1x * d1x + d1y * d1y).max(d2x * d2x + d2y * d2y).sqrt();
    // Wang's formula: n = ceil(sqrt(0.75 * m / flatness)).
    let n = (0.75 * m / FLATNESS_PX).sqrt().ceil();
    let n = if n.is_finite() && n >= 1.0 {
        (n as usize).min(MAX_CURVE_SEGMENTS)
    } else {
        1
    };
    *total = total.checked_add(n).ok_or(CanvasError::PointLimit)?;
    if *total > max_points {
        return Err(CanvasError::PointLimit);
    }
    for k in 1..=n {
        let t = k as f64 / n as f64;
        let u = 1.0 - t;
        let a = u * u * u;
        let b = 3.0 * u * u * t;
        let c = 3.0 * u * t * t;
        let d = t * t * t;
        out.push((
            a * p0.0 + b * c1.0 + c * c2.0 + d * p3.0,
            a * p0.1 + b * c1.1 + c * c2.1 + d * p3.1,
        ));
    }
    Ok(())
}

/// Expand flattened user-space subpaths into positively wound device-space
/// stroke polygons, applying dashing, caps, joins and miter limit.
pub(crate) fn expand_flattened_stroke(
    subpaths: &[FlattenedSubpath],
    style: &StrokeStyle,
    ctm: Affine2D,
    scale: f64,
    max_points: usize,
) -> Result<Vec<Vec<(f64, f64)>>, CanvasError> {
    let mut user_polys: Vec<Vec<(f64, f64)>> = Vec::new();
    let mut point_count = 0usize;

    let effective_dash: Option<Vec<f64>> = if style.line_dash.is_empty()
        || style.line_dash.iter().any(|&v| !v.is_finite() || v < 0.0)
    {
        None
    } else {
        let mut d = style.line_dash.clone();
        if d.len() % 2 == 1 {
            d.extend_from_within(..);
        }
        let sum: f64 = d.iter().sum();
        if sum > 0.0 && sum.is_finite() {
            Some(d)
        } else {
            // All-zero dash pattern: nothing is stroked.
            return Ok(Vec::new());
        }
    };

    for sp in subpaths {
        if let Some(ref dashes) = effective_dash {
            let dashed = dash_subpath(sp, dashes, style.line_dash_offset, max_points)?;
            for piece in &dashed {
                stroke_solid_subpath(
                    piece,
                    style,
                    scale,
                    &mut user_polys,
                    &mut point_count,
                    max_points,
                )?;
            }
        } else {
            stroke_solid_subpath(
                sp,
                style,
                scale,
                &mut user_polys,
                &mut point_count,
                max_points,
            )?;
        }
    }

    let out = user_polys
        .into_iter()
        .map(|poly| {
            let mapped: Vec<(f64, f64)> = poly.into_iter().map(|(x, y)| ctm.apply(x, y)).collect();
            ensure_positive_winding(mapped)
        })
        .collect();
    Ok(out)
}

fn distance(a: (f64, f64), b: (f64, f64)) -> f64 {
    let dx = b.0 - a.0;
    let dy = b.1 - a.1;
    (dx * dx + dy * dy).sqrt()
}

fn ensure_positive_winding(mut poly: Vec<(f64, f64)>) -> Vec<(f64, f64)> {
    let n = poly.len();
    if n < 3 {
        return poly;
    }
    let mut area = 0.0;
    for i in 0..n {
        let a = poly[i];
        let b = poly[(i + 1) % n];
        area += a.0 * b.1 - b.0 * a.1;
    }
    if area < 0.0 {
        poly.reverse();
    }
    poly
}

fn disc_polygon(center: (f64, f64), radius: f64, scale: f64) -> Vec<(f64, f64)> {
    let n = ((radius * scale * 6.0).sqrt() * 2.0)
        .ceil()
        .clamp(12.0, 64.0) as usize;
    (0..n)
        .map(|k| {
            let angle = TAU * k as f64 / n as f64;
            let (s, c) = sin_cos_rad(angle);
            (center.0 + radius * c, center.1 + radius * s)
        })
        .collect()
}

fn dash_subpath(
    subpath: &FlattenedSubpath,
    pattern: &[f64],
    offset: f64,
    max_points: usize,
) -> Result<Vec<FlattenedSubpath>, CanvasError> {
    let total: f64 = pattern.iter().sum();
    let mut points = subpath.points.clone();
    if subpath.closed {
        if let Some(&first) = points.first() {
            points.push(first);
        }
    }
    if points.is_empty() {
        return Ok(Vec::new());
    }
    let mut index = 0usize;
    let mut left = pattern[0];
    let mut skip = if offset.is_finite() {
        offset.rem_euclid(total)
    } else {
        0.0
    };
    // Advance starting phase into the repeating pattern.
    let mut guard = 0usize;
    while skip > 0.0 && guard <= pattern.len() * 2 {
        guard += 1;
        if skip >= left {
            skip -= left;
            index = (index + 1) % pattern.len();
            left = pattern[index];
        } else {
            left -= skip;
            skip = 0.0;
        }
    }

    let mut out = Vec::new();
    let mut current: Vec<(f64, f64)> = Vec::new();
    let mut emitted_points = 0usize;
    let is_on = |i: usize| i % 2 == 0;
    if is_on(index) {
        current.push(points[0]);
    }

    for pair in points.windows(2) {
        let (mut a, b) = (pair[0], pair[1]);
        let mut remaining = distance(a, b);
        if !remaining.is_finite() {
            return Err(CanvasError::PointLimit);
        }
        while remaining > 0.0 {
            if remaining < left {
                left -= remaining;
                if is_on(index) {
                    current.push(b);
                }
                remaining = 0.0;
            } else {
                let seg_len = distance(a, b).max(f64::MIN_POSITIVE);
                let f = (left / seg_len).clamp(0.0, 1.0);
                let p = (a.0 + (b.0 - a.0) * f, a.1 + (b.1 - a.1) * f);
                remaining -= left;
                a = p;
                if is_on(index) {
                    current.push(p);
                    emitted_points = emitted_points
                        .checked_add(current.len())
                        .ok_or(CanvasError::PointLimit)?;
                    if emitted_points > max_points {
                        return Err(CanvasError::PointLimit);
                    }
                    out.push(FlattenedSubpath {
                        points: std::mem::take(&mut current),
                        closed: false,
                    });
                } else {
                    current = vec![p];
                }
                index = (index + 1) % pattern.len();
                left = pattern[index];
            }
        }
    }
    if is_on(index) && current.len() >= 2 {
        out.push(FlattenedSubpath {
            points: current,
            closed: false,
        });
    }
    Ok(out)
}

fn stroke_solid_subpath(
    subpath: &FlattenedSubpath,
    style: &StrokeStyle,
    scale: f64,
    out: &mut Vec<Vec<(f64, f64)>>,
    point_count: &mut usize,
    max_points: usize,
) -> Result<(), CanvasError> {
    let half = style.line_width * 0.5;
    let mut points: Vec<(f64, f64)> = Vec::with_capacity(subpath.points.len());
    for &p in &subpath.points {
        if points.last() != Some(&p) {
            points.push(p);
        }
    }
    if subpath.closed && points.len() > 1 && points.first() == points.last() {
        points.pop();
    }

    let push_poly = |out: &mut Vec<Vec<(f64, f64)>>,
                     count: &mut usize,
                     poly: Vec<(f64, f64)>|
     -> Result<(), CanvasError> {
        *count = count
            .checked_add(poly.len())
            .ok_or(CanvasError::PointLimit)?;
        if *count > max_points {
            return Err(CanvasError::PointLimit);
        }
        out.push(poly);
        Ok(())
    };

    if points.len() < 2 {
        // Zero-length subpath (e.g. `moveTo(x, y); lineTo(x, y)` or closed single point):
        // in Canvas 2D, round and square caps render at that point if the subpath has a line/close.
        if let Some(&p) = points.first() {
            if subpath.closed || subpath.points.len() >= 2 {
                match style.line_cap {
                    LineCap::Round => push_poly(out, point_count, disc_polygon(p, half, scale))?,
                    LineCap::Square => push_poly(
                        out,
                        point_count,
                        vec![
                            (p.0 - half, p.1 - half),
                            (p.0 + half, p.1 - half),
                            (p.0 + half, p.1 + half),
                            (p.0 - half, p.1 + half),
                        ],
                    )?,
                    LineCap::Butt => {}
                }
            }
        }
        return Ok(());
    }

    let n = points.len();
    let segment_count = if subpath.closed { n } else { n - 1 };
    let normal = |a: (f64, f64), b: (f64, f64)| -> (f64, f64) {
        let len = distance(a, b);
        if !len.is_finite() || len == 0.0 {
            return (0.0, 0.0);
        }
        (-(b.1 - a.1) / len * half, (b.0 - a.0) / len * half)
    };

    for i in 0..segment_count {
        let (mut a, mut b) = (points[i], points[(i + 1) % n]);
        let (nx, ny) = normal(a, b);
        if !subpath.closed && style.line_cap == LineCap::Square {
            let (tx, ty) = (ny, -nx);
            if i == 0 {
                a = (a.0 - tx, a.1 - ty);
            }
            if i + 1 == segment_count {
                b = (b.0 + tx, b.1 + ty);
            }
        }
        push_poly(
            out,
            point_count,
            vec![
                (a.0 + nx, a.1 + ny),
                (b.0 + nx, b.1 + ny),
                (b.0 - nx, b.1 - ny),
                (a.0 - nx, a.1 - ny),
            ],
        )?;
    }

    let join_start = if subpath.closed { 0 } else { 1 };
    let join_end = if subpath.closed { n } else { n - 1 };
    for i in join_start..join_end {
        let prev = points[(i + n - 1) % n];
        let at = points[i];
        let next = points[(i + 1) % n];
        match style.line_join {
            LineJoin::Round => {
                push_poly(out, point_count, disc_polygon(at, half, scale))?;
            }
            LineJoin::Bevel | LineJoin::Miter => {
                let n1 = normal(prev, at);
                let n2 = normal(at, next);
                let cross = (at.0 - prev.0) * (next.1 - at.1) - (at.1 - prev.1) * (next.0 - at.0);
                let sign = if cross > 0.0 { -1.0 } else { 1.0 };
                let o1 = (at.0 + sign * n1.0, at.1 + sign * n1.1);
                let o2 = (at.0 + sign * n2.0, at.1 + sign * n2.1);
                let mut poly = vec![at, o1];
                if style.line_join == LineJoin::Miter {
                    let d1 = (at.0 - prev.0, at.1 - prev.1);
                    let d2 = (next.0 - at.0, next.1 - at.1);
                    let det = d1.0 * d2.1 - d1.1 * d2.0;
                    if det.abs() > 1e-12 {
                        let t = ((o2.0 - o1.0) * d2.1 - (o2.1 - o1.1) * d2.0) / det;
                        let tip = (o1.0 + d1.0 * t, o1.1 + d1.1 * t);
                        if distance(tip, at) <= style.miter_limit * half {
                            poly.push(tip);
                        }
                    }
                }
                poly.push(o2);
                push_poly(out, point_count, poly)?;
            }
        }
    }

    if !subpath.closed && style.line_cap == LineCap::Round {
        push_poly(out, point_count, disc_polygon(points[0], half, scale))?;
        push_poly(out, point_count, disc_polygon(points[n - 1], half, scale))?;
    }
    Ok(())
}

/// Test whether `(x, y)` lies inside (or on the boundary of) the union of closed
/// `polygons` under `rule`.
pub(crate) fn point_in_polygons(
    polygons: &[&[(f64, f64)]],
    x: f64,
    y: f64,
    rule: FillRule,
) -> bool {
    let mut winding = 0i32;
    for &poly in polygons {
        let n = poly.len();
        if n < 2 {
            continue;
        }
        for i in 0..n {
            let a = poly[i];
            let b = poly[(i + 1) % n];
            if point_on_segment(a, b, (x, y)) {
                return true;
            }
            if n < 3 {
                continue;
            }
            if a.1 <= y {
                if b.1 > y && is_left(a, b, (x, y)) > 0.0 {
                    winding += 1;
                }
            } else if b.1 <= y && is_left(a, b, (x, y)) < 0.0 {
                winding -= 1;
            }
        }
    }
    match rule {
        FillRule::NonZero => winding != 0,
        FillRule::EvenOdd => winding.rem_euclid(2) == 1,
    }
}

fn is_left(a: (f64, f64), b: (f64, f64), p: (f64, f64)) -> f64 {
    (b.0 - a.0) * (p.1 - a.1) - (p.0 - a.0) * (b.1 - a.1)
}

fn point_on_segment(a: (f64, f64), b: (f64, f64), p: (f64, f64)) -> bool {
    const EPS: f64 = 1e-9;
    let dx = b.0 - a.0;
    let dy = b.1 - a.1;
    let len_sq = dx * dx + dy * dy;
    if len_sq == 0.0 {
        return (p.0 - a.0).abs() <= EPS && (p.1 - a.1).abs() <= EPS;
    }
    let t = ((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len_sq;
    if !(0.0..=1.0).contains(&t) {
        return false;
    }
    let proj_x = a.0 + t * dx;
    let proj_y = a.1 + t * dy;
    let ex = p.0 - proj_x;
    let ey = p.1 - proj_y;
    ex * ex + ey * ey <= EPS * EPS
}

struct SvgScanner<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> SvgScanner<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            bytes: input.as_bytes(),
            at: 0,
        }
    }

    fn skip_separators(&mut self) {
        while let Some(&b) = self.bytes.get(self.at) {
            if b.is_ascii_whitespace() || b == b',' {
                self.at += 1;
            } else {
                break;
            }
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_separators();
        self.bytes.get(self.at).copied()
    }

    fn number(&mut self) -> Option<f64> {
        self.skip_separators();
        let start = self.at;
        let mut end = start;
        let b = self.bytes;
        if matches!(b.get(end), Some(b'+' | b'-')) {
            end += 1;
        }
        let digits = |mut i: usize| {
            while b.get(i).is_some_and(u8::is_ascii_digit) {
                i += 1;
            }
            i
        };
        let whole_end = digits(end);
        let mut fraction = false;
        let mut stop = whole_end;
        if b.get(whole_end) == Some(&b'.') {
            let f = digits(whole_end + 1);
            fraction = f > whole_end + 1;
            stop = f;
        }
        if whole_end == end && !fraction {
            return None;
        }
        if matches!(b.get(stop), Some(b'e' | b'E')) {
            let mut e = stop + 1;
            if matches!(b.get(e), Some(b'+' | b'-')) {
                e += 1;
            }
            let ee = digits(e);
            if ee > e {
                stop = ee;
            }
        }
        let text = std::str::from_utf8(&b[start..stop]).ok()?;
        let n: f64 = text.parse().ok()?;
        self.at = stop;
        n.is_finite().then_some(n)
    }

    fn flag(&mut self) -> Option<bool> {
        match self.peek()? {
            b'0' => {
                self.at += 1;
                Some(false)
            }
            b'1' => {
                self.at += 1;
                Some(true)
            }
            _ => None,
        }
    }
}
