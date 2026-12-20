//! Background values and the `background` shorthand (CSS Backgrounds and
//! Borders Level 3 §3, Candidate Recommendation reviewed 2026-11-08), CSS
//! gradient `<image>` functions (CSS Images 3/4), and the `<position>` type
//! they use (CSS Values 4 §9).
//!
//! Every background longhand except `background-color` is a comma-separated
//! list with one entry per layer.

use std::fmt;

use crate::color::write_number;
use crate::properties::{ident, keywords, length_percentage, nonnegative};
use crate::serialize::serialize_string;
use crate::{Calc, Color, ComponentValue, LengthPercentage, PropertyValue, Token, Value};

/// Maximum color stops accepted in a single CSS gradient function.
pub const MAX_GRADIENT_STOPS: usize = 256;

/// One color stop of a linear or radial gradient: a color with optional start
/// and end `<length-percentage>` positions (CSS Images 4 §4.2).
#[derive(Clone, Debug, PartialEq)]
pub struct ColorStop {
    /// Stop color (may be `currentcolor` before style computation).
    pub color: Color,
    /// Optional first position along the gradient line.
    pub position: Option<LengthPercentage>,
    /// Optional second position for dual-position stops (`red 20% 40%`).
    pub end_position: Option<LengthPercentage>,
}

impl ColorStop {
    /// Apply `map_len` to positions and `map_color` to the stop color.
    pub fn map_lengths_and_colors(
        &self,
        map_len: &dyn Fn(&LengthPercentage) -> LengthPercentage,
        map_color: &dyn Fn(Color) -> Color,
    ) -> Self {
        Self {
            color: map_color(self.color),
            position: self.position.as_ref().map(map_len),
            end_position: self.end_position.as_ref().map(map_len),
        }
    }
}

impl fmt::Display for ColorStop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.color)?;
        if let Some(pos) = &self.position {
            write!(f, " {pos}")?;
        }
        if let Some(end) = &self.end_position {
            write!(f, " {end}")?;
        }
        Ok(())
    }
}

/// Direction of a CSS linear gradient.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LinearDirection {
    /// Explicit angle in degrees (`0deg` is `to top`, `90deg` is `to right`,
    /// `180deg` is `to bottom`).
    Angle(f64),
    /// `to <side-or-corner>`; at least one axis is `Some`.
    ToSideOrCorner {
        /// `left` or `right`, if specified.
        horizontal: Option<PositionSide>,
        /// `top` or `bottom`, if specified.
        vertical: Option<PositionSide>,
    },
}

impl LinearDirection {
    /// Default direction (`to bottom`).
    pub const TO_BOTTOM: Self = Self::ToSideOrCorner {
        horizontal: None,
        vertical: Some(PositionSide::Bottom),
    };
}

impl fmt::Display for LinearDirection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Angle(deg) => {
                write_number(f, deg)?;
                f.write_str("deg")
            }
            Self::ToSideOrCorner {
                horizontal,
                vertical,
            } => {
                f.write_str("to")?;
                if let Some(h) = horizontal {
                    write!(f, " {}", h.name())?;
                }
                if let Some(v) = vertical {
                    write!(f, " {}", v.name())?;
                }
                Ok(())
            }
        }
    }
}

/// A parsed `linear-gradient()` or `repeating-linear-gradient()`.
#[derive(Clone, Debug, PartialEq)]
pub struct LinearGradient {
    /// Whether this is `repeating-linear-gradient()`.
    pub repeating: bool,
    /// Gradient line direction.
    pub direction: LinearDirection,
    /// Ordered color stops (at least two).
    pub stops: Vec<ColorStop>,
}

impl fmt::Display for LinearGradient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.repeating {
            "repeating-linear-gradient("
        } else {
            "linear-gradient("
        })?;
        write!(f, "{}, ", self.direction)?;
        write_list(f, &self.stops)?;
        f.write_str(")")
    }
}

/// Ending shape of a radial gradient.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RadialShape {
    /// `circle`.
    Circle,
    /// `ellipse`.
    Ellipse,
}

impl fmt::Display for RadialShape {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Circle => "circle",
            Self::Ellipse => "ellipse",
        })
    }
}

keywords! {
    /// Extent keyword of a radial gradient (`<extent-keyword>`).
    RadialExtent {
        ClosestSide => "closest-side",
        FarthestSide => "farthest-side",
        ClosestCorner => "closest-corner",
        FarthestCorner => "farthest-corner",
    }
}

/// Size of a radial gradient's ending shape.
#[derive(Clone, Debug, PartialEq)]
pub enum RadialSize {
    /// An extent keyword (`closest-side`, `farthest-corner`, etc.).
    Extent(RadialExtent),
    /// Explicit circle radius (`<length>`).
    CircleLength(LengthPercentage),
    /// Explicit ellipse horizontal and vertical radii (`<length-percentage>{2}`).
    EllipseRadii(LengthPercentage, LengthPercentage),
}

impl fmt::Display for RadialSize {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Extent(e) => write!(f, "{e}"),
            Self::CircleLength(r) => write!(f, "{r}"),
            Self::EllipseRadii(rx, ry) => write!(f, "{rx} {ry}"),
        }
    }
}

/// A parsed `radial-gradient()` or `repeating-radial-gradient()`.
#[derive(Clone, Debug, PartialEq)]
pub struct RadialGradient {
    /// Whether this is `repeating-radial-gradient()`.
    pub repeating: bool,
    /// Circle or ellipse ending shape.
    pub shape: RadialShape,
    /// Size of the ending shape.
    pub size: RadialSize,
    /// Center position (`at <position>`, defaults to `50% 50%`).
    pub center: PositionValue,
    /// Ordered color stops (at least two).
    pub stops: Vec<ColorStop>,
}

impl fmt::Display for RadialGradient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.repeating {
            "repeating-radial-gradient("
        } else {
            "radial-gradient("
        })?;
        write!(f, "{} {} at {}, ", self.shape, self.size, self.center)?;
        write_list(f, &self.stops)?;
        f.write_str(")")
    }
}

/// An angle (in degrees) or percentage for a conic gradient stop.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AnglePercentage {
    /// Angle in degrees.
    Angle(f64),
    /// Percentage of a full `360deg` turn (`0`–`100`).
    Percentage(f64),
}

impl AnglePercentage {
    /// Convert this stop position to degrees (`100% == 360deg`).
    pub fn to_degrees(self) -> f64 {
        match self {
            Self::Angle(deg) => deg,
            Self::Percentage(p) => p * 3.6,
        }
    }
}

impl fmt::Display for AnglePercentage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Angle(deg) => {
                write_number(f, deg)?;
                f.write_str("deg")
            }
            Self::Percentage(p) => {
                write_number(f, p)?;
                f.write_str("%")
            }
        }
    }
}

/// One color stop of a conic gradient: a color with optional angle/percentage
/// start and end positions.
#[derive(Clone, Debug, PartialEq)]
pub struct ConicColorStop {
    /// Stop color.
    pub color: Color,
    /// Optional first angular position.
    pub position: Option<AnglePercentage>,
    /// Optional second angular position for dual-position stops.
    pub end_position: Option<AnglePercentage>,
}

impl fmt::Display for ConicColorStop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.color)?;
        if let Some(pos) = &self.position {
            write!(f, " {pos}")?;
        }
        if let Some(end) = &self.end_position {
            write!(f, " {end}")?;
        }
        Ok(())
    }
}

/// A parsed `conic-gradient()` or `repeating-conic-gradient()`.
#[derive(Clone, Debug, PartialEq)]
pub struct ConicGradient {
    /// Whether this is `repeating-conic-gradient()`.
    pub repeating: bool,
    /// Starting angle in degrees (`from <angle>`, default `0`).
    pub from_angle: f64,
    /// Center position (`at <position>`, defaults to `50% 50%`).
    pub center: PositionValue,
    /// Ordered color stops (at least two).
    pub stops: Vec<ConicColorStop>,
}

impl fmt::Display for ConicGradient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.repeating {
            "repeating-conic-gradient("
        } else {
            "conic-gradient("
        })?;
        f.write_str("from ")?;
        write_number(f, self.from_angle)?;
        write!(f, "deg at {}, ", self.center)?;
        write_list(f, &self.stops)?;
        f.write_str(")")
    }
}

/// One `<image>` value (`background-image`, `border-image-source`,
/// `mask-image`).
#[derive(Clone, Debug, PartialEq)]
pub enum Image {
    /// `none`.
    None,
    /// `url(...)`: as written when parsed, absolute once the style system
    /// resolves it against the declaring sheet's base URL.
    Url(String),
    /// `linear-gradient(...)` or `repeating-linear-gradient(...)`.
    LinearGradient(Box<LinearGradient>),
    /// `radial-gradient(...)` or `repeating-radial-gradient(...)`.
    RadialGradient(Box<RadialGradient>),
    /// `conic-gradient(...)` or `repeating-conic-gradient(...)`.
    ConicGradient(Box<ConicGradient>),
}

impl Image {
    /// Map every length-percentage and color inside a gradient image for
    /// computed value resolution.
    pub fn map_lengths_and_colors(
        &self,
        map_len: &dyn Fn(&LengthPercentage) -> LengthPercentage,
        map_nonneg: &dyn Fn(&LengthPercentage) -> LengthPercentage,
        map_color: &dyn Fn(Color) -> Color,
    ) -> Self {
        let map_pos = |p: &PositionValue| PositionValue {
            x: PositionComponent::Offset(map_len(&p.x.to_offset())),
            y: PositionComponent::Offset(map_len(&p.y.to_offset())),
        };
        match self {
            Self::None => Self::None,
            Self::Url(u) => Self::Url(u.clone()),
            Self::LinearGradient(g) => Self::LinearGradient(Box::new(LinearGradient {
                repeating: g.repeating,
                direction: g.direction,
                stops: g
                    .stops
                    .iter()
                    .map(|s| s.map_lengths_and_colors(map_len, map_color))
                    .collect(),
            })),
            Self::RadialGradient(g) => Self::RadialGradient(Box::new(RadialGradient {
                repeating: g.repeating,
                shape: g.shape,
                size: match &g.size {
                    RadialSize::Extent(e) => RadialSize::Extent(*e),
                    RadialSize::CircleLength(r) => RadialSize::CircleLength(map_nonneg(r)),
                    RadialSize::EllipseRadii(rx, ry) => {
                        RadialSize::EllipseRadii(map_nonneg(rx), map_nonneg(ry))
                    }
                },
                center: map_pos(&g.center),
                stops: g
                    .stops
                    .iter()
                    .map(|s| s.map_lengths_and_colors(map_len, map_color))
                    .collect(),
            })),
            Self::ConicGradient(g) => Self::ConicGradient(Box::new(ConicGradient {
                repeating: g.repeating,
                from_angle: g.from_angle,
                center: map_pos(&g.center),
                stops: g
                    .stops
                    .iter()
                    .map(|s| ConicColorStop {
                        color: map_color(s.color),
                        position: s.position,
                        end_position: s.end_position,
                    })
                    .collect(),
            })),
        }
    }
}

impl fmt::Display for Image {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => f.write_str("none"),
            Self::Url(url) => {
                f.write_str("url(")?;
                serialize_string(f, url)?;
                f.write_str(")")
            }
            Self::LinearGradient(g) => write!(f, "{g}"),
            Self::RadialGradient(g) => write!(f, "{g}"),
            Self::ConicGradient(g) => write!(f, "{g}"),
        }
    }
}

/// The side a `<position>` component is measured from.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PositionSide {
    /// `left`.
    Left,
    /// `right`.
    Right,
    /// `top`.
    Top,
    /// `bottom`.
    Bottom,
}

impl PositionSide {
    fn name(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
            Self::Top => "top",
            Self::Bottom => "bottom",
        }
    }

    fn horizontal(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }
}

/// One axis of a `<position>`.
#[derive(Clone, Debug, PartialEq)]
pub enum PositionComponent {
    /// `center`.
    Center,
    /// A side keyword with an optional offset from it.
    Side(PositionSide, Option<LengthPercentage>),
    /// An offset from the left or top edge. Computed positions always use
    /// this form.
    Offset(LengthPercentage),
}

impl PositionComponent {
    /// The offset from the left/top edge (`right 10px` is
    /// `calc(100% - 10px)`).
    pub fn to_offset(&self) -> LengthPercentage {
        match self {
            Self::Center => LengthPercentage::Percentage(50.0),
            Self::Offset(lp) => lp.clone(),
            Self::Side(PositionSide::Left | PositionSide::Top, offset) => {
                offset.clone().unwrap_or(LengthPercentage::Percentage(0.0))
            }
            Self::Side(PositionSide::Right | PositionSide::Bottom, offset) => match offset {
                None => LengthPercentage::Percentage(100.0),
                Some(offset) => Calc::hundred_percent_minus(offset),
            },
        }
    }
}

impl fmt::Display for PositionComponent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Center => f.write_str("center"),
            Self::Side(side, None) => f.write_str(side.name()),
            Self::Side(side, Some(offset)) => write!(f, "{} {offset}", side.name()),
            Self::Offset(lp) => write!(f, "{lp}"),
        }
    }
}

/// A `<position>` (as `<bg-position>`): a horizontal and a vertical component.
#[derive(Clone, Debug, PartialEq)]
pub struct PositionValue {
    /// The horizontal component.
    pub x: PositionComponent,
    /// The vertical component.
    pub y: PositionComponent,
}

impl PositionValue {
    /// `0% 0%`, the initial `background-position`.
    pub fn top_left() -> Self {
        Self {
            x: PositionComponent::Offset(LengthPercentage::Percentage(0.0)),
            y: PositionComponent::Offset(LengthPercentage::Percentage(0.0)),
        }
    }

    /// `50% 50%`, the initial `object-position` and default gradient center.
    pub fn center() -> Self {
        Self {
            x: PositionComponent::Offset(LengthPercentage::Percentage(50.0)),
            y: PositionComponent::Offset(LengthPercentage::Percentage(50.0)),
        }
    }
}

impl fmt::Display for PositionValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.x, self.y)
    }
}

/// A position token: a keyword or a length-percentage.
enum Item {
    Keyword(Option<PositionSide>),
    Offset(LengthPercentage),
}

fn item(value: &Value, quirks: bool) -> Option<Item> {
    if let Some(name) = ident(value) {
        return Some(Item::Keyword(Some(
            match name.to_ascii_lowercase().as_str() {
                "center" => return Some(Item::Keyword(None)),
                "left" => PositionSide::Left,
                "right" => PositionSide::Right,
                "top" => PositionSide::Top,
                "bottom" => PositionSide::Bottom,
                _ => return None,
            },
        )));
    }
    if quirks {
        if let Some(Token::Number(n)) = value.token() {
            return Some(Item::Offset(LengthPercentage::Length(crate::Length::px(
                n.value,
            ))));
        }
    }
    length_percentage(value).map(Item::Offset)
}

/// Whether a component may be horizontal (`vertical` false) or vertical.
fn fits(component: &PositionComponent, vertical: bool) -> bool {
    match component {
        PositionComponent::Side(side, _) => side.horizontal() != vertical,
        _ => true,
    }
}

/// Parse a `<bg-position>` that spans exactly `parts` (1 to 4 values).
pub(crate) fn position(parts: &[&Value]) -> Option<PositionValue> {
    position_quirks(parts, false)
}

/// Parse a `<bg-position>`, optionally accepting unitless pixel lengths in
/// CSS Quirks Mode §3.2.
pub(crate) fn position_quirks(parts: &[&Value], quirks: bool) -> Option<PositionValue> {
    let items: Vec<Item> = parts
        .iter()
        .map(|v| item(v, quirks))
        .collect::<Option<_>>()?;
    let component = |item: &Item| match item {
        Item::Keyword(None) => PositionComponent::Center,
        Item::Keyword(Some(side)) => PositionComponent::Side(*side, None),
        Item::Offset(lp) => PositionComponent::Offset(lp.clone()),
    };
    let (x, y) = match items.as_slice() {
        [one] => {
            let c = component(one);
            match c {
                PositionComponent::Side(side, _) if !side.horizontal() => {
                    (PositionComponent::Center, c)
                }
                _ => (c, PositionComponent::Center),
            }
        }
        [a, b] => {
            let (mut x, mut y) = (component(a), component(b));
            // Two keywords may come in either order.
            if matches!((a, b), (Item::Keyword(_), Item::Keyword(_)))
                && (!fits(&x, false) || !fits(&y, true))
            {
                std::mem::swap(&mut x, &mut y);
            }
            (x, y)
        }
        [_, _, _] | [_, _, _, _] => {
            // `[center | side offset?] && [center | side offset?]`.
            let mut groups = Vec::with_capacity(2);
            let mut i = 0;
            while i < items.len() {
                let Item::Keyword(keyword) = &items[i] else {
                    return None;
                };
                let offset = match (keyword, items.get(i + 1)) {
                    (Some(_), Some(Item::Offset(lp))) => Some(lp.clone()),
                    _ => None,
                };
                i += if offset.is_some() { 2 } else { 1 };
                groups.push(match keyword {
                    None => PositionComponent::Center,
                    Some(side) => PositionComponent::Side(*side, offset),
                });
            }
            let [mut x, mut y]: [PositionComponent; 2] = groups.try_into().ok()?;
            if !fits(&x, false) || !fits(&y, true) {
                std::mem::swap(&mut x, &mut y);
            }
            (x, y)
        }
        _ => return None,
    };
    (fits(&x, false) && fits(&y, true)).then_some(PositionValue { x, y })
}

/// `background-size` for one layer.
#[derive(Clone, Debug, PartialEq)]
pub enum BackgroundSize {
    /// `cover`.
    Cover,
    /// `contain`.
    Contain,
    /// A width and height, each `auto` (`None`) or a nonnegative
    /// length-percentage.
    Explicit(Option<LengthPercentage>, Option<LengthPercentage>),
}

impl BackgroundSize {
    /// `auto auto`, the initial value.
    pub const AUTO: Self = Self::Explicit(None, None);
}

impl fmt::Display for BackgroundSize {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let side = |f: &mut fmt::Formatter<'_>, v: &Option<LengthPercentage>| match v {
            None => f.write_str("auto"),
            Some(lp) => write!(f, "{lp}"),
        };
        match self {
            Self::Cover => f.write_str("cover"),
            Self::Contain => f.write_str("contain"),
            Self::Explicit(w, h) => {
                side(f, w)?;
                // A single value means `<w> auto`; CSSOM writes both sides
                // unless both are `auto` (as browsers serialize it).
                if w.is_some() || h.is_some() {
                    f.write_str(" ")?;
                    side(f, h)?;
                }
                Ok(())
            }
        }
    }
}

fn size_side(value: &Value) -> Option<Option<LengthPercentage>> {
    if ident(value).is_some_and(|i| i.eq_ignore_ascii_case("auto")) {
        return Some(None);
    }
    nonnegative(value).map(Some)
}

/// Parse a `<bg-size>` that spans exactly `parts`.
pub(crate) fn size(parts: &[&Value]) -> Option<BackgroundSize> {
    match parts {
        [one] => match ident(one).map(str::to_ascii_lowercase).as_deref() {
            Some("cover") => Some(BackgroundSize::Cover),
            Some("contain") => Some(BackgroundSize::Contain),
            _ => Some(BackgroundSize::Explicit(size_side(one)?, None)),
        },
        // `<w> auto` is the same value as `<w>`, and serializes as it.
        [w, h] => Some(BackgroundSize::Explicit(size_side(w)?, size_side(h)?)),
        _ => None,
    }
}

keywords! {
    /// One axis of a `<repeat-style>`.
    RepeatStyle {
        Repeat => "repeat",
        Space => "space",
        Round => "round",
        NoRepeat => "no-repeat",
    }
}

/// `background-repeat` for one layer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BackgroundRepeat {
    /// Horizontal repetition.
    pub x: RepeatStyle,
    /// Vertical repetition.
    pub y: RepeatStyle,
}

impl BackgroundRepeat {
    /// `repeat`, the initial value.
    pub const REPEAT: Self = Self {
        x: RepeatStyle::Repeat,
        y: RepeatStyle::Repeat,
    };
}

impl fmt::Display for BackgroundRepeat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.x, self.y) {
            (x, y) if x == y => f.write_str(x.name()),
            (RepeatStyle::Repeat, RepeatStyle::NoRepeat) => f.write_str("repeat-x"),
            (RepeatStyle::NoRepeat, RepeatStyle::Repeat) => f.write_str("repeat-y"),
            (x, y) => write!(f, "{x} {y}"),
        }
    }
}

/// Parse a `<repeat-style>` that spans exactly `parts`.
pub(crate) fn repeat(parts: &[&Value]) -> Option<BackgroundRepeat> {
    match parts {
        [one] => {
            let name = ident(one)?.to_ascii_lowercase();
            match name.as_str() {
                "repeat-x" => Some(BackgroundRepeat {
                    x: RepeatStyle::Repeat,
                    y: RepeatStyle::NoRepeat,
                }),
                "repeat-y" => Some(BackgroundRepeat {
                    x: RepeatStyle::NoRepeat,
                    y: RepeatStyle::Repeat,
                }),
                _ => {
                    let style = RepeatStyle::from_name(&name)?;
                    Some(BackgroundRepeat { x: style, y: style })
                }
            }
        }
        [x, y] => Some(BackgroundRepeat {
            x: RepeatStyle::from_name(ident(x)?)?,
            y: RepeatStyle::from_name(ident(y)?)?,
        }),
        _ => None,
    }
}

keywords! {
    /// `background-attachment` for one layer.
    Attachment {
        Scroll => "scroll",
        Fixed => "fixed",
        Local => "local",
    }
}

keywords! {
    /// A `<visual-box>`, for `background-origin` and `background-clip`.
    VisualBox {
        BorderBox => "border-box",
        PaddingBox => "padding-box",
        ContentBox => "content-box",
    }
}

/// Parse one linear/radial color stop (`<color> [<length-percentage>{1,2}]?`).
fn color_stop(parts: &[&Value]) -> Option<ColorStop> {
    match parts {
        [c] => Some(ColorStop {
            color: Color::parse(c)?,
            position: None,
            end_position: None,
        }),
        [c, p1] => Some(ColorStop {
            color: Color::parse(c)?,
            position: Some(length_percentage(p1)?),
            end_position: None,
        }),
        [c, p1, p2] => Some(ColorStop {
            color: Color::parse(c)?,
            position: Some(length_percentage(p1)?),
            end_position: Some(length_percentage(p2)?),
        }),
        _ => None,
    }
}

/// Parse an `<angle-percentage>` for conic gradient stops.
fn angle_percentage(value: &Value) -> Option<AnglePercentage> {
    if let Some(Token::Percentage(p)) = value.token() {
        return p
            .value
            .is_finite()
            .then_some(AnglePercentage::Percentage(p.value));
    }
    crate::transform::angle(value).map(AnglePercentage::Angle)
}

/// Parse one conic color stop (`<color> [<angle-percentage>{1,2}]?`).
fn conic_color_stop(parts: &[&Value]) -> Option<ConicColorStop> {
    match parts {
        [c] => Some(ConicColorStop {
            color: Color::parse(c)?,
            position: None,
            end_position: None,
        }),
        [c, p1] => Some(ConicColorStop {
            color: Color::parse(c)?,
            position: Some(angle_percentage(p1)?),
            end_position: None,
        }),
        [c, p1, p2] => Some(ConicColorStop {
            color: Color::parse(c)?,
            position: Some(angle_percentage(p1)?),
            end_position: Some(angle_percentage(p2)?),
        }),
        _ => None,
    }
}

/// Parse a `linear-gradient()` direction prelude (`<angle>` or `to <side-or-corner>`).
fn linear_direction(parts: &[&Value]) -> Option<LinearDirection> {
    if let [single] = parts {
        if let Some(deg) = crate::transform::angle(single) {
            return Some(LinearDirection::Angle(deg));
        }
    }
    let first = parts.first().and_then(|v| ident(v))?;
    if !first.eq_ignore_ascii_case("to") {
        return None;
    }
    let rest = &parts[1..];
    if rest.is_empty() || rest.len() > 2 {
        return None;
    }
    let mut horizontal = None;
    let mut vertical = None;
    for part in rest {
        let kw = ident(part)?.to_ascii_lowercase();
        match kw.as_str() {
            "left" => {
                if horizontal.is_some() {
                    return None;
                }
                horizontal = Some(PositionSide::Left);
            }
            "right" => {
                if horizontal.is_some() {
                    return None;
                }
                horizontal = Some(PositionSide::Right);
            }
            "top" => {
                if vertical.is_some() {
                    return None;
                }
                vertical = Some(PositionSide::Top);
            }
            "bottom" => {
                if vertical.is_some() {
                    return None;
                }
                vertical = Some(PositionSide::Bottom);
            }
            _ => return None,
        }
    }
    Some(LinearDirection::ToSideOrCorner {
        horizontal,
        vertical,
    })
}

/// Parse a legacy prefixed linear gradient direction (`<angle>`, `to <side>`,
/// or pre-standard starting `<side-or-corner>` without `to`).
fn legacy_linear_direction(parts: &[&Value]) -> Option<LinearDirection> {
    if let [single] = parts {
        if let Some(deg) = crate::transform::angle(single) {
            return Some(LinearDirection::Angle((90.0 - deg).rem_euclid(360.0)));
        }
    }
    if let Some(standard) = linear_direction(parts) {
        return Some(standard);
    }
    if parts.is_empty() || parts.len() > 2 {
        return None;
    }
    // Pre-standard `-webkit-linear-gradient(top, ...)` names the starting
    // side or corner, which is the opposite of standard `to <side-or-corner>`.
    let mut horizontal = None;
    let mut vertical = None;
    for part in parts {
        let kw = ident(part)?.to_ascii_lowercase();
        match kw.as_str() {
            "left" => {
                if horizontal.is_some() {
                    return None;
                }
                horizontal = Some(PositionSide::Right);
            }
            "right" => {
                if horizontal.is_some() {
                    return None;
                }
                horizontal = Some(PositionSide::Left);
            }
            "top" => {
                if vertical.is_some() {
                    return None;
                }
                vertical = Some(PositionSide::Bottom);
            }
            "bottom" => {
                if vertical.is_some() {
                    return None;
                }
                vertical = Some(PositionSide::Top);
            }
            _ => return None,
        }
    }
    Some(LinearDirection::ToSideOrCorner {
        horizontal,
        vertical,
    })
}

fn parse_linear_gradient(
    arguments: &[Value],
    repeating: bool,
    legacy_prefixed: bool,
) -> Option<Image> {
    let args: Vec<&Value> = arguments.iter().filter(|v| !v.is_whitespace()).collect();
    let groups = layers(&args)?;
    let parsed_dir = if legacy_prefixed {
        legacy_linear_direction(groups[0])
    } else {
        linear_direction(groups[0])
    };
    let (direction, stop_groups) = match parsed_dir {
        Some(dir) => (dir, &groups[1..]),
        None => (LinearDirection::TO_BOTTOM, &groups[..]),
    };
    if stop_groups.len() < 2 || stop_groups.len() > MAX_GRADIENT_STOPS {
        return None;
    }
    let stops: Vec<ColorStop> = stop_groups
        .iter()
        .map(|g| color_stop(g))
        .collect::<Option<_>>()?;
    Some(Image::LinearGradient(Box::new(LinearGradient {
        repeating,
        direction,
        stops,
    })))
}

/// Parse shape and size keywords/lengths of a radial gradient prelude.
fn radial_shape_and_size(
    parts: &[&Value],
    legacy_keywords: bool,
) -> Option<(RadialShape, RadialSize)> {
    let mut shape: Option<RadialShape> = None;
    let mut extent: Option<RadialExtent> = None;
    let mut explicit_lengths: Vec<LengthPercentage> = Vec::new();
    for part in parts {
        if let Some(name) = ident(part) {
            if name.eq_ignore_ascii_case("circle") {
                if shape.is_some() {
                    return None;
                }
                shape = Some(RadialShape::Circle);
                continue;
            }
            if name.eq_ignore_ascii_case("ellipse") {
                if shape.is_some() {
                    return None;
                }
                shape = Some(RadialShape::Ellipse);
                continue;
            }
            let parsed_extent = RadialExtent::from_name(name).or_else(|| {
                if !legacy_keywords {
                    return None;
                }
                match name.to_ascii_lowercase().as_str() {
                    "contain" => Some(RadialExtent::ClosestSide),
                    "cover" => Some(RadialExtent::FarthestCorner),
                    _ => None,
                }
            });
            if let Some(e) = parsed_extent {
                if extent.is_some() || !explicit_lengths.is_empty() {
                    return None;
                }
                extent = Some(e);
                continue;
            }
            return None;
        }
        if extent.is_some() || explicit_lengths.len() >= 2 {
            return None;
        }
        explicit_lengths.push(nonnegative(part)?);
    }

    match (shape, extent, explicit_lengths.as_slice()) {
        (s, Some(e), []) => Some((s.unwrap_or(RadialShape::Ellipse), RadialSize::Extent(e))),
        (s, None, []) => Some((
            s.unwrap_or(RadialShape::Ellipse),
            RadialSize::Extent(RadialExtent::FarthestCorner),
        )),
        (None | Some(RadialShape::Circle), None, [r]) => {
            if matches!(r, LengthPercentage::Percentage(_)) {
                return None;
            }
            Some((RadialShape::Circle, RadialSize::CircleLength(r.clone())))
        }
        (None | Some(RadialShape::Ellipse), None, [rx, ry]) => Some((
            RadialShape::Ellipse,
            RadialSize::EllipseRadii(rx.clone(), ry.clone()),
        )),
        _ => None,
    }
}

/// Parse the optional first comma-group of a `radial-gradient()`:
/// `[ <ending-shape> || <size> ]? [ at <position> ]?`.
fn radial_prelude(
    parts: &[&Value],
    legacy_keywords: bool,
) -> Option<(RadialShape, RadialSize, PositionValue)> {
    if parts.is_empty() {
        return None;
    }
    let at_pos = parts
        .iter()
        .position(|v| ident(v).is_some_and(|i| i.eq_ignore_ascii_case("at")));
    let (before_at, center) = match at_pos {
        Some(i) => (&parts[..i], position(&parts[i + 1..])?),
        None => (parts, PositionValue::center()),
    };
    let (resolved_shape, resolved_size) = radial_shape_and_size(before_at, legacy_keywords)?;
    Some((resolved_shape, resolved_size, center))
}

fn parse_radial_gradient(
    arguments: &[Value],
    repeating: bool,
    legacy_prefixed: bool,
) -> Option<Image> {
    let args: Vec<&Value> = arguments.iter().filter(|v| !v.is_whitespace()).collect();
    let groups = layers(&args)?;
    let (shape, size, center, stop_groups) = match radial_prelude(groups[0], legacy_prefixed) {
        Some((sh, sz, c)) => (sh, sz, c, &groups[1..]),
        None if legacy_prefixed => {
            if let Some(pos) = position(groups[0]) {
                if groups.len() > 2 {
                    if let Some((sh, sz)) = radial_shape_and_size(groups[1], true) {
                        (sh, sz, pos, &groups[2..])
                    } else {
                        (
                            RadialShape::Ellipse,
                            RadialSize::Extent(RadialExtent::FarthestCorner),
                            pos,
                            &groups[1..],
                        )
                    }
                } else {
                    (
                        RadialShape::Ellipse,
                        RadialSize::Extent(RadialExtent::FarthestCorner),
                        pos,
                        &groups[1..],
                    )
                }
            } else {
                (
                    RadialShape::Ellipse,
                    RadialSize::Extent(RadialExtent::FarthestCorner),
                    PositionValue::center(),
                    &groups[..],
                )
            }
        }
        None => (
            RadialShape::Ellipse,
            RadialSize::Extent(RadialExtent::FarthestCorner),
            PositionValue::center(),
            &groups[..],
        ),
    };
    if stop_groups.len() < 2 || stop_groups.len() > MAX_GRADIENT_STOPS {
        return None;
    }
    let stops: Vec<ColorStop> = stop_groups
        .iter()
        .map(|g| color_stop(g))
        .collect::<Option<_>>()?;
    Some(Image::RadialGradient(Box::new(RadialGradient {
        repeating,
        shape,
        size,
        center,
        stops,
    })))
}

/// Parse the optional first comma-group of a `conic-gradient()`:
/// `[ from <angle> ]? [ at <position> ]?`.
fn conic_prelude(parts: &[&Value]) -> Option<(f64, PositionValue)> {
    if parts.is_empty() {
        return None;
    }
    let mut idx = 0;
    let mut from_angle = 0.0;
    let mut saw_any = false;
    if parts
        .get(idx)
        .and_then(|v| ident(v))
        .is_some_and(|i| i.eq_ignore_ascii_case("from"))
    {
        from_angle = crate::transform::angle(parts.get(idx + 1)?)?;
        idx += 2;
        saw_any = true;
    }
    let mut center = PositionValue::center();
    if parts
        .get(idx)
        .and_then(|v| ident(v))
        .is_some_and(|i| i.eq_ignore_ascii_case("at"))
    {
        center = position(&parts[idx + 1..])?;
        idx = parts.len();
        saw_any = true;
    }
    (saw_any && idx == parts.len()).then_some((from_angle, center))
}

fn parse_conic_gradient(arguments: &[Value], repeating: bool) -> Option<Image> {
    let args: Vec<&Value> = arguments.iter().filter(|v| !v.is_whitespace()).collect();
    let groups = layers(&args)?;
    let (from_angle, center, stop_groups) = match conic_prelude(groups[0]) {
        Some((a, c)) => (a, c, &groups[1..]),
        None => (0.0, PositionValue::center(), &groups[..]),
    };
    if stop_groups.len() < 2 || stop_groups.len() > MAX_GRADIENT_STOPS {
        return None;
    }
    let stops: Vec<ConicColorStop> = stop_groups
        .iter()
        .map(|g| conic_color_stop(g))
        .collect::<Option<_>>()?;
    Some(Image::ConicGradient(Box::new(ConicGradient {
        repeating,
        from_angle,
        center,
        stops,
    })))
}

/// Parse an `<image>` (`none`, `url(...)`, or a CSS gradient function) from
/// one value.
pub(crate) fn image(value: &Value) -> Option<Image> {
    match &value.value {
        ComponentValue::Token(Token::Ident(name)) if name.eq_ignore_ascii_case("none") => {
            Some(Image::None)
        }
        ComponentValue::Token(Token::Url(url)) => Some(Image::Url(url.clone())),
        ComponentValue::Function { name, arguments } => match name.to_ascii_lowercase().as_str() {
            "url" => {
                let mut args = arguments.iter().filter(|v| !v.is_whitespace());
                match (args.next().and_then(Value::token), args.next()) {
                    (Some(Token::String(url)), None) => Some(Image::Url(url.clone())),
                    _ => None,
                }
            }
            "linear-gradient" => parse_linear_gradient(arguments, false, false),
            "-webkit-linear-gradient" | "-moz-linear-gradient" => {
                parse_linear_gradient(arguments, false, true)
            }
            "repeating-linear-gradient" => parse_linear_gradient(arguments, true, false),
            "-webkit-repeating-linear-gradient" | "-moz-repeating-linear-gradient" => {
                parse_linear_gradient(arguments, true, true)
            }
            "radial-gradient" => parse_radial_gradient(arguments, false, false),
            "-webkit-radial-gradient" | "-moz-radial-gradient" => {
                parse_radial_gradient(arguments, false, true)
            }
            "repeating-radial-gradient" => parse_radial_gradient(arguments, true, false),
            "-webkit-repeating-radial-gradient" | "-moz-repeating-radial-gradient" => {
                parse_radial_gradient(arguments, true, true)
            }
            "conic-gradient" => parse_conic_gradient(arguments, false),
            "repeating-conic-gradient" => parse_conic_gradient(arguments, true),
            _ => None,
        },
        _ => None,
    }
}

/// Split a value list into its comma-separated entries, rejecting empty ones.
pub(crate) fn layers<'a, 'b>(parts: &'b [&'a Value]) -> Option<Vec<&'b [&'a Value]>> {
    let pieces: Vec<&[&Value]> = parts.split(|v| v.token() == Some(&Token::Comma)).collect();
    pieces.iter().all(|p| !p.is_empty()).then_some(pieces)
}

/// Parse a list-valued background longhand with `entry` per layer.
pub(crate) fn list<T>(parts: &[&Value], entry: impl Fn(&[&Value]) -> Option<T>) -> Option<Vec<T>> {
    layers(parts)?.into_iter().map(entry).collect()
}

/// One parsed layer of the `background` shorthand.
struct Layer {
    image: Option<Image>,
    position: Option<PositionValue>,
    size: Option<BackgroundSize>,
    repeat: Option<BackgroundRepeat>,
    attachment: Option<Attachment>,
    origin: Option<VisualBox>,
    clip: Option<VisualBox>,
    color: Option<Color>,
}

fn layer(parts: &[&Value], last: bool, quirks: bool) -> Option<Layer> {
    let mut l = Layer {
        image: None,
        position: None,
        size: None,
        repeat: None,
        attachment: None,
        origin: None,
        clip: None,
        color: None,
    };
    let mut i = 0;
    'next: while i < parts.len() {
        let rest = &parts[i..];
        if l.image.is_none() {
            if let Some(img) = image(rest[0]) {
                l.image = Some(img);
                i += 1;
                continue;
            }
        }
        if l.position.is_none() {
            for n in (1..=rest.len().min(4)).rev() {
                let Some(pos) = position(&rest[..n]) else {
                    continue;
                };
                l.position = Some(pos);
                i += n;
                if parts.get(i).and_then(|v| v.token()) == Some(&Token::Delim('/')) {
                    let after = &parts[i + 1..];
                    let (s, used) = [2, 1]
                        .into_iter()
                        .filter(|&n| n <= after.len())
                        .find_map(|n| size(&after[..n]).map(|s| (s, n)))?;
                    l.size = Some(s);
                    i += 1 + used;
                }
                continue 'next;
            }
        }
        if l.repeat.is_none() {
            for n in [2, 1] {
                if let Some(r) = rest.get(..n).and_then(repeat) {
                    l.repeat = Some(r);
                    i += n;
                    continue 'next;
                }
            }
        }
        if l.attachment.is_none() {
            if let Some(a) = ident(rest[0]).and_then(Attachment::from_name) {
                l.attachment = Some(a);
                i += 1;
                continue;
            }
        }
        if let Some(b) = ident(rest[0]).and_then(VisualBox::from_name) {
            if l.origin.is_none() {
                l.origin = Some(b);
            } else if l.clip.is_none() {
                l.clip = Some(b);
            } else {
                return None;
            }
            i += 1;
            continue;
        }
        if last && l.color.is_none() {
            let parsed_color = if quirks {
                Color::parse_quirky(rest[0])
            } else {
                Color::parse(rest[0])
            };
            if let Some(c) = parsed_color {
                l.color = Some(c);
                i += 1;
                continue;
            }
        }
        return None;
    }
    Some(l)
}

/// Expand the `background` shorthand into its eight longhands, in the order
/// of [`crate::PropertyId`]'s background longhands: color, image, position,
/// size, repeat, attachment, origin, clip.
pub(crate) fn shorthand_quirks(parts: &[&Value], quirks: bool) -> Option<Vec<PropertyValue>> {
    let pieces = layers(parts)?;
    let count = pieces.len();
    let mut images = Vec::with_capacity(count);
    let mut positions = Vec::with_capacity(count);
    let mut sizes = Vec::with_capacity(count);
    let mut repeats = Vec::with_capacity(count);
    let mut attachments = Vec::with_capacity(count);
    let mut origins = Vec::with_capacity(count);
    let mut clips = Vec::with_capacity(count);
    let mut color = Color::named("transparent").expect("named color");
    for (index, piece) in pieces.into_iter().enumerate() {
        let l = layer(piece, index + 1 == count, quirks)?;
        images.push(l.image.unwrap_or(Image::None));
        positions.push(l.position.unwrap_or_else(PositionValue::top_left));
        sizes.push(l.size.unwrap_or(BackgroundSize::AUTO));
        repeats.push(l.repeat.unwrap_or(BackgroundRepeat::REPEAT));
        attachments.push(l.attachment.unwrap_or(Attachment::Scroll));
        // One box sets both origin and clip.
        origins.push(l.origin.unwrap_or(VisualBox::PaddingBox));
        clips.push(l.clip.or(l.origin).unwrap_or(VisualBox::BorderBox));
        if let Some(c) = l.color {
            color = c;
        }
    }
    Some(vec![
        PropertyValue::Color(color),
        PropertyValue::BackgroundImage(images),
        PropertyValue::BackgroundPosition(positions),
        PropertyValue::BackgroundSize(sizes),
        PropertyValue::BackgroundRepeat(repeats),
        PropertyValue::BackgroundAttachment(attachments),
        PropertyValue::BackgroundBox(origins),
        PropertyValue::BackgroundBox(clips),
    ])
}

/// Expand the `mask` / `-webkit-mask` shorthand into the currently supported
/// mask longhands (`MaskImage` and `MaskMode`), accepting and skipping
/// position/size, repeat, origin/clip, and composite keywords per layer.
pub(crate) fn mask_shorthand(parts: &[&Value]) -> Option<Vec<PropertyValue>> {
    let pieces = layers(parts)?;
    let count = pieces.len();
    let mut images = Vec::with_capacity(count);
    let mut modes = Vec::with_capacity(count);
    for piece in pieces {
        let mut img: Option<Image> = None;
        let mut mode: Option<crate::MaskMode> = None;
        let mut has_position = false;
        let mut has_repeat = false;
        let mut box_count = 0usize;
        let mut has_composite = false;
        let mut i = 0;
        'next: while i < piece.len() {
            let rest = &piece[i..];
            if img.is_none() {
                if let Some(parsed) = image(rest[0]) {
                    img = Some(parsed);
                    i += 1;
                    continue;
                }
            }
            if mode.is_none() {
                if let Some(m) = ident(rest[0]).and_then(crate::MaskMode::from_name) {
                    mode = Some(m);
                    i += 1;
                    continue;
                }
            }
            if !has_position {
                for n in (1..=rest.len().min(4)).rev() {
                    if position(&rest[..n]).is_none() {
                        continue;
                    }
                    has_position = true;
                    i += n;
                    if piece.get(i).and_then(|v| v.token()) == Some(&Token::Delim('/')) {
                        let after = &piece[i + 1..];
                        let used = [2, 1]
                            .into_iter()
                            .filter(|&n| n <= after.len())
                            .find_map(|n| size(&after[..n]).map(|_| n))?;
                        i += 1 + used;
                    }
                    continue 'next;
                }
            }
            if !has_repeat {
                for n in [2, 1] {
                    if rest.get(..n).and_then(repeat).is_some() {
                        has_repeat = true;
                        i += n;
                        continue 'next;
                    }
                }
            }
            if !has_composite {
                if let Some(name) = ident(rest[0]) {
                    if matches!(
                        name.to_ascii_lowercase().as_str(),
                        "add" | "subtract" | "intersect" | "exclude"
                    ) {
                        has_composite = true;
                        i += 1;
                        continue;
                    }
                }
            }
            if let Some(name) = ident(rest[0]) {
                let lower = name.to_ascii_lowercase();
                if matches!(
                    lower.as_str(),
                    "border-box"
                        | "padding-box"
                        | "content-box"
                        | "fill-box"
                        | "stroke-box"
                        | "view-box"
                        | "no-clip"
                ) && box_count < 2
                {
                    box_count += 1;
                    i += 1;
                    continue;
                }
            }
            return None;
        }
        images.push(img.unwrap_or(Image::None));
        modes.push(mode.unwrap_or(crate::MaskMode::MatchSource));
    }
    Some(vec![
        PropertyValue::MaskImage(images),
        PropertyValue::MaskMode(modes),
    ])
}

/// Write `items` separated by `, `.
pub(crate) fn write_list<T: fmt::Display>(f: &mut fmt::Formatter<'_>, items: &[T]) -> fmt::Result {
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            f.write_str(", ")?;
        }
        write!(f, "{item}")?;
    }
    Ok(())
}
