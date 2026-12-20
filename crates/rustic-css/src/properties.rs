//! Typed property values for the CSS-03 and CSS-03c property sets.
//!
//! [`parse_declaration`] turns a syntax-level [`Declaration`] into typed
//! longhand declarations, expanding shorthands. Unknown properties and invalid
//! values are reported, never guessed: a declaration that fails here is
//! dropped by the cascade exactly as CSS Syntax requires.
//!
//! Supported longhands: `display`, `color`, `background-color`, `margin-*`,
//! `padding-*`, `border-*-width`, `border-*-style`, `border-*-color`,
//! `width`, `height`, `min-width`, `min-height`, `max-width`, `max-height`,
//! `box-sizing`, `font-size`, `font-weight`, `font-style`, `font-family`,
//! `line-height` (CSS-03) and, since CSS-03c, `font-variant-caps`,
//! `font-stretch`, `position`, `top`/`right`/`bottom`/`left`, `z-index`,
//! `float`, `clear`, `overflow-x`/`-y`, `visibility`, `opacity`,
//! `vertical-align`, `direction`, `text-align`, `text-indent`,
//! `text-transform`, `letter-spacing`, `word-spacing`, `white-space`,
//! `text-decoration-line`/`-style`/`-color` and the list-valued
//! `background-image`/`-position`/`-size`/`-repeat`/`-attachment`/`-origin`/
//! `-clip`, plus `writing-mode`, `text-orientation`, `text-combine-upright`
//! and the flow-relative longhands (`logical.rs`). Shorthands:
//! `margin`, `padding`, `border-width`, `border-style`,
//! `border-color`, `border-top`/`-right`/`-bottom`/`-left`, `border`, `inset`,
//! `overflow`, `text-decoration`, `font` and `background`. Every property also
//! accepts the CSS-wide keywords.
//!
//! Math functions (`calc()`, `min()`, `max()`, `clamp()`) are accepted in
//! every length, length-percentage and number slot (see [`crate::Calc`]).
//! `var()` substitution is a later task; such values are rejected for now.

use std::fmt;
use std::sync::Arc;

use crate::background::{
    self, Attachment, BackgroundRepeat, BackgroundSize, Image, PositionValue, VisualBox, write_list,
};
use crate::calc::{censor, is_math_function};
use crate::color::write_number;
use crate::custom::{
    CustomValue, UnparsedValue, has_references, is_custom_property_name, valid_for_substitution,
};
use crate::flex::{
    self, AlignProperty, Alignment, FlexBasis, FlexDirection, FlexWrap, Gap, Size, SizeKeyword,
};
use crate::serialize::{serialize_identifier, serialize_string};
use crate::{
    Calc, Color, ComponentValue, Declaration, EasingList, Length, LengthPercentage, LengthUnit,
    Token, Value,
};

/// The CSS-wide keywords (CSS Cascade Level 5 §7.3).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CssWideKeyword {
    /// `initial`.
    Initial,
    /// `inherit`.
    Inherit,
    /// `unset`.
    Unset,
    /// `revert`.
    Revert,
    /// `revert-layer`.
    RevertLayer,
}

impl CssWideKeyword {
    pub(crate) fn from_name(name: &str) -> Option<Self> {
        Some(match name.to_ascii_lowercase().as_str() {
            "initial" => Self::Initial,
            "inherit" => Self::Inherit,
            "unset" => Self::Unset,
            "revert" => Self::Revert,
            "revert-layer" => Self::RevertLayer,
            _ => return None,
        })
    }

    /// The keyword as written in CSS.
    pub fn name(self) -> &'static str {
        match self {
            Self::Initial => "initial",
            Self::Inherit => "inherit",
            Self::Unset => "unset",
            Self::Revert => "revert",
            Self::RevertLayer => "revert-layer",
        }
    }
}

macro_rules! keywords {
    ($(#[$meta:meta])* $name:ident { $($variant:ident => $text:literal,)* }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub enum $name {
            $(#[doc = concat!("`", $text, "`.")] $variant,)*
        }

        impl $name {
            /// Parse the keyword from its ASCII case-insensitive CSS name.
            pub fn from_name(name: &str) -> Option<Self> {
                match name.to_ascii_lowercase().as_str() {
                    $($text => Some(Self::$variant),)*
                    _ => None,
                }
            }

            /// The keyword as written in CSS.
            pub fn name(self) -> &'static str {
                match self {
                    $(Self::$variant => $text,)*
                }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.name())
            }
        }
    };
}

pub(crate) use keywords;

keywords! {
    /// `display` values. Two-keyword forms are normalized to these.
    Display {
        None => "none",
        Contents => "contents",
        Block => "block",
        Inline => "inline",
        InlineBlock => "inline-block",
        FlowRoot => "flow-root",
        ListItem => "list-item",
        Flex => "flex",
        InlineFlex => "inline-flex",
        Grid => "grid",
        InlineGrid => "inline-grid",
        Table => "table",
        InlineTable => "inline-table",
        TableRowGroup => "table-row-group",
        TableHeaderGroup => "table-header-group",
        TableFooterGroup => "table-footer-group",
        TableRow => "table-row",
        TableCell => "table-cell",
        TableColumnGroup => "table-column-group",
        TableColumn => "table-column",
        TableCaption => "table-caption",
    }
}

/// One `border-*-radius` value (CSS Backgrounds 3 §5.1): the horizontal and
/// vertical radii of a quarter ellipse, nonnegative; percentages refer to
/// the border box's width and height.
#[derive(Clone, Debug, PartialEq)]
pub struct CornerRadius {
    /// Horizontal radius.
    pub horizontal: LengthPercentage,
    /// Vertical radius.
    pub vertical: LengthPercentage,
}

impl CornerRadius {
    /// A square corner.
    pub const ZERO: Self = Self {
        horizontal: LengthPercentage::ZERO,
        vertical: LengthPercentage::ZERO,
    };
}

keywords! {
    /// `outline-style` values (CSS UI 4 §5.3).
    OutlineStyle {
        None => "none",
        Auto => "auto",
        Dotted => "dotted",
        Dashed => "dashed",
        Solid => "solid",
        Double => "double",
        Groove => "groove",
        Ridge => "ridge",
        Inset => "inset",
        Outset => "outset",
    }
}

keywords! {
    /// `border-style` values.
    BorderStyle {
        None => "none",
        Hidden => "hidden",
        Dotted => "dotted",
        Dashed => "dashed",
        Solid => "solid",
        Double => "double",
        Groove => "groove",
        Ridge => "ridge",
        Inset => "inset",
        Outset => "outset",
    }
}

keywords! {
    /// `box-sizing` values.
    BoxSizing {
        ContentBox => "content-box",
        BorderBox => "border-box",
    }
}

keywords! {
    /// `font-style` values (`oblique` angles are a later task).
    FontStyle {
        Normal => "normal",
        Italic => "italic",
        Oblique => "oblique",
    }
}

keywords! {
    /// `<absolute-size>` and `<relative-size>` keywords for `font-size`.
    FontSizeKeyword {
        XxSmall => "xx-small",
        XSmall => "x-small",
        Small => "small",
        Medium => "medium",
        Large => "large",
        XLarge => "x-large",
        XxLarge => "xx-large",
        XxxLarge => "xxx-large",
        Larger => "larger",
        Smaller => "smaller",
    }
}

keywords! {
    /// Generic font families.
    GenericFamily {
        Serif => "serif",
        SansSerif => "sans-serif",
        Monospace => "monospace",
        Cursive => "cursive",
        Fantasy => "fantasy",
        SystemUi => "system-ui",
        UiSerif => "ui-serif",
        UiSansSerif => "ui-sans-serif",
        UiMonospace => "ui-monospace",
        UiRounded => "ui-rounded",
        Math => "math",
        Emoji => "emoji",
        Fangsong => "fangsong",
    }
}

keywords! {
    /// `position` values.
    Position {
        Static => "static",
        Relative => "relative",
        Absolute => "absolute",
        Fixed => "fixed",
        Sticky => "sticky",
    }
}

keywords! {
    /// `writing-mode` values (CSS Writing Modes 4 §3.1). The SVG 1.1 values
    /// are parse-time aliases of these.
    WritingMode {
        HorizontalTb => "horizontal-tb",
        VerticalRl => "vertical-rl",
        VerticalLr => "vertical-lr",
        SidewaysRl => "sideways-rl",
        SidewaysLr => "sideways-lr",
    }
}

impl WritingMode {
    /// Parse a keyword, mapping the deprecated SVG 1.1 values (`lr`,
    /// `lr-tb`, `rl`, `rl-tb`, `tb`, `tb-rl`) as CSS Writing Modes 4 §3.1
    /// requires.
    pub(crate) fn parse(name: &str) -> Option<Self> {
        Self::from_name(name).or_else(|| match name.to_ascii_lowercase().as_str() {
            "lr" | "lr-tb" | "rl" | "rl-tb" => Some(Self::HorizontalTb),
            "tb" | "tb-rl" => Some(Self::VerticalRl),
            _ => None,
        })
    }

    /// Whether lines are horizontal (the inline axis is horizontal).
    pub fn is_horizontal(self) -> bool {
        self == Self::HorizontalTb
    }

    /// Whether lines are vertical.
    pub fn is_vertical(self) -> bool {
        !self.is_horizontal()
    }

    /// Whether blocks progress leftwards (`vertical-rl`, `sideways-rl`).
    pub fn is_block_flipped(self) -> bool {
        matches!(self, Self::VerticalRl | Self::SidewaysRl)
    }
}

keywords! {
    /// `text-orientation` values (CSS Writing Modes 4 §5.1).
    TextOrientation {
        Mixed => "mixed",
        Upright => "upright",
        Sideways => "sideways",
    }
}

keywords! {
    /// `text-combine-upright` values (CSS Writing Modes 3 §9.1).
    TextCombineUpright {
        None => "none",
        All => "all",
    }
}

keywords! {
    /// `container-type` values.
    ContainerType {
        Normal => "normal",
        Size => "size",
        InlineSize => "inline-size",
    }
}

keywords! {
    /// `float` values.
    Float {
        None => "none",
        Left => "left",
        Right => "right",
        InlineStart => "inline-start",
        InlineEnd => "inline-end",
    }
}

keywords! {
    /// `clear` values.
    Clear {
        None => "none",
        Left => "left",
        Right => "right",
        Both => "both",
        InlineStart => "inline-start",
        InlineEnd => "inline-end",
    }
}

keywords! {
    /// `overflow-x` and `overflow-y` values.
    Overflow {
        Visible => "visible",
        Hidden => "hidden",
        Clip => "clip",
        Scroll => "scroll",
        Auto => "auto",
    }
}

keywords! {
    /// `border-collapse` values (CSS 2.2 §17.6).
    BorderCollapse {
        Separate => "separate",
        Collapse => "collapse",
    }
}

keywords! {
    /// `table-layout` values (CSS 2.2 §17.5.2).
    TableLayout {
        Auto => "auto",
        Fixed => "fixed",
    }
}

keywords! {
    /// `break-before` and `break-after` values (CSS Fragmentation 3 §3.1).
    BreakBetween {
        Auto => "auto",
        Avoid => "avoid",
        AvoidPage => "avoid-page",
        Page => "page",
        Left => "left",
        Right => "right",
        Recto => "recto",
        Verso => "verso",
        AvoidColumn => "avoid-column",
        Column => "column",
        AvoidRegion => "avoid-region",
        Region => "region",
    }
}

impl BreakBetween {
    /// Whether this value forces a page break.
    pub fn forces_page(self) -> bool {
        matches!(
            self,
            Self::Page | Self::Left | Self::Right | Self::Recto | Self::Verso
        )
    }

    /// Whether this value avoids a page break.
    pub fn avoids_page(self) -> bool {
        matches!(self, Self::Avoid | Self::AvoidPage)
    }
}

keywords! {
    /// `break-inside` values (CSS Fragmentation 3 §3.2).
    BreakInside {
        Auto => "auto",
        Avoid => "avoid",
        AvoidPage => "avoid-page",
        AvoidColumn => "avoid-column",
        AvoidRegion => "avoid-region",
    }
}

keywords! {
    /// `caption-side` values (CSS 2.2 §17.4.1).
    CaptionSide {
        Top => "top",
        Bottom => "bottom",
    }
}

keywords! {
    /// `list-style-type` values (CSS Lists 3 §3.2, CSS Counter Styles 3
    /// §6): the predefined counter styles Rustic renders.
    ListStyleType {
        None => "none",
        Disc => "disc",
        Circle => "circle",
        Square => "square",
        Decimal => "decimal",
        DecimalLeadingZero => "decimal-leading-zero",
        LowerRoman => "lower-roman",
        UpperRoman => "upper-roman",
        LowerAlpha => "lower-alpha",
        UpperAlpha => "upper-alpha",
        LowerLatin => "lower-latin",
        UpperLatin => "upper-latin",
        LowerGreek => "lower-greek",
        DisclosureOpen => "disclosure-open",
        DisclosureClosed => "disclosure-closed",
    }
}

keywords! {
    /// `fill-rule` values (SVG 2 §13.4.2).
    FillRule {
        Nonzero => "nonzero",
        Evenodd => "evenodd",
    }
}

keywords! {
    /// `stroke-linecap` values (SVG 2 §13.5.3).
    StrokeLinecap {
        Butt => "butt",
        Round => "round",
        Square => "square",
    }
}

keywords! {
    /// `stroke-linejoin` values (SVG 2 §13.5.4; `miter-clip` and `arcs`
    /// are not supported).
    StrokeLinejoin {
        Miter => "miter",
        Round => "round",
        Bevel => "bevel",
    }
}

keywords! {
    /// `text-anchor` values (SVG 2 §11.10.1).
    TextAnchor {
        Start => "start",
        Middle => "middle",
        End => "end",
    }
}

/// An SVG `<paint>` (SVG 2 §13.2): `fill` and `stroke`.
#[derive(Clone, Debug, PartialEq)]
pub enum SvgPaint {
    /// `none`.
    None,
    /// A color (`currentcolor` included).
    Color(Color),
    /// `url(#id)` with an optional fallback color (`None` paints nothing).
    Url(String, Option<Color>),
}

impl fmt::Display for SvgPaint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => f.write_str("none"),
            Self::Color(c) => write!(f, "{c}"),
            Self::Url(url, fallback) => {
                write!(f, "url(")?;
                crate::serialize::serialize_string(f, url)?;
                write!(f, ")")?;
                match fallback {
                    Some(c) => write!(f, " {c}"),
                    None => Ok(()),
                }
            }
        }
    }
}

keywords! {
    /// `list-style-position` values (CSS Lists 3 §3.3).
    ListStylePosition {
        Outside => "outside",
        Inside => "inside",
    }
}

keywords! {
    /// `empty-cells` values (CSS 2.2 §17.6.1.1).
    EmptyCells {
        Show => "show",
        Hide => "hide",
    }
}

keywords! {
    /// `visibility` values.
    Visibility {
        Visible => "visible",
        Hidden => "hidden",
        Collapse => "collapse",
    }
}

keywords! {
    /// `text-align` values.
    TextAlign {
        Start => "start",
        End => "end",
        Left => "left",
        Right => "right",
        Center => "center",
        Justify => "justify",
        JustifyAll => "justify-all",
        MatchParent => "match-parent",
    }
}

keywords! {
    /// `direction` values.
    Direction {
        Ltr => "ltr",
        Rtl => "rtl",
    }
}

keywords! {
    /// `unicode-bidi` values.
    UnicodeBidi {
        Normal => "normal",
        Embed => "embed",
        BidiOverride => "bidi-override",
        Isolate => "isolate",
        IsolateOverride => "isolate-override",
        Plaintext => "plaintext",
    }
}

keywords! {
    /// `line-break` values.
    LineBreak {
        Auto => "auto",
        Loose => "loose",
        Normal => "normal",
        Strict => "strict",
        Anywhere => "anywhere",
    }
}

keywords! {
    /// `word-break` values.
    WordBreak {
        Normal => "normal",
        BreakAll => "break-all",
        KeepAll => "keep-all",
        BreakWord => "break-word",
        Manual => "manual",
        AutoPhrase => "auto-phrase",
    }
}

keywords! {
    /// `overflow-wrap` values.
    OverflowWrap {
        Normal => "normal",
        BreakWord => "break-word",
        Anywhere => "anywhere",
    }
}

keywords! {
    /// `hyphens` values.
    Hyphens {
        None => "none",
        Manual => "manual",
        Auto => "auto",
    }
}

keywords! {
    /// `white-space` values (the CSS Text 3 keywords; the Level 4 longhands
    /// it expands to are not separate properties yet).
    WhiteSpace {
        Normal => "normal",
        Pre => "pre",
        Nowrap => "nowrap",
        PreWrap => "pre-wrap",
        BreakSpaces => "break-spaces",
        PreLine => "pre-line",
    }
}

keywords! {
    /// `text-decoration-style` values.
    TextDecorationStyle {
        Solid => "solid",
        Double => "double",
        Dotted => "dotted",
        Dashed => "dashed",
        Wavy => "wavy",
    }
}

keywords! {
    /// `font-variant-caps` values.
    FontVariantCaps {
        Normal => "normal",
        SmallCaps => "small-caps",
        AllSmallCaps => "all-small-caps",
        PetiteCaps => "petite-caps",
        AllPetiteCaps => "all-petite-caps",
        Unicase => "unicase",
        TitlingCaps => "titling-caps",
    }
}

keywords! {
    /// `font-stretch` (`<font-width>`) keywords.
    FontStretchKeyword {
        UltraCondensed => "ultra-condensed",
        ExtraCondensed => "extra-condensed",
        Condensed => "condensed",
        SemiCondensed => "semi-condensed",
        Normal => "normal",
        SemiExpanded => "semi-expanded",
        Expanded => "expanded",
        ExtraExpanded => "extra-expanded",
        UltraExpanded => "ultra-expanded",
    }
}

impl FontStretchKeyword {
    /// The keyword's width as a percentage (CSS Fonts 4 §2.4).
    pub fn percentage(self) -> f64 {
        match self {
            Self::UltraCondensed => 50.0,
            Self::ExtraCondensed => 62.5,
            Self::Condensed => 75.0,
            Self::SemiCondensed => 87.5,
            Self::Normal => 100.0,
            Self::SemiExpanded => 112.5,
            Self::Expanded => 125.0,
            Self::ExtraExpanded => 150.0,
            Self::UltraExpanded => 200.0,
        }
    }
}

keywords! {
    /// `vertical-align` keywords.
    VerticalAlignKeyword {
        Baseline => "baseline",
        Sub => "sub",
        Super => "super",
        TextTop => "text-top",
        TextBottom => "text-bottom",
        Middle => "middle",
        Top => "top",
        Bottom => "bottom",
    }
}

keywords! {
    /// The case transform of `text-transform`.
    TextCase {
        Capitalize => "capitalize",
        Uppercase => "uppercase",
        Lowercase => "lowercase",
    }
}

/// `z-index`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ZIndex {
    /// `auto`.
    Auto,
    /// An integer (math functions round to the nearest integer; values
    /// saturate to the `i32` range).
    Integer(i32),
}

/// `vertical-align`.
#[derive(Clone, Debug, PartialEq)]
pub enum VerticalAlign {
    /// A keyword.
    Keyword(VerticalAlignKeyword),
    /// A length or percentage of the line height (computed to a length).
    LengthPercentage(LengthPercentage),
}

/// `letter-spacing` and `word-spacing`.
#[derive(Clone, Debug, PartialEq)]
pub enum Spacing {
    /// `normal`.
    Normal,
    /// A length or percentage (negative values allowed).
    LengthPercentage(LengthPercentage),
}

/// `text-transform`: `none` when every part is off.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TextTransform {
    /// `capitalize`, `uppercase` or `lowercase`.
    pub case: Option<TextCase>,
    /// `full-width`.
    pub full_width: bool,
    /// `full-size-kana`.
    pub full_size_kana: bool,
}

/// `text-decoration-line`: `none` when every line is off.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TextDecorationLine {
    /// `underline`.
    pub underline: bool,
    /// `overline`.
    pub overline: bool,
    /// `line-through`.
    pub line_through: bool,
    /// `blink`.
    pub blink: bool,
}

impl TextDecorationLine {
    /// Whether no line is drawn.
    pub fn is_none(self) -> bool {
        self == Self::default()
    }
}

/// `font-stretch`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FontStretch {
    /// A keyword (computed to its percentage).
    Keyword(FontStretchKeyword),
    /// A nonnegative percentage.
    Percentage(f64),
}

/// `auto | <length-percentage>`.
#[derive(Clone, Debug, PartialEq)]
pub enum LengthPercentageOrAuto {
    /// `auto`.
    Auto,
    /// A length or percentage.
    LengthPercentage(LengthPercentage),
}

/// `none | <length-percentage> | min-content | max-content | fit-content |
/// fit-content(<length-percentage>)`, for `max-width` and `max-height`.
#[derive(Clone, Debug, PartialEq)]
pub enum MaxSize {
    /// `none`.
    None,
    /// A length or percentage.
    LengthPercentage(LengthPercentage),
    /// `min-content`.
    MinContent,
    /// `max-content`.
    MaxContent,
    /// `fit-content` (`None`) or `fit-content(<length-percentage>)`.
    FitContent(Option<LengthPercentage>),
}

/// `thin | medium | thick | <length>`.
#[derive(Clone, Debug, PartialEq)]
pub enum BorderWidth {
    /// `thin` (1px).
    Thin,
    /// `medium` (3px).
    Medium,
    /// `thick` (5px).
    Thick,
    /// A nonnegative length.
    Length(Length),
    /// A math function resolving to a length; negative results clamp to 0.
    Calc(Box<Calc>),
}

/// `font-size`.
#[derive(Clone, Debug, PartialEq)]
pub enum FontSize {
    /// An absolute- or relative-size keyword.
    Keyword(FontSizeKeyword),
    /// A nonnegative length or percentage.
    LengthPercentage(LengthPercentage),
}

/// `font-weight`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FontWeight {
    /// `normal` (400).
    Normal,
    /// `bold` (700).
    Bold,
    /// `bolder`.
    Bolder,
    /// `lighter`.
    Lighter,
    /// A number in `1..=1000`.
    Number(f64),
}

/// One entry of `font-family`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FamilyName {
    /// A named family, from a string or a sequence of identifiers.
    Named(String),
    /// A generic family keyword.
    Generic(GenericFamily),
}

/// `line-height`.
#[derive(Clone, Debug, PartialEq)]
pub enum LineHeight {
    /// `normal`.
    Normal,
    /// A nonnegative number, multiplied by the font size.
    Number(f64),
    /// A nonnegative length or percentage.
    LengthPercentage(LengthPercentage),
}

/// A typed property value.
#[derive(Clone, Debug, PartialEq)]
pub enum PropertyValue {
    /// `display`.
    Display(Display),
    /// `color`, `background-color`, `border-*-color`,
    /// `text-decoration-color`.
    Color(Color),
    /// `margin-*`, `top`, `right`, `bottom`, `left`.
    LengthPercentageOrAuto(LengthPercentageOrAuto),
    /// `width`, `height`, `min-width`, `min-height`.
    Size(Size),
    /// `padding-*` (nonnegative), `text-indent`.
    LengthPercentage(LengthPercentage),
    /// `max-width`, `max-height`.
    MaxSize(MaxSize),
    /// `border-*-width`.
    BorderWidth(BorderWidth),
    /// `border-*-style`.
    BorderStyle(BorderStyle),
    /// `outline-style`.
    OutlineStyle(OutlineStyle),
    /// `border-*-radius`.
    BorderRadius(CornerRadius),
    /// `clip-path`.
    ClipPath(crate::ClipPath),
    /// `transform`.
    Transform(crate::TransformList),
    /// `translate`, `rotate`, `scale`.
    IndividualTransform(crate::IndividualTransform),
    /// `transform-origin`: a position and a z length.
    TransformOrigin(PositionValue, LengthPercentage),
    /// `perspective-origin`.
    PerspectiveOrigin(PositionValue),
    /// `perspective`: a nonnegative length, or `None` for `none`.
    Perspective(Option<LengthPercentage>),
    /// `backface-visibility`.
    BackfaceVisibility(crate::BackfaceVisibility),
    /// `transform-style`.
    TransformStyle(crate::TransformStyle),
    /// `box-shadow`: shadows, front first; empty for `none`.
    BoxShadow(Vec<crate::Shadow>),
    /// `filter`: functions in order; empty for `none`.
    Filter(Vec<crate::FilterFunction>),
    /// `mix-blend-mode`.
    BlendMode(crate::BlendMode),
    /// `isolation`.
    Isolation(crate::Isolation),
    /// `box-sizing`.
    BoxSizing(BoxSizing),
    /// `font-size`.
    FontSize(FontSize),
    /// `font-weight`.
    FontWeight(FontWeight),
    /// `font-style`.
    FontStyle(FontStyle),
    /// `font-family`, in priority order.
    FontFamily(Vec<FamilyName>),
    /// `line-height`.
    LineHeight(LineHeight),
    /// `position`.
    Position(Position),
    /// `z-index`.
    ZIndex(ZIndex),
    /// `float`.
    Float(Float),
    /// `clear`.
    Clear(Clear),
    /// `overflow-x`, `overflow-y`.
    Overflow(Overflow),
    /// `visibility`.
    Visibility(Visibility),
    /// `border-collapse`.
    BorderCollapse(BorderCollapse),
    /// `border-spacing`: horizontal then vertical nonnegative lengths.
    BorderSpacing(LengthPercentage, LengthPercentage),
    /// `table-layout`.
    TableLayout(TableLayout),
    /// `caption-side`.
    CaptionSide(CaptionSide),
    /// `break-before`, `break-after`.
    BreakBetween(BreakBetween),
    /// `break-inside`.
    BreakInside(BreakInside),
    /// `empty-cells`.
    EmptyCells(EmptyCells),
    /// `fill` and `stroke`.
    SvgPaint(SvgPaint),
    /// `fill-rule`.
    FillRule(FillRule),
    /// `stroke-linecap`.
    StrokeLinecap(StrokeLinecap),
    /// `stroke-linejoin`.
    StrokeLinejoin(StrokeLinejoin),
    /// `text-anchor`.
    TextAnchor(TextAnchor),
    /// `list-style-type`.
    ListStyleType(ListStyleType),
    /// `list-style-position`.
    ListStylePosition(ListStylePosition),
    /// `opacity`, as a number (a percentage is divided by 100). Out-of-range
    /// values are clamped to `0..=1` when computed.
    Opacity(f64),
    /// The comma-separated easing functions of an animation or transition.
    Easing(EasingList),
    /// The other transition and animation longhands (all lists).
    Animation(crate::AnimationValue),
    /// `anchor-name`, `position-anchor`, `position-area`,
    /// `view-transition-name`.
    Anchor(crate::AnchorValue),
    /// An inset given by `anchor()` or a size given by `anchor-size()`.
    Anchored(Box<crate::Anchored>),
    /// `vertical-align`.
    VerticalAlign(VerticalAlign),
    /// `text-align`.
    TextAlign(TextAlign),
    /// `direction`.
    Direction(Direction),
    /// `writing-mode`.
    WritingMode(WritingMode),
    /// `text-orientation`.
    TextOrientation(TextOrientation),
    /// `text-combine-upright`.
    TextCombineUpright(TextCombineUpright),
    /// `text-transform`.
    TextTransform(TextTransform),
    /// `letter-spacing`, `word-spacing`.
    Spacing(Spacing),
    /// `white-space`.
    /// CSS `unicode-bidi`.
    UnicodeBidi(UnicodeBidi),
    /// CSS `line-break`.
    LineBreak(LineBreak),
    /// CSS `word-break`.
    WordBreak(WordBreak),
    /// CSS `overflow-wrap`.
    OverflowWrap(OverflowWrap),
    /// CSS `hyphens`.
    Hyphens(Hyphens),
    /// CSS `white-space`.
    WhiteSpace(WhiteSpace),
    /// `text-decoration-line`.
    TextDecorationLine(TextDecorationLine),
    /// `text-decoration-style`.
    TextDecorationStyle(TextDecorationStyle),
    /// `font-variant-caps`.
    FontVariantCaps(FontVariantCaps),
    /// `font-stretch`.
    FontStretch(FontStretch),
    /// `background-image`, one entry per layer.
    BackgroundImage(Vec<Image>),
    /// `background-position`, one entry per layer.
    BackgroundPosition(Vec<PositionValue>),
    /// `background-size`, one entry per layer.
    BackgroundSize(Vec<BackgroundSize>),
    /// `background-repeat`, one entry per layer.
    BackgroundRepeat(Vec<BackgroundRepeat>),
    /// `background-attachment`, one entry per layer.
    BackgroundAttachment(Vec<Attachment>),
    /// `background-origin`, `background-clip`, one entry per layer.
    BackgroundBox(Vec<VisualBox>),
    /// `container-type`.
    ContainerType(ContainerType),
    /// `contain`.
    Contain(crate::Containment),
    /// `content-visibility`.
    ContentVisibility(crate::ContentVisibility),
    /// `font-variation-settings`; empty for `normal`.
    FontVariationSettings(Vec<crate::VariationSetting>),
    /// `font-feature-settings`; empty for `normal`.
    FontFeatureSettings(Vec<crate::FeatureSetting>),
    /// `font-optical-sizing`.
    FontOpticalSizing(crate::FontOpticalSizing),
    /// `font-palette`.
    FontPalette(crate::FontPalette),
    /// `container-name`: case-sensitive names; empty for `none`.
    ContainerName(Vec<String>),
    /// `flex-direction`.
    FlexDirection(FlexDirection),
    /// `flex-wrap`.
    FlexWrap(FlexWrap),
    /// `flex-basis`.
    FlexBasis(FlexBasis),
    /// `flex-grow`, `flex-shrink`: a nonnegative number.
    Number(f64),
    /// `order`.
    Integer(i32),
    /// `justify-content`, `align-content`, `align-items`, `align-self`.
    Alignment(Alignment),
    /// `row-gap`, `column-gap`.
    Gap(Gap),
    /// The grid template, placement and auto-flow longhands.
    Grid(crate::GridValue),
    /// `border-image-source`.
    Image(Image),
    /// `text-shadow`: shadows, front first; empty for `none`.
    TextShadow(Vec<crate::Shadow>),
    /// `mask-image`, one entry per mask layer.
    MaskImage(Vec<Image>),
    /// `mask-mode`, one entry per mask layer.
    MaskMode(Vec<crate::MaskMode>),
    /// `object-fit`.
    ObjectFit(ObjectFit),
    /// `object-position`.
    ObjectPosition(PositionValue),
    /// `image-rendering`.
    ImageRendering(ImageRendering),
}

keywords! {
    /// `object-fit` values (CSS Images 3 §4.5).
    ObjectFit {
        Fill => "fill",
        Contain => "contain",
        Cover => "cover",
        None => "none",
        ScaleDown => "scale-down",
    }
}

keywords! {
    /// `image-rendering` values (CSS Images 3 §5.3).
    ImageRendering {
        Auto => "auto",
        Smooth => "smooth",
        CrispEdges => "crisp-edges",
        Pixelated => "pixelated",
    }
}

macro_rules! property_ids {
    ($($variant:ident => $name:literal, $inherited:literal;)*) => {
        /// A supported longhand property.
        #[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
        pub enum PropertyId {
            $(#[doc = concat!("`", $name, "`.")] $variant,)*
        }

        impl PropertyId {
            /// Every supported longhand, in a stable order.
            pub const ALL: &'static [PropertyId] = &[$(Self::$variant,)*];

            /// The longhand named `name`, ASCII case-insensitively.
            pub fn from_name(name: &str) -> Option<Self> {
                if name.eq_ignore_ascii_case("word-wrap") {return Some(Self::OverflowWrap);}
                // Legacy aliases (CSS Box Alignment 3 §8.4).
                if name.eq_ignore_ascii_case("grid-row-gap") {return Some(Self::RowGap);}
                if name.eq_ignore_ascii_case("grid-column-gap") {return Some(Self::ColumnGap);}
                match name.to_ascii_lowercase().as_str() {
                    $($name => Some(Self::$variant),)*
                    _ => None,
                }
            }

            /// The property name.
            pub fn name(self) -> &'static str {
                match self {
                    $(Self::$variant => $name,)*
                }
            }

            /// Whether the property is inherited by default.
            pub fn inherited(self) -> bool {
                match self {
                    $(Self::$variant => $inherited,)*
                }
            }
        }
    };
}

property_ids! {
    Display => "display", false;
    Color => "color", true;
    BackgroundColor => "background-color", false;
    MarginTop => "margin-top", false;
    MarginRight => "margin-right", false;
    MarginBottom => "margin-bottom", false;
    MarginLeft => "margin-left", false;
    PaddingTop => "padding-top", false;
    PaddingRight => "padding-right", false;
    PaddingBottom => "padding-bottom", false;
    PaddingLeft => "padding-left", false;
    BorderTopWidth => "border-top-width", false;
    BorderRightWidth => "border-right-width", false;
    BorderBottomWidth => "border-bottom-width", false;
    BorderLeftWidth => "border-left-width", false;
    BorderTopStyle => "border-top-style", false;
    BorderRightStyle => "border-right-style", false;
    BorderBottomStyle => "border-bottom-style", false;
    BorderLeftStyle => "border-left-style", false;
    BorderTopColor => "border-top-color", false;
    BorderRightColor => "border-right-color", false;
    BorderBottomColor => "border-bottom-color", false;
    BorderLeftColor => "border-left-color", false;
    Width => "width", false;
    Height => "height", false;
    MinWidth => "min-width", false;
    MinHeight => "min-height", false;
    MaxWidth => "max-width", false;
    MaxHeight => "max-height", false;
    BoxSizing => "box-sizing", false;
    FontSize => "font-size", true;
    FontWeight => "font-weight", true;
    FontStyle => "font-style", true;
    FontFamily => "font-family", true;
    LineHeight => "line-height", true;
    FontVariantCaps => "font-variant-caps", true;
    FontStretch => "font-stretch", true;
    FontVariationSettings => "font-variation-settings", true;
    FontFeatureSettings => "font-feature-settings", true;
    FontOpticalSizing => "font-optical-sizing", true;
    FontPalette => "font-palette", true;
    Position => "position", false;
    Top => "top", false;
    Right => "right", false;
    Bottom => "bottom", false;
    Left => "left", false;
    ZIndex => "z-index", false;
    ColumnCount => "column-count", false;
    ColumnWidth => "column-width", false;
    Float => "float", false;
    Clear => "clear", false;
    OverflowX => "overflow-x", false;
    OverflowY => "overflow-y", false;
    Visibility => "visibility", true;
    BorderCollapse => "border-collapse", true;
    BorderSpacing => "border-spacing", true;
    TableLayout => "table-layout", false;
    CaptionSide => "caption-side", true;
    BreakBefore => "break-before", false;
    BreakAfter => "break-after", false;
    BreakInside => "break-inside", false;
    Orphans => "orphans", true;
    Widows => "widows", true;
    EmptyCells => "empty-cells", true;
    ListStyleType => "list-style-type", true;
    Fill => "fill", true;
    Stroke => "stroke", true;
    StrokeWidth => "stroke-width", true;
    FillOpacity => "fill-opacity", true;
    StrokeOpacity => "stroke-opacity", true;
    FillRule => "fill-rule", true;
    StrokeLinecap => "stroke-linecap", true;
    StrokeLinejoin => "stroke-linejoin", true;
    TextAnchor => "text-anchor", true;
    ListStylePosition => "list-style-position", true;
    Opacity => "opacity", false;
    VerticalAlign => "vertical-align", false;
    Direction => "direction", true;
    TextAlign => "text-align", true;
    TextIndent => "text-indent", true;
    TextTransform => "text-transform", true;
    LetterSpacing => "letter-spacing", true;
    WordSpacing => "word-spacing", true;
    UnicodeBidi => "unicode-bidi", false;
    LineBreak => "line-break", true;
    WordBreak => "word-break", true;
    OverflowWrap => "overflow-wrap", true;
    Hyphens => "hyphens", true;
    WhiteSpace => "white-space", true;
    TextDecorationLine => "text-decoration-line", false;
    TextDecorationStyle => "text-decoration-style", false;
    TextDecorationColor => "text-decoration-color", false;
    BackgroundImage => "background-image", false;
    BackgroundPosition => "background-position", false;
    BackgroundSize => "background-size", false;
    BackgroundRepeat => "background-repeat", false;
    BackgroundAttachment => "background-attachment", false;
    BackgroundOrigin => "background-origin", false;
    BackgroundClip => "background-clip", false;
    ContainerType => "container-type", false;
    Contain => "contain", false;
    ContentVisibility => "content-visibility", false;
    ContainIntrinsicWidth => "contain-intrinsic-width", false;
    ContainIntrinsicHeight => "contain-intrinsic-height", false;
    ContainerName => "container-name", false;
    FlexDirection => "flex-direction", false;
    FlexWrap => "flex-wrap", false;
    FlexGrow => "flex-grow", false;
    FlexShrink => "flex-shrink", false;
    FlexBasis => "flex-basis", false;
    Order => "order", false;
    JustifyContent => "justify-content", false;
    AlignContent => "align-content", false;
    AlignItems => "align-items", false;
    AlignSelf => "align-self", false;
    RowGap => "row-gap", false;
    ColumnGap => "column-gap", false;
    JustifyItems => "justify-items", false;
    JustifySelf => "justify-self", false;
    GridTemplateRows => "grid-template-rows", false;
    GridTemplateColumns => "grid-template-columns", false;
    GridTemplateAreas => "grid-template-areas", false;
    GridAutoRows => "grid-auto-rows", false;
    GridAutoColumns => "grid-auto-columns", false;
    GridAutoFlow => "grid-auto-flow", false;
    GridRowStart => "grid-row-start", false;
    GridColumnStart => "grid-column-start", false;
    GridRowEnd => "grid-row-end", false;
    GridColumnEnd => "grid-column-end", false;
    OutlineWidth => "outline-width", false;
    OutlineStyle => "outline-style", false;
    OutlineColor => "outline-color", false;
    OutlineOffset => "outline-offset", false;
    BorderTopLeftRadius => "border-top-left-radius", false;
    BorderTopRightRadius => "border-top-right-radius", false;
    BorderBottomRightRadius => "border-bottom-right-radius", false;
    BorderBottomLeftRadius => "border-bottom-left-radius", false;
    ClipPath => "clip-path", false;
    Transform => "transform", false;
    Translate => "translate", false;
    Rotate => "rotate", false;
    Scale => "scale", false;
    TransformOrigin => "transform-origin", false;
    Perspective => "perspective", false;
    PerspectiveOrigin => "perspective-origin", false;
    BackfaceVisibility => "backface-visibility", false;
    TransformStyle => "transform-style", false;
    BoxShadow => "box-shadow", false;
    Filter => "filter", false;
    MixBlendMode => "mix-blend-mode", false;
    Isolation => "isolation", false;
    AnimationTimingFunction => "animation-timing-function", false;
    TransitionTimingFunction => "transition-timing-function", false;
    TransitionProperty => "transition-property", false;
    TransitionDuration => "transition-duration", false;
    TransitionDelay => "transition-delay", false;
    TransitionBehavior => "transition-behavior", false;
    AnimationName => "animation-name", false;
    AnimationDuration => "animation-duration", false;
    AnimationDelay => "animation-delay", false;
    AnimationIterationCount => "animation-iteration-count", false;
    AnimationDirection => "animation-direction", false;
    AnimationFillMode => "animation-fill-mode", false;
    AnimationPlayState => "animation-play-state", false;
    AnimationComposition => "animation-composition", false;
    AnimationTimeline => "animation-timeline", false;
    AnimationRangeStart => "animation-range-start", false;
    AnimationRangeEnd => "animation-range-end", false;
    ScrollTimelineName => "scroll-timeline-name", false;
    ScrollTimelineAxis => "scroll-timeline-axis", false;
    ViewTimelineName => "view-timeline-name", false;
    ViewTimelineAxis => "view-timeline-axis", false;
    ViewTimelineInset => "view-timeline-inset", false;
    AnchorName => "anchor-name", false;
    PositionAnchor => "position-anchor", false;
    PositionArea => "position-area", false;
    ViewTransitionName => "view-transition-name", false;
    WritingMode => "writing-mode", true;
    TextOrientation => "text-orientation", true;
    TextCombineUpright => "text-combine-upright", true;
    BlockSize => "block-size", false;
    InlineSize => "inline-size", false;
    MinBlockSize => "min-block-size", false;
    MinInlineSize => "min-inline-size", false;
    MaxBlockSize => "max-block-size", false;
    MaxInlineSize => "max-inline-size", false;
    MarginBlockStart => "margin-block-start", false;
    MarginBlockEnd => "margin-block-end", false;
    MarginInlineStart => "margin-inline-start", false;
    MarginInlineEnd => "margin-inline-end", false;
    PaddingBlockStart => "padding-block-start", false;
    PaddingBlockEnd => "padding-block-end", false;
    PaddingInlineStart => "padding-inline-start", false;
    PaddingInlineEnd => "padding-inline-end", false;
    InsetBlockStart => "inset-block-start", false;
    InsetBlockEnd => "inset-block-end", false;
    InsetInlineStart => "inset-inline-start", false;
    InsetInlineEnd => "inset-inline-end", false;
    BorderBlockStartWidth => "border-block-start-width", false;
    BorderBlockEndWidth => "border-block-end-width", false;
    BorderInlineStartWidth => "border-inline-start-width", false;
    BorderInlineEndWidth => "border-inline-end-width", false;
    BorderBlockStartStyle => "border-block-start-style", false;
    BorderBlockEndStyle => "border-block-end-style", false;
    BorderInlineStartStyle => "border-inline-start-style", false;
    BorderInlineEndStyle => "border-inline-end-style", false;
    BorderBlockStartColor => "border-block-start-color", false;
    BorderBlockEndColor => "border-block-end-color", false;
    BorderInlineStartColor => "border-inline-start-color", false;
    BorderInlineEndColor => "border-inline-end-color", false;
    BorderStartStartRadius => "border-start-start-radius", false;
    BorderStartEndRadius => "border-start-end-radius", false;
    BorderEndStartRadius => "border-end-start-radius", false;
    BorderEndEndRadius => "border-end-end-radius", false;
    BorderImageSource => "border-image-source", false;
    TextShadow => "text-shadow", true;
    MaskImage => "mask-image", false;
    MaskMode => "mask-mode", false;
    ObjectFit => "object-fit", false;
    ObjectPosition => "object-position", false;
    ImageRendering => "image-rendering", true;
}

impl PropertyId {
    /// The property's initial value.
    ///
    /// `color`'s initial value is `CanvasText` and `font-family`'s depends on
    /// the user agent; Rustic uses opaque black and `serif` until system
    /// colors and font settings exist.
    pub fn initial_value(self) -> PropertyValue {
        use PropertyId as P;
        if self.is_logical() {
            return self.physical_template().initial_value();
        }
        let zero = LengthPercentage::ZERO;
        match self {
            P::Display => PropertyValue::Display(Display::Inline),
            P::Color => PropertyValue::Color(Color::rgb(0, 0, 0)),
            P::BackgroundColor => PropertyValue::Color(Color::named("transparent").expect("named")),
            P::MarginTop | P::MarginRight | P::MarginBottom | P::MarginLeft => {
                PropertyValue::LengthPercentageOrAuto(LengthPercentageOrAuto::LengthPercentage(
                    zero,
                ))
            }
            P::PaddingTop | P::PaddingRight | P::PaddingBottom | P::PaddingLeft => {
                PropertyValue::LengthPercentage(zero)
            }
            P::BorderTopWidth | P::BorderRightWidth | P::BorderBottomWidth | P::BorderLeftWidth => {
                PropertyValue::BorderWidth(BorderWidth::Medium)
            }
            P::BorderTopStyle | P::BorderRightStyle | P::BorderBottomStyle | P::BorderLeftStyle => {
                PropertyValue::BorderStyle(BorderStyle::None)
            }
            P::BorderTopColor | P::BorderRightColor | P::BorderBottomColor | P::BorderLeftColor => {
                PropertyValue::Color(Color::CurrentColor)
            }
            P::Width | P::Height | P::MinWidth | P::MinHeight => PropertyValue::Size(Size::Auto),
            P::MaxWidth | P::MaxHeight => PropertyValue::MaxSize(MaxSize::None),
            P::BoxSizing => PropertyValue::BoxSizing(BoxSizing::ContentBox),
            P::FontSize => PropertyValue::FontSize(FontSize::Keyword(FontSizeKeyword::Medium)),
            P::FontWeight => PropertyValue::FontWeight(FontWeight::Normal),
            P::FontStyle => PropertyValue::FontStyle(FontStyle::Normal),
            P::FontFamily => {
                PropertyValue::FontFamily(vec![FamilyName::Generic(GenericFamily::Serif)])
            }
            P::LineHeight => PropertyValue::LineHeight(LineHeight::Normal),
            P::FontVariantCaps => PropertyValue::FontVariantCaps(FontVariantCaps::Normal),
            P::FontStretch => {
                PropertyValue::FontStretch(FontStretch::Keyword(FontStretchKeyword::Normal))
            }
            P::Position => PropertyValue::Position(Position::Static),
            P::Top | P::Right | P::Bottom | P::Left => {
                PropertyValue::LengthPercentageOrAuto(LengthPercentageOrAuto::Auto)
            }
            P::ZIndex | P::ColumnCount => PropertyValue::ZIndex(ZIndex::Auto),
            P::ColumnWidth => PropertyValue::LengthPercentageOrAuto(LengthPercentageOrAuto::Auto),
            P::Float => PropertyValue::Float(Float::None),
            P::Clear => PropertyValue::Clear(Clear::None),
            P::OverflowX | P::OverflowY => PropertyValue::Overflow(Overflow::Visible),
            P::Visibility => PropertyValue::Visibility(Visibility::Visible),
            P::BorderCollapse => PropertyValue::BorderCollapse(BorderCollapse::Separate),
            P::BorderSpacing => PropertyValue::BorderSpacing(zero.clone(), zero.clone()),
            P::TableLayout => PropertyValue::TableLayout(TableLayout::Auto),
            P::CaptionSide => PropertyValue::CaptionSide(CaptionSide::Top),
            P::BreakBefore | P::BreakAfter => PropertyValue::BreakBetween(BreakBetween::Auto),
            P::BreakInside => PropertyValue::BreakInside(BreakInside::Auto),
            P::Orphans | P::Widows => PropertyValue::ZIndex(ZIndex::Integer(2)),
            P::EmptyCells => PropertyValue::EmptyCells(EmptyCells::Show),
            P::ListStyleType => PropertyValue::ListStyleType(ListStyleType::Disc),
            P::Fill => PropertyValue::SvgPaint(SvgPaint::Color(Color::rgb(0, 0, 0))),
            P::Stroke => PropertyValue::SvgPaint(SvgPaint::None),
            P::StrokeWidth => {
                PropertyValue::LengthPercentage(LengthPercentage::Length(Length::px(1.0)))
            }
            P::FillOpacity | P::StrokeOpacity => PropertyValue::Opacity(1.0),
            P::FillRule => PropertyValue::FillRule(FillRule::Nonzero),
            P::StrokeLinecap => PropertyValue::StrokeLinecap(StrokeLinecap::Butt),
            P::StrokeLinejoin => PropertyValue::StrokeLinejoin(StrokeLinejoin::Miter),
            P::TextAnchor => PropertyValue::TextAnchor(TextAnchor::Start),
            P::ListStylePosition => PropertyValue::ListStylePosition(ListStylePosition::Outside),
            P::Opacity => PropertyValue::Opacity(1.0),
            P::AnimationTimingFunction | P::TransitionTimingFunction => {
                PropertyValue::Easing(EasingList::default())
            }
            P::TransitionProperty
            | P::TransitionDuration
            | P::TransitionDelay
            | P::TransitionBehavior
            | P::AnimationName
            | P::AnimationDuration
            | P::AnimationDelay
            | P::AnimationIterationCount
            | P::AnimationDirection
            | P::AnimationFillMode
            | P::AnimationPlayState
            | P::AnimationComposition
            | P::AnimationTimeline
            | P::AnimationRangeStart
            | P::AnimationRangeEnd
            | P::ScrollTimelineName
            | P::ScrollTimelineAxis
            | P::ViewTimelineName
            | P::ViewTimelineAxis
            | P::ViewTimelineInset => PropertyValue::Animation(
                crate::animation::initial(self).expect("an animation longhand"),
            ),
            P::AnchorName | P::PositionAnchor | P::PositionArea | P::ViewTransitionName => {
                PropertyValue::Anchor(crate::anchor::initial(self).expect("an anchor longhand"))
            }
            P::VerticalAlign => {
                PropertyValue::VerticalAlign(VerticalAlign::Keyword(VerticalAlignKeyword::Baseline))
            }
            P::Direction => PropertyValue::Direction(Direction::Ltr),
            P::WritingMode => PropertyValue::WritingMode(WritingMode::HorizontalTb),
            P::TextOrientation => PropertyValue::TextOrientation(TextOrientation::Mixed),
            P::TextCombineUpright => PropertyValue::TextCombineUpright(TextCombineUpright::None),
            P::TextAlign => PropertyValue::TextAlign(TextAlign::Start),
            P::TextIndent => PropertyValue::LengthPercentage(zero),
            P::TextTransform => PropertyValue::TextTransform(TextTransform::default()),
            P::LetterSpacing | P::WordSpacing => PropertyValue::Spacing(Spacing::Normal),
            P::UnicodeBidi => PropertyValue::UnicodeBidi(UnicodeBidi::Normal),
            P::LineBreak => PropertyValue::LineBreak(LineBreak::Auto),
            P::WordBreak => PropertyValue::WordBreak(WordBreak::Normal),
            P::OverflowWrap => PropertyValue::OverflowWrap(OverflowWrap::Normal),
            P::Hyphens => PropertyValue::Hyphens(Hyphens::Manual),
            P::WhiteSpace => PropertyValue::WhiteSpace(WhiteSpace::Normal),
            P::TextDecorationLine => {
                PropertyValue::TextDecorationLine(TextDecorationLine::default())
            }
            P::TextDecorationStyle => {
                PropertyValue::TextDecorationStyle(TextDecorationStyle::Solid)
            }
            P::TextDecorationColor => PropertyValue::Color(Color::CurrentColor),
            P::OutlineWidth => PropertyValue::BorderWidth(BorderWidth::Medium),
            P::OutlineStyle => PropertyValue::OutlineStyle(OutlineStyle::None),
            P::OutlineColor => PropertyValue::Color(Color::CurrentColor),
            P::OutlineOffset => PropertyValue::LengthPercentage(zero),
            P::BorderTopLeftRadius
            | P::BorderTopRightRadius
            | P::BorderBottomRightRadius
            | P::BorderBottomLeftRadius => PropertyValue::BorderRadius(CornerRadius::ZERO),
            P::ClipPath => PropertyValue::ClipPath(crate::ClipPath::None),
            P::Transform => PropertyValue::Transform(crate::TransformList::default()),
            P::Translate | P::Rotate | P::Scale => {
                PropertyValue::IndividualTransform(crate::IndividualTransform(None))
            }
            P::TransformOrigin => PropertyValue::TransformOrigin(
                PositionValue {
                    x: crate::PositionComponent::Offset(LengthPercentage::Percentage(50.0)),
                    y: crate::PositionComponent::Offset(LengthPercentage::Percentage(50.0)),
                },
                zero,
            ),
            P::PerspectiveOrigin => PropertyValue::PerspectiveOrigin(PositionValue {
                x: crate::PositionComponent::Offset(LengthPercentage::Percentage(50.0)),
                y: crate::PositionComponent::Offset(LengthPercentage::Percentage(50.0)),
            }),
            P::Perspective => PropertyValue::Perspective(None),
            P::BackfaceVisibility => {
                PropertyValue::BackfaceVisibility(crate::BackfaceVisibility::Visible)
            }
            P::TransformStyle => PropertyValue::TransformStyle(crate::TransformStyle::Flat),
            P::BoxShadow => PropertyValue::BoxShadow(Vec::new()),
            P::TextShadow => PropertyValue::TextShadow(Vec::new()),
            P::MaskImage => PropertyValue::MaskImage(vec![Image::None]),
            P::MaskMode => PropertyValue::MaskMode(vec![crate::MaskMode::MatchSource]),
            P::BorderImageSource => PropertyValue::Image(Image::None),
            P::ObjectFit => PropertyValue::ObjectFit(ObjectFit::Fill),
            P::ObjectPosition => PropertyValue::ObjectPosition(PositionValue::center()),
            P::ImageRendering => PropertyValue::ImageRendering(ImageRendering::Auto),
            P::Filter => PropertyValue::Filter(Vec::new()),
            P::MixBlendMode => PropertyValue::BlendMode(crate::BlendMode::Normal),
            P::Isolation => PropertyValue::Isolation(crate::Isolation::Auto),
            P::BackgroundImage => PropertyValue::BackgroundImage(vec![Image::None]),
            P::BackgroundPosition => {
                PropertyValue::BackgroundPosition(vec![PositionValue::top_left()])
            }
            P::BackgroundSize => PropertyValue::BackgroundSize(vec![BackgroundSize::AUTO]),
            P::BackgroundRepeat => PropertyValue::BackgroundRepeat(vec![BackgroundRepeat::REPEAT]),
            P::BackgroundAttachment => {
                PropertyValue::BackgroundAttachment(vec![Attachment::Scroll])
            }
            P::BackgroundOrigin => PropertyValue::BackgroundBox(vec![VisualBox::PaddingBox]),
            P::BackgroundClip => PropertyValue::BackgroundBox(vec![VisualBox::BorderBox]),
            P::ContainerType => PropertyValue::ContainerType(ContainerType::Normal),
            P::Contain => PropertyValue::Contain(crate::Containment::default()),
            P::FontVariationSettings => PropertyValue::FontVariationSettings(Vec::new()),
            P::FontFeatureSettings => PropertyValue::FontFeatureSettings(Vec::new()),
            P::FontOpticalSizing => {
                PropertyValue::FontOpticalSizing(crate::FontOpticalSizing::Auto)
            }
            P::FontPalette => PropertyValue::FontPalette(crate::FontPalette::Normal),
            P::ContentVisibility => {
                PropertyValue::ContentVisibility(crate::ContentVisibility::Visible)
            }
            P::ContainIntrinsicWidth | P::ContainIntrinsicHeight => {
                PropertyValue::LengthPercentageOrAuto(LengthPercentageOrAuto::Auto)
            }
            P::ContainerName => PropertyValue::ContainerName(Vec::new()),
            P::FlexDirection => PropertyValue::FlexDirection(FlexDirection::Row),
            P::FlexWrap => PropertyValue::FlexWrap(FlexWrap::Nowrap),
            P::FlexGrow => PropertyValue::Number(0.0),
            P::FlexShrink => PropertyValue::Number(1.0),
            P::FlexBasis => PropertyValue::FlexBasis(FlexBasis::Size(Size::Auto)),
            P::Order => PropertyValue::Integer(0),
            P::JustifyContent | P::AlignContent | P::AlignItems => {
                PropertyValue::Alignment(Alignment::new(flex::AlignKeyword::Normal))
            }
            P::AlignSelf | P::JustifySelf => {
                PropertyValue::Alignment(Alignment::new(flex::AlignKeyword::Auto))
            }
            P::JustifyItems => PropertyValue::Alignment(Alignment::new(flex::AlignKeyword::Legacy)),
            P::RowGap | P::ColumnGap => PropertyValue::Gap(Gap::Normal),
            P::GridTemplateRows
            | P::GridTemplateColumns
            | P::GridTemplateAreas
            | P::GridAutoRows
            | P::GridAutoColumns
            | P::GridAutoFlow
            | P::GridRowStart
            | P::GridColumnStart
            | P::GridRowEnd
            | P::GridColumnEnd => {
                PropertyValue::Grid(crate::grid::initial(self).expect("a grid longhand"))
            }
            _ => unreachable!("logical longhands returned above"),
        }
    }
}

/// A declared value: a CSS-wide keyword, a typed value, a value waiting
/// for `var()` substitution, or a custom property's value.
#[derive(Clone, Debug, PartialEq)]
pub enum DeclaredValue {
    /// A CSS-wide keyword, resolved by the cascade.
    CssWide(CssWideKeyword),
    /// A typed value.
    Value(PropertyValue),
    /// A longhand value containing `var()`, parsed after substitution.
    Unparsed(Arc<UnparsedValue>),
    /// A custom property's value.
    Custom(CustomValue),
}

/// The property a declaration sets: a supported longhand or a custom
/// property (whose name keeps its case and leading `--`).
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum PropertyName {
    /// A supported longhand.
    Longhand(PropertyId),
    /// A custom property.
    Custom(Arc<str>),
}

impl PropertyName {
    /// The longhand, if this is one.
    pub fn longhand(&self) -> Option<PropertyId> {
        match self {
            Self::Longhand(id) => Some(*id),
            Self::Custom(_) => None,
        }
    }

    /// The custom property name, if this is one.
    pub fn custom(&self) -> Option<&str> {
        match self {
            Self::Longhand(_) => None,
            Self::Custom(name) => Some(name),
        }
    }
}

impl From<PropertyId> for PropertyName {
    fn from(id: PropertyId) -> Self {
        Self::Longhand(id)
    }
}

impl PartialEq<PropertyId> for PropertyName {
    fn eq(&self, other: &PropertyId) -> bool {
        *self == Self::Longhand(*other)
    }
}

impl fmt::Display for PropertyName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Longhand(id) => f.write_str(id.name()),
            Self::Custom(name) => serialize_identifier(f, name),
        }
    }
}

/// One typed longhand or custom property declaration.
#[derive(Clone, Debug, PartialEq)]
pub struct PropertyDeclaration {
    /// The longhand or custom property.
    pub property: PropertyName,
    /// Its declared value.
    pub value: DeclaredValue,
    /// Whether the source declaration was `!important`.
    pub important: bool,
}

/// Why a declaration was not accepted.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PropertyError {
    /// The property is not supported (or does not exist).
    UnknownProperty,
    /// The value does not match the property's grammar (or holds a
    /// malformed `var()`).
    InvalidValue,
}

impl fmt::Display for PropertyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::UnknownProperty => "unsupported property",
            Self::InvalidValue => "invalid property value",
        })
    }
}

impl std::error::Error for PropertyError {}

impl PropertyValue {
    /// Replace every `url()` in the value with `resolve`'s result, keeping
    /// a URL as written where `resolve` returns `None`. The style system
    /// uses this to make relative URLs absolute against the declaring
    /// sheet's base URL (CSS Values 4 §4.5.1).
    pub fn resolve_urls(&mut self, resolve: &dyn Fn(&str) -> Option<String>) {
        let apply = |url: &mut String| {
            if let Some(resolved) = resolve(url) {
                *url = resolved;
            }
        };
        match self {
            Self::BackgroundImage(images) | Self::MaskImage(images) => {
                for image in images {
                    if let Image::Url(url) = image {
                        apply(url);
                    }
                }
            }
            Self::Image(Image::Url(url)) => apply(url),
            Self::ClipPath(crate::ClipPath::Url(url)) => apply(url),
            Self::Filter(functions) => {
                for function in functions {
                    if let crate::FilterFunction::Url(url) = function {
                        apply(url);
                    }
                }
            }
            _ => {}
        }
    }

    /// Does the value contain a `url()`?
    pub fn has_urls(&self) -> bool {
        match self {
            Self::BackgroundImage(images) | Self::MaskImage(images) => {
                images.iter().any(|i| matches!(i, Image::Url(_)))
            }
            Self::Image(Image::Url(_)) => true,
            Self::ClipPath(crate::ClipPath::Url(_)) => true,
            Self::Filter(functions) => functions
                .iter()
                .any(|f| matches!(f, crate::FilterFunction::Url(_))),
            _ => false,
        }
    }
}

/// Map legacy vendor-prefixed CSS property names (`-webkit-*`, `-moz-*`,
/// `-ms-*`, `-o-*`) to their standard unprefixed equivalents.
///
/// Expects an ASCII-lowercase property name and returns the standard CSS
/// property name if it is a known legacy alias, or `name` unchanged otherwise.
pub fn resolve_prefixed_property_name(name: &str) -> &str {
    match name {
        "-webkit-transform" | "-moz-transform" | "-ms-transform" | "-o-transform" => "transform",
        "-webkit-transform-origin"
        | "-moz-transform-origin"
        | "-ms-transform-origin"
        | "-o-transform-origin" => "transform-origin",
        "-webkit-transform-style" | "-moz-transform-style" => "transform-style",
        "-webkit-perspective" | "-moz-perspective" => "perspective",
        "-webkit-perspective-origin" | "-moz-perspective-origin" => "perspective-origin",
        "-webkit-backface-visibility" | "-moz-backface-visibility" => "backface-visibility",
        "-webkit-border-radius" | "-moz-border-radius" => "border-radius",
        "-webkit-border-top-left-radius" | "-moz-border-radius-topleft" => "border-top-left-radius",
        "-webkit-border-top-right-radius" | "-moz-border-radius-topright" => {
            "border-top-right-radius"
        }
        "-webkit-border-bottom-right-radius" | "-moz-border-radius-bottomright" => {
            "border-bottom-right-radius"
        }
        "-webkit-border-bottom-left-radius" | "-moz-border-radius-bottomleft" => {
            "border-bottom-left-radius"
        }
        "-webkit-box-shadow" | "-moz-box-shadow" => "box-shadow",
        "-webkit-box-sizing" | "-moz-box-sizing" => "box-sizing",
        "-webkit-transition" | "-moz-transition" | "-o-transition" => "transition",
        "-webkit-transition-property" | "-moz-transition-property" | "-o-transition-property" => {
            "transition-property"
        }
        "-webkit-transition-duration" | "-moz-transition-duration" | "-o-transition-duration" => {
            "transition-duration"
        }
        "-webkit-transition-timing-function"
        | "-moz-transition-timing-function"
        | "-o-transition-timing-function" => "transition-timing-function",
        "-webkit-transition-delay" | "-moz-transition-delay" | "-o-transition-delay" => {
            "transition-delay"
        }
        "-webkit-animation" | "-moz-animation" | "-o-animation" => "animation",
        "-webkit-animation-name" | "-moz-animation-name" | "-o-animation-name" => "animation-name",
        "-webkit-animation-duration" | "-moz-animation-duration" | "-o-animation-duration" => {
            "animation-duration"
        }
        "-webkit-animation-timing-function"
        | "-moz-animation-timing-function"
        | "-o-animation-timing-function" => "animation-timing-function",
        "-webkit-animation-delay" | "-moz-animation-delay" | "-o-animation-delay" => {
            "animation-delay"
        }
        "-webkit-animation-iteration-count"
        | "-moz-animation-iteration-count"
        | "-o-animation-iteration-count" => "animation-iteration-count",
        "-webkit-animation-direction" | "-moz-animation-direction" | "-o-animation-direction" => {
            "animation-direction"
        }
        "-webkit-animation-fill-mode" | "-moz-animation-fill-mode" | "-o-animation-fill-mode" => {
            "animation-fill-mode"
        }
        "-webkit-animation-play-state"
        | "-moz-animation-play-state"
        | "-o-animation-play-state" => "animation-play-state",
        "-webkit-filter" => "filter",
        "-webkit-backdrop-filter" => "backdrop-filter",
        "-webkit-clip-path" => "clip-path",
        "-webkit-mask" => "mask",
        "-webkit-mask-image" => "mask-image",
        "-webkit-mask-mode" => "mask-mode",
        "-webkit-flex" => "flex",
        "-webkit-flex-direction" => "flex-direction",
        "-webkit-flex-wrap" => "flex-wrap",
        "-webkit-flex-flow" => "flex-flow",
        "-webkit-justify-content" => "justify-content",
        "-webkit-align-items" => "align-items",
        "-webkit-align-self" => "align-self",
        "-webkit-align-content" => "align-content",
        "-webkit-flex-grow" => "flex-grow",
        "-webkit-flex-shrink" => "flex-shrink",
        "-webkit-flex-basis" => "flex-basis",
        "-webkit-order" => "order",
        "-webkit-background-size" | "-moz-background-size" => "background-size",
        "-webkit-background-clip" | "-moz-background-clip" => "background-clip",
        "-webkit-background-origin" | "-moz-background-origin" => "background-origin",
        "-webkit-column-count" | "-moz-column-count" => "column-count",
        "-webkit-column-width" | "-moz-column-width" => "column-width",
        "-webkit-column-gap" | "-moz-column-gap" => "column-gap",
        "-webkit-columns" | "-moz-columns" => "columns",
        "-webkit-hyphens" | "-moz-hyphens" | "-ms-hyphens" => "hyphens",
        "-webkit-text-decoration-line" | "-moz-text-decoration-line" => "text-decoration-line",
        "-webkit-text-decoration-style" | "-moz-text-decoration-style" => "text-decoration-style",
        "-webkit-text-decoration-color" | "-moz-text-decoration-color" => "text-decoration-color",
        _ => name,
    }
}

/// Parse a declaration into typed longhand declarations.
///
/// A shorthand expands to all of its longhands; a CSS-wide keyword applies
/// to each of them. A custom property (`--name`) keeps its component values.
/// A value containing `var()` is checked only for well-formed `var()`
/// functions and becomes [`DeclaredValue::Unparsed`] for every longhand.
///
/// ```
/// use rustic_css::{CssParser, PropertyId, parse_declaration};
/// let declaration = CssParser::default().declaration("margin: 1px auto !important").unwrap().value.unwrap();
/// let longhands = parse_declaration(&declaration).unwrap();
/// assert_eq!(longhands.len(), 4);
/// assert_eq!(longhands[1].property, PropertyId::MarginRight);
/// assert_eq!(longhands[1].value.to_string(), "auto");
/// assert!(longhands.iter().all(|d| d.important));
/// ```
pub fn parse_declaration(
    declaration: &Declaration,
) -> Result<Vec<PropertyDeclaration>, PropertyError> {
    parse_declaration_quirks(declaration, false)
}

/// Parse a declaration into typed longhand declarations, optionally enabling
/// CSS Quirks Mode §3.1 (hashless hex colors) and §3.2 (unitless pixel
/// lengths).
pub fn parse_declaration_quirks(
    declaration: &Declaration,
    quirks: bool,
) -> Result<Vec<PropertyDeclaration>, PropertyError> {
    let parts: Vec<&Value> = declaration
        .value
        .iter()
        .filter(|v| !v.is_whitespace())
        .collect();
    let wide = match parts.as_slice() {
        [only] => match only.token() {
            Some(Token::Ident(ident)) => CssWideKeyword::from_name(ident),
            _ => None,
        },
        _ => None,
    };
    let important = declaration.important;
    if is_custom_property_name(&declaration.name) {
        let value = match wide {
            Some(keyword) => DeclaredValue::CssWide(keyword),
            None => DeclaredValue::Custom(
                CustomValue::new(&declaration.value).ok_or(PropertyError::InvalidValue)?,
            ),
        };
        return Ok(vec![PropertyDeclaration {
            property: PropertyName::Custom(declaration.name.as_str().into()),
            value,
            important,
        }]);
    }
    let lower = declaration.name.to_ascii_lowercase();
    let name = resolve_prefixed_property_name(&lower);
    let longhands = longhands_of(name).ok_or(PropertyError::UnknownProperty)?;
    let make = |property: PropertyId, value| PropertyDeclaration {
        property: property.into(),
        value,
        important,
    };
    if wide.is_none() && has_references(&declaration.value) {
        if !valid_for_substitution(&declaration.value) {
            return Err(PropertyError::InvalidValue);
        }
        let value = CustomValue::new(&declaration.value).ok_or(PropertyError::InvalidValue)?;
        let unparsed = Arc::new(UnparsedValue::new(name.to_owned(), value));
        return Ok(longhands
            .iter()
            .map(|&p| make(p, DeclaredValue::Unparsed(Arc::clone(&unparsed))))
            .collect());
    }
    if let Some(keyword) = wide {
        return Ok(longhands
            .iter()
            .map(|&p| make(p, DeclaredValue::CssWide(keyword)))
            .collect());
    }
    if parts.is_empty() {
        return Err(PropertyError::InvalidValue);
    }
    // A one-longhand shorthand (the legacy `page-break-*` aliases) maps
    // its own values.
    let values = if longhands.len() == 1 && PropertyId::from_name(name).is_some() {
        vec![longhand_quirks(longhands[0], &parts, quirks).ok_or(PropertyError::InvalidValue)?]
    } else {
        shorthand_quirks(name, &parts, quirks).ok_or(PropertyError::InvalidValue)?
    };
    Ok(longhands
        .iter()
        .zip(values)
        .map(|(&p, v)| make(p, DeclaredValue::Value(v)))
        .collect())
}

/// Longhands of a property name (one for a longhand, several for a shorthand).
pub fn longhands_of(name: &str) -> Option<&'static [PropertyId]> {
    let name = resolve_prefixed_property_name(name);
    use PropertyId as P;
    const MARGIN: &[P] = &[P::MarginTop, P::MarginRight, P::MarginBottom, P::MarginLeft];
    const PADDING: &[P] = &[
        P::PaddingTop,
        P::PaddingRight,
        P::PaddingBottom,
        P::PaddingLeft,
    ];
    const BORDER_WIDTH: &[P] = &[
        P::BorderTopWidth,
        P::BorderRightWidth,
        P::BorderBottomWidth,
        P::BorderLeftWidth,
    ];
    const BORDER_STYLE: &[P] = &[
        P::BorderTopStyle,
        P::BorderRightStyle,
        P::BorderBottomStyle,
        P::BorderLeftStyle,
    ];
    const BORDER_COLOR: &[P] = &[
        P::BorderTopColor,
        P::BorderRightColor,
        P::BorderBottomColor,
        P::BorderLeftColor,
    ];
    const BORDER: &[P] = &[
        P::BorderTopWidth,
        P::BorderRightWidth,
        P::BorderBottomWidth,
        P::BorderLeftWidth,
        P::BorderTopStyle,
        P::BorderRightStyle,
        P::BorderBottomStyle,
        P::BorderLeftStyle,
        P::BorderTopColor,
        P::BorderRightColor,
        P::BorderBottomColor,
        P::BorderLeftColor,
    ];
    const BORDER_TOP: &[P] = &[P::BorderTopWidth, P::BorderTopStyle, P::BorderTopColor];
    const BORDER_RIGHT: &[P] = &[
        P::BorderRightWidth,
        P::BorderRightStyle,
        P::BorderRightColor,
    ];
    const BORDER_BOTTOM: &[P] = &[
        P::BorderBottomWidth,
        P::BorderBottomStyle,
        P::BorderBottomColor,
    ];
    const BORDER_LEFT: &[P] = &[P::BorderLeftWidth, P::BorderLeftStyle, P::BorderLeftColor];
    const INSET: &[P] = &[P::Top, P::Right, P::Bottom, P::Left];
    const OVERFLOW: &[P] = &[P::OverflowX, P::OverflowY];
    const CONTAINER: &[P] = &[P::ContainerName, P::ContainerType];
    const CONTAIN_INTRINSIC_SIZE: &[P] = &[P::ContainIntrinsicWidth, P::ContainIntrinsicHeight];
    const FLEX: &[P] = &[P::FlexGrow, P::FlexShrink, P::FlexBasis];
    const FLEX_FLOW: &[P] = &[P::FlexDirection, P::FlexWrap];
    const GAP: &[P] = &[P::RowGap, P::ColumnGap];
    const GRID_TEMPLATE: &[P] = &[
        P::GridTemplateRows,
        P::GridTemplateColumns,
        P::GridTemplateAreas,
    ];
    const GRID: &[P] = &[
        P::GridTemplateRows,
        P::GridTemplateColumns,
        P::GridTemplateAreas,
        P::GridAutoRows,
        P::GridAutoColumns,
        P::GridAutoFlow,
    ];
    const GRID_AREA: &[P] = &[
        P::GridRowStart,
        P::GridColumnStart,
        P::GridRowEnd,
        P::GridColumnEnd,
    ];
    const OUTLINE: &[P] = &[P::OutlineWidth, P::OutlineStyle, P::OutlineColor];
    const BORDER_RADIUS: &[P] = &[
        P::BorderTopLeftRadius,
        P::BorderTopRightRadius,
        P::BorderBottomRightRadius,
        P::BorderBottomLeftRadius,
    ];
    const TEXT_DECORATION: &[P] = &[
        P::TextDecorationLine,
        P::TextDecorationStyle,
        P::TextDecorationColor,
    ];
    const FONT: &[P] = &[
        P::FontStyle,
        P::FontVariantCaps,
        P::FontWeight,
        P::FontStretch,
        P::FontSize,
        P::LineHeight,
        P::FontFamily,
    ];
    const BACKGROUND: &[P] = &[
        P::BackgroundColor,
        P::BackgroundImage,
        P::BackgroundPosition,
        P::BackgroundSize,
        P::BackgroundRepeat,
        P::BackgroundAttachment,
        P::BackgroundOrigin,
        P::BackgroundClip,
    ];
    const MASK: &[P] = &[P::MaskImage, P::MaskMode];
    if let Some(longhands) = crate::logical::shorthand_longhands(name) {
        return Some(longhands);
    }
    Some(match name {
        "margin" => MARGIN,
        "padding" => PADDING,
        "border-width" => BORDER_WIDTH,
        "border-style" => BORDER_STYLE,
        "border-color" => BORDER_COLOR,
        "border" => BORDER,
        "border-top" => BORDER_TOP,
        "border-right" => BORDER_RIGHT,
        "border-bottom" => BORDER_BOTTOM,
        "border-left" => BORDER_LEFT,
        "inset" => INSET,
        "overflow" => OVERFLOW,
        "container" => CONTAINER,
        "contain-intrinsic-size" => CONTAIN_INTRINSIC_SIZE,
        "flex" => FLEX,
        "flex-flow" => FLEX_FLOW,
        "gap" | "grid-gap" => GAP,
        "grid-template" => GRID_TEMPLATE,
        "grid" => GRID,
        "grid-area" => GRID_AREA,
        "grid-row" => &[P::GridRowStart, P::GridRowEnd],
        "grid-column" => &[P::GridColumnStart, P::GridColumnEnd],
        "place-content" => &[P::AlignContent, P::JustifyContent],
        "list-style" => &[P::ListStyleType, P::ListStylePosition],
        "columns" => &[P::ColumnWidth, P::ColumnCount],
        "page-break-before" => &[P::BreakBefore],
        "page-break-after" => &[P::BreakAfter],
        "page-break-inside" => &[P::BreakInside],
        "place-items" => &[P::AlignItems, P::JustifyItems],
        "place-self" => &[P::AlignSelf, P::JustifySelf],
        "text-decoration" => TEXT_DECORATION,
        "outline" => OUTLINE,
        "border-radius" => BORDER_RADIUS,
        "font" => FONT,
        "background" => BACKGROUND,
        "mask" => MASK,
        "transition" => crate::animation::TRANSITION,
        "animation" => crate::animation::ANIMATION,
        "animation-range" => &[P::AnimationRangeStart, P::AnimationRangeEnd],
        "scroll-timeline" => &[P::ScrollTimelineName, P::ScrollTimelineAxis],
        "view-timeline" => &[
            P::ViewTimelineName,
            P::ViewTimelineAxis,
            P::ViewTimelineInset,
        ],
        _ => {
            let id = PropertyId::from_name(name)?;
            let index = PropertyId::ALL.iter().position(|&p| p == id)?;
            &PropertyId::ALL[index..=index]
        }
    })
}

/// Serialize a four-sided CSSOM shorthand from its resolved longhand values.
/// Names are ASCII case-insensitive. Missing longhands and unsupported
/// shorthands have no serialization.
pub fn serialize_four_sided_shorthand<'a>(
    name: &str,
    mut value: impl FnMut(PropertyId) -> Option<&'a str>,
) -> Option<String> {
    let canonical = [
        "margin",
        "padding",
        "border-width",
        "border-style",
        "border-color",
    ]
    .into_iter()
    .find(|candidate| name.eq_ignore_ascii_case(candidate))?;
    let &[top, right, bottom, left] = longhands_of(canonical)? else {
        return None;
    };
    let sides = [value(top)?, value(right)?, value(bottom)?, value(left)?];
    let [top, right, bottom, left] = sides;
    let count = if left != right {
        4
    } else if bottom != top {
        3
    } else if right != top {
        2
    } else {
        1
    };
    Some(sides[..count].join(" "))
}

/// `none | <custom-ident>+`, excluding `and`, `or`, `not` and `default`
/// (CSS Conditional 5 `<container-name>`).
fn container_name(parts: &[&Value]) -> Option<Vec<String>> {
    if let [only] = parts {
        if keyword(only, "none") {
            return Some(Vec::new());
        }
    }
    if parts.is_empty() {
        return None;
    }
    parts
        .iter()
        .map(|v| {
            let name = ident(v)?;
            let reserved = ["none", "and", "or", "not", "default"]
                .iter()
                .any(|r| name.eq_ignore_ascii_case(r))
                || CssWideKeyword::from_name(name).is_some();
            (!reserved).then(|| name.to_owned())
        })
        .collect()
}

pub(crate) fn ident(value: &Value) -> Option<&str> {
    match value.token()? {
        Token::Ident(ident) => Some(ident),
        _ => None,
    }
}

pub(crate) fn keyword(value: &Value, expected: &str) -> bool {
    ident(value).is_some_and(|i| i.eq_ignore_ascii_case(expected))
}

pub(crate) fn length(value: &Value) -> Option<Length> {
    length_quirks(value, false)
}

pub(crate) fn length_quirks(value: &Value, quirks: bool) -> Option<Length> {
    match value.token()? {
        Token::Dimension(n, unit) => Some(Length {
            value: n.value,
            unit: LengthUnit::from_name(unit)?,
        }),
        Token::Number(n) if n.value == 0.0 || quirks => Some(Length::px(n.value)),
        _ => None,
    }
}

pub(crate) fn color_quirks(value: &Value, quirks: bool) -> Option<Color> {
    if quirks {
        Color::parse_quirky(value)
    } else {
        Color::parse(value)
    }
}

pub(crate) fn math_function(value: &Value) -> bool {
    matches!(&value.value, ComponentValue::Function { name, .. } if is_math_function(name))
}

/// A `<length-percentage>`, including math functions. A math function stays
/// a [`LengthPercentage::Calc`] even when it simplifies to one value, so it
/// serializes as written and its range is checked only once it resolves.
pub(crate) fn length_percentage(value: &Value) -> Option<LengthPercentage> {
    length_percentage_quirks(value, false)
}

pub(crate) fn length_percentage_quirks(value: &Value, quirks: bool) -> Option<LengthPercentage> {
    if math_function(value) {
        return Calc::parse_length_percentage(value).map(|c| LengthPercentage::Calc(Box::new(c)));
    }
    match value.token()? {
        Token::Percentage(n) => Some(LengthPercentage::Percentage(n.value)),
        _ => length_quirks(value, quirks).map(LengthPercentage::Length),
    }
}

pub(crate) fn nonnegative(value: &Value) -> Option<LengthPercentage> {
    nonnegative_quirks(value, false)
}

pub(crate) fn nonnegative_quirks(value: &Value, quirks: bool) -> Option<LengthPercentage> {
    length_percentage_quirks(value, quirks).filter(|lp| !lp.is_negative())
}

pub(crate) fn lp_or_auto(value: &Value, allow_negative: bool) -> Option<LengthPercentageOrAuto> {
    lp_or_auto_quirks(value, allow_negative, false)
}

pub(crate) fn lp_or_auto_quirks(
    value: &Value,
    allow_negative: bool,
    quirks: bool,
) -> Option<LengthPercentageOrAuto> {
    if keyword(value, "auto") {
        return Some(LengthPercentageOrAuto::Auto);
    }
    let lp = length_percentage_quirks(value, quirks)?;
    (allow_negative || !lp.is_negative()).then_some(LengthPercentageOrAuto::LengthPercentage(lp))
}

/// `<length-percentage [0,∞]>{1,2}`; one value sets both radii.
fn corner_radius(parts: &[&Value]) -> Option<CornerRadius> {
    let (horizontal, vertical) = match parts {
        [both] => (nonnegative(both)?, nonnegative(both)?),
        [h, v] => (nonnegative(h)?, nonnegative(v)?),
        _ => return None,
    };
    Some(CornerRadius {
        horizontal,
        vertical,
    })
}

pub(crate) fn border_width(value: &Value) -> Option<BorderWidth> {
    border_width_quirks(value, false)
}

pub(crate) fn border_width_quirks(value: &Value, quirks: bool) -> Option<BorderWidth> {
    if let Some(name) = ident(value) {
        return match name.to_ascii_lowercase().as_str() {
            "thin" => Some(BorderWidth::Thin),
            "medium" => Some(BorderWidth::Medium),
            "thick" => Some(BorderWidth::Thick),
            _ => None,
        };
    }
    if math_function(value) {
        return Calc::parse_length(value).map(|c| BorderWidth::Calc(Box::new(c)));
    }
    length_quirks(value, quirks)
        .filter(|l| l.value >= 0.0)
        .map(BorderWidth::Length)
}

fn display(parts: &[&Value]) -> Option<Display> {
    let names: Vec<String> = parts
        .iter()
        .map(|v| ident(v).map(str::to_ascii_lowercase))
        .collect::<Option<_>>()?;
    match names.as_slice() {
        [one] => Display::from_name(one).or(match one.as_str() {
            "-webkit-box" | "-webkit-flex" | "-moz-box" | "-ms-flexbox" => Some(Display::Flex),
            "-webkit-inline-flex"
            | "-webkit-inline-box"
            | "-moz-inline-box"
            | "-ms-inline-flexbox" => Some(Display::InlineFlex),
            _ => None,
        }),
        [a, b] => {
            let (outer, inner) = if matches!(a.as_str(), "block" | "inline") {
                (a.as_str(), b.as_str())
            } else {
                (b.as_str(), a.as_str())
            };
            Some(match (outer, inner) {
                ("block", "flow") => Display::Block,
                ("inline", "flow") => Display::Inline,
                ("block", "flow-root") => Display::FlowRoot,
                ("inline", "flow-root") => Display::InlineBlock,
                ("block", "flex") => Display::Flex,
                ("inline", "flex") => Display::InlineFlex,
                ("block", "grid") => Display::Grid,
                ("inline", "grid") => Display::InlineGrid,
                ("block", "table") => Display::Table,
                ("inline", "table") => Display::InlineTable,
                ("block", "list-item") => Display::ListItem,
                _ => return None,
            })
        }
        _ => None,
    }
}

fn font_family(parts: &[&Value]) -> Option<Vec<FamilyName>> {
    let mut families = Vec::new();
    for entry in parts.split(|v| v.token() == Some(&Token::Comma)) {
        let family = match entry {
            [] => return None,
            [single] => match single.token()? {
                Token::String(name) => FamilyName::Named(name.clone()),
                Token::Ident(name) => match GenericFamily::from_name(name) {
                    Some(generic) => FamilyName::Generic(generic),
                    None if CssWideKeyword::from_name(name).is_some()
                        || name.eq_ignore_ascii_case("default") =>
                    {
                        return None;
                    }
                    None => FamilyName::Named(name.clone()),
                },
                _ => return None,
            },
            several => {
                let words: Vec<&str> = several.iter().map(|v| ident(v)).collect::<Option<_>>()?;
                // Each word is a <custom-ident>, and a keyword-like word
                // (a generic family, a CSS-wide keyword) must be quoted.
                if words.iter().any(|word| {
                    GenericFamily::from_name(word).is_some()
                        || CssWideKeyword::from_name(word).is_some()
                        || word.eq_ignore_ascii_case("default")
                }) {
                    return None;
                }
                FamilyName::Named(words.join(" "))
            }
        };
        families.push(family);
    }
    Some(families)
}

pub(crate) fn number(value: &Value) -> Option<f64> {
    match value.token()? {
        Token::Number(n) => Some(n.value),
        _ => None,
    }
}

/// A `<number>` in `min..=max`. A literal outside the range is invalid; a
/// math function's result is clamped to it instead (CSS Values 4 §10.9).
pub(crate) fn number_in(value: &Value, min: f64, max: f64) -> Option<f64> {
    if math_function(value) {
        return Calc::parse_number(value).map(|n| censor(n).clamp(min, max));
    }
    number(value).filter(|n| (min..=max).contains(n))
}

/// The only value of a one-value list entry.
fn single<'a>(parts: &[&'a Value]) -> Option<&'a Value> {
    match parts {
        [one] => Some(*one),
        _ => None,
    }
}

/// Saturate a finite integer-valued number to `i32`.
fn saturate_i32(n: f64) -> i32 {
    // The clamp bounds the cast: every value in range converts exactly.
    n.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}

/// `column-count` (CSS Multicol 1 §3.2): `auto` or a positive integer.
fn column_count(value: &Value) -> Option<ZIndex> {
    match z_index(value)? {
        ZIndex::Integer(n) if n < 1 => None,
        count => Some(count),
    }
}

/// `column-width` (CSS Multicol 1 §3.1): `auto` or a non-negative length.
fn column_width(value: &Value) -> Option<LengthPercentageOrAuto> {
    match lp_or_auto(value, false)? {
        LengthPercentageOrAuto::LengthPercentage(LengthPercentage::Percentage(_)) => None,
        width => Some(width),
    }
}

/// `columns` (CSS Multicol 1 §3.3): a width and a count in either order,
/// each optional (`auto` fills either).
fn columns(parts: &[&Value]) -> Option<Vec<PropertyValue>> {
    if parts.is_empty() || parts.len() > 2 {
        return None;
    }
    let (mut count, mut width, mut autos) = (None, None, 0);
    for part in parts {
        if keyword(part, "auto") {
            autos += 1;
        } else if let Some(n) = column_count(part).filter(|c| *c != ZIndex::Auto) {
            if count.replace(n).is_some() {
                return None;
            }
        } else if width.replace(column_width(part)?).is_some() {
            return None;
        }
    }
    let _ = autos;
    Some(vec![
        PropertyValue::LengthPercentageOrAuto(width.unwrap_or(LengthPercentageOrAuto::Auto)),
        PropertyValue::ZIndex(count.unwrap_or(ZIndex::Auto)),
    ])
}

fn z_index(value: &Value) -> Option<ZIndex> {
    if keyword(value, "auto") {
        return Some(ZIndex::Auto);
    }
    integer(value).map(ZIndex::Integer)
}

/// An `<integer>`, saturated to `i32`.
pub(crate) fn integer(value: &Value) -> Option<i32> {
    if math_function(value) {
        // Math functions in an `<integer>` slot round to the nearest
        // integer, halfway cases toward +infinity (CSS Values 4 §10.9).
        let n = censor(Calc::parse_number(value)?);
        return Some(saturate_i32((n + 0.5).floor()));
    }
    match value.token()? {
        Token::Number(n) if n.integer => Some(saturate_i32(n.value)),
        _ => None,
    }
}

/// A nonnegative `<number>` (`flex-grow`, `flex-shrink`).
fn flex_factor(value: &Value) -> Option<f64> {
    number_in(value, 0.0, f64::MAX)
}

/// `none | [<'flex-grow'> <'flex-shrink'>? || <'flex-basis'>]` (CSS Flexbox
/// 1 §7.1). An omitted basis is `0`; a unitless zero that does not follow
/// two flex factors is a flex factor.
fn flex(parts: &[&Value]) -> Option<Vec<PropertyValue>> {
    let zero = || {
        FlexBasis::Size(Size::LengthPercentage(LengthPercentage::Length(
            Length::px(0.0),
        )))
    };
    let (grow, shrink, basis) = match parts {
        [one] if keyword(one, "none") => (0.0, 0.0, FlexBasis::Size(Size::Auto)),
        [one] if keyword(one, "auto") => (1.0, 1.0, FlexBasis::Size(Size::Auto)),
        [g] => match flex_factor(g) {
            Some(g) => (g, 1.0, zero()),
            None => (1.0, 1.0, flex::flex_basis(g)?),
        },
        [a, b] => match (flex_factor(a), flex_factor(b)) {
            (Some(g), Some(s)) => (g, s, zero()),
            (Some(g), None) => (g, 1.0, flex::flex_basis(b)?),
            (None, Some(g)) => (g, 1.0, flex::flex_basis(a)?),
            (None, None) => return None,
        },
        [a, b, c] => match (flex_factor(a), flex_factor(b)) {
            (Some(g), Some(s)) => (g, s, flex::flex_basis(c)?),
            _ => (flex_factor(b)?, flex_factor(c)?, flex::flex_basis(a)?),
        },
        _ => return None,
    };
    if parts.iter().any(|v| keyword(v, "none")) && parts.len() > 1 {
        return None;
    }
    Some(vec![
        PropertyValue::Number(grow),
        PropertyValue::Number(shrink),
        PropertyValue::FlexBasis(basis),
    ])
}

/// `<'flex-direction'> || <'flex-wrap'>`.
fn flex_flow(parts: &[&Value]) -> Option<Vec<PropertyValue>> {
    let (mut direction, mut wrap) = (None, None);
    for v in parts {
        let name = ident(v)?;
        if let Some(d) = FlexDirection::from_name(name) {
            direction.replace(d).is_none().then_some(())?;
        } else {
            wrap.replace(FlexWrap::from_name(name)?)
                .is_none()
                .then_some(())?;
        }
    }
    (!parts.is_empty()).then_some(())?;
    Some(vec![
        PropertyValue::FlexDirection(direction.unwrap_or(FlexDirection::Row)),
        PropertyValue::FlexWrap(wrap.unwrap_or(FlexWrap::Nowrap)),
    ])
}

fn max_size(value: &Value, quirks: bool) -> Option<MaxSize> {
    if keyword(value, "none") {
        return Some(MaxSize::None);
    }
    if let Some(k) = flex::size_keyword(value) {
        return Some(match k {
            SizeKeyword::Min => MaxSize::MinContent,
            SizeKeyword::Max => MaxSize::MaxContent,
            SizeKeyword::Fit(lp) => MaxSize::FitContent(lp),
        });
    }
    nonnegative_quirks(value, quirks).map(MaxSize::LengthPercentage)
}

fn size_quirks(value: &Value, quirks: bool) -> Option<Size> {
    if let Some(v) = flex::size(value) {
        return Some(v);
    }
    if quirks {
        return nonnegative_quirks(value, true).map(Size::LengthPercentage);
    }
    None
}

fn opacity(value: &Value) -> Option<f64> {
    if math_function(value) {
        return Calc::parse_number(value);
    }
    match value.token()? {
        Token::Number(n) => Some(n.value),
        Token::Percentage(n) => Some(n.value / 100.0),
        _ => None,
    }
}

fn spacing(value: &Value, quirks: bool) -> Option<Spacing> {
    if keyword(value, "normal") {
        return Some(Spacing::Normal);
    }
    length_percentage_quirks(value, quirks).map(Spacing::LengthPercentage)
}

fn font_stretch(value: &Value) -> Option<FontStretch> {
    if let Some(name) = ident(value) {
        return FontStretchKeyword::from_name(name).map(FontStretch::Keyword);
    }
    match value.token()? {
        Token::Percentage(n) if n.value >= 0.0 => Some(FontStretch::Percentage(n.value)),
        _ => None,
    }
}

/// Lowercase identifiers, or `None` if any part is not an identifier.
fn idents(parts: &[&Value]) -> Option<Vec<String>> {
    parts
        .iter()
        .map(|v| ident(v).map(str::to_ascii_lowercase))
        .collect()
}

/// Set `flag`, failing if it was already set.
fn once(flag: &mut bool) -> Option<()> {
    (!std::mem::replace(flag, true)).then_some(())
}

fn text_transform(parts: &[&Value]) -> Option<TextTransform> {
    let names = idents(parts)?;
    if names == ["none"] {
        return Some(TextTransform::default());
    }
    let mut t = TextTransform::default();
    for name in &names {
        match name.as_str() {
            "full-width" => once(&mut t.full_width)?,
            "full-size-kana" => once(&mut t.full_size_kana)?,
            other => {
                let case = TextCase::from_name(other)?;
                if t.case.replace(case).is_some() {
                    return None;
                }
            }
        }
    }
    (!names.is_empty()).then_some(t)
}

/// Add one `text-decoration-line` keyword; `None` if it is not one or repeats.
fn add_line(line: &mut TextDecorationLine, name: &str) -> Option<()> {
    match name {
        "underline" => once(&mut line.underline),
        "overline" => once(&mut line.overline),
        "line-through" => once(&mut line.line_through),
        "blink" => once(&mut line.blink),
        _ => None,
    }
}

fn decoration_line(parts: &[&Value]) -> Option<TextDecorationLine> {
    let names = idents(parts)?;
    if names == ["none"] {
        return Some(TextDecorationLine::default());
    }
    let mut line = TextDecorationLine::default();
    for name in &names {
        add_line(&mut line, name)?;
    }
    (!names.is_empty()).then_some(line)
}

/// `text-decoration`: `<line> || <style> || <color>`, where the line keywords
/// must be adjacent.
fn text_decoration(parts: &[&Value]) -> Option<Vec<PropertyValue>> {
    #[derive(PartialEq)]
    enum State {
        Unseen,
        Open,
        Closed,
    }
    let mut line = TextDecorationLine::default();
    let mut state = State::Unseen;
    let (mut style, mut color) = (None, None);
    for v in parts {
        let name = ident(v).map(str::to_ascii_lowercase);
        if let Some(name) = &name {
            if name == "none" && state == State::Unseen {
                state = State::Closed;
                continue;
            }
            let mut probe = line;
            if add_line(&mut probe, name).is_some() {
                if state == State::Closed {
                    return None;
                }
                line = probe;
                state = State::Open;
                continue;
            }
        }
        if state == State::Open {
            state = State::Closed;
        }
        if style.is_none() {
            if let Some(s) = name.as_deref().and_then(TextDecorationStyle::from_name) {
                style = Some(s);
                continue;
            }
        }
        if color.is_none() {
            if let Some(c) = Color::parse(v) {
                color = Some(c);
                continue;
            }
        }
        return None;
    }
    Some(vec![
        PropertyValue::TextDecorationLine(line),
        PropertyValue::TextDecorationStyle(style.unwrap_or(TextDecorationStyle::Solid)),
        PropertyValue::Color(color.unwrap_or(Color::CurrentColor)),
    ])
}

/// The `font` shorthand (CSS Fonts 4 §2.8): up to four of style,
/// `small-caps`, weight and width keywords (or `normal`) in any order, then
/// the size, an optional `/ line-height` and the family list. System font
/// keywords (`caption`, `menu`, ...) are not supported yet.
fn font(parts: &[&Value]) -> Option<Vec<PropertyValue>> {
    let (mut style, mut caps, mut weight, mut stretch) = (None, None, None, None);
    let mut i = 0;
    while i < parts.len() && i < 4 {
        let v = parts[i];
        if let Some(name) = ident(v) {
            let lower = name.to_ascii_lowercase();
            if lower == "normal" {
            } else if let Some(s) = FontStyle::from_name(&lower).filter(|_| style.is_none()) {
                style = Some(s);
            } else if lower == "small-caps" && caps.is_none() {
                caps = Some(FontVariantCaps::SmallCaps);
            } else if let Some(w) = match lower.as_str() {
                "bold" => Some(FontWeight::Bold),
                "bolder" => Some(FontWeight::Bolder),
                "lighter" => Some(FontWeight::Lighter),
                _ => None,
            }
            .filter(|_| weight.is_none())
            {
                weight = Some(w);
            } else if let Some(k) =
                FontStretchKeyword::from_name(&lower).filter(|_| stretch.is_none())
            {
                stretch = Some(FontStretch::Keyword(k));
            } else {
                break;
            }
        } else if let Some(w) = number_in(v, 1.0, 1000.0).filter(|_| weight.is_none()) {
            weight = Some(FontWeight::Number(w));
        } else if number(v).is_some_and(|n| n != 0.0) {
            // A number that is not a valid weight (and not a unitless zero
            // size) makes the declaration invalid.
            return None;
        } else {
            break;
        }
        i += 1;
    }
    let size = longhand(PropertyId::FontSize, &[parts.get(i)?])?;
    i += 1;
    let mut line_height = PropertyValue::LineHeight(LineHeight::Normal);
    if parts.get(i).and_then(|v| v.token()) == Some(&Token::Delim('/')) {
        line_height = longhand(PropertyId::LineHeight, &[parts.get(i + 1)?])?;
        i += 2;
    }
    let family = font_family(&parts[i..])?;
    Some(vec![
        PropertyValue::FontStyle(style.unwrap_or(FontStyle::Normal)),
        PropertyValue::FontVariantCaps(caps.unwrap_or(FontVariantCaps::Normal)),
        PropertyValue::FontWeight(weight.unwrap_or(FontWeight::Normal)),
        PropertyValue::FontStretch(
            stretch.unwrap_or(FontStretch::Keyword(FontStretchKeyword::Normal)),
        ),
        size,
        line_height,
        PropertyValue::FontFamily(family),
    ])
}

/// Parse a longhand value from its non-whitespace component values.
pub(crate) fn longhand(property: PropertyId, parts: &[&Value]) -> Option<PropertyValue> {
    longhand_quirks(property, parts, false)
}

/// Parse a longhand value, optionally enabling CSS Quirks Mode §3.1 and §3.2.
pub(crate) fn longhand_quirks(
    property: PropertyId,
    parts: &[&Value],
    quirks: bool,
) -> Option<PropertyValue> {
    use PropertyId as P;
    if property.is_logical() {
        // A logical longhand has its physical counterparts' grammar.
        return longhand_quirks(property.physical_template(), parts, quirks);
    }
    if property == P::Display {
        return display(parts).map(PropertyValue::Display);
    }
    match property {
        P::AnimationTimingFunction | P::TransitionTimingFunction => {
            return EasingList::parse(parts).map(PropertyValue::Easing);
        }
        P::TransitionProperty
        | P::TransitionDuration
        | P::TransitionDelay
        | P::TransitionBehavior
        | P::AnimationName
        | P::AnimationDuration
        | P::AnimationDelay
        | P::AnimationIterationCount
        | P::AnimationDirection
        | P::AnimationFillMode
        | P::AnimationPlayState
        | P::AnimationComposition
        | P::AnimationTimeline
        | P::AnimationRangeStart
        | P::AnimationRangeEnd
        | P::ScrollTimelineName
        | P::ScrollTimelineAxis
        | P::ViewTimelineName
        | P::ViewTimelineAxis
        | P::ViewTimelineInset => return crate::animation::longhand(property, parts),
        P::AnchorName | P::PositionAnchor | P::PositionArea | P::ViewTransitionName => {
            return crate::anchor::longhand(property, parts);
        }
        P::GridTemplateRows
        | P::GridTemplateColumns
        | P::GridTemplateAreas
        | P::GridAutoRows
        | P::GridAutoColumns
        | P::GridAutoFlow
        | P::GridRowStart
        | P::GridColumnStart
        | P::GridRowEnd
        | P::GridColumnEnd => return crate::grid::longhand(property, parts),
        P::FontFamily => return font_family(parts).map(PropertyValue::FontFamily),
        P::TextTransform => return text_transform(parts).map(PropertyValue::TextTransform),
        P::TextDecorationLine => {
            return decoration_line(parts).map(PropertyValue::TextDecorationLine);
        }
        P::Contain => return crate::contain::contain(parts),
        P::FontVariationSettings => return crate::font_settings::variation_settings(parts),
        P::FontFeatureSettings => return crate::font_settings::feature_settings(parts),
        P::FontPalette => return crate::font_settings::palette(parts),
        P::ContainIntrinsicWidth | P::ContainIntrinsicHeight => {
            return crate::contain::intrinsic(parts);
        }
        P::BackgroundImage => {
            return background::list(parts, |p| background::image(single(p)?))
                .map(PropertyValue::BackgroundImage);
        }
        P::BackgroundPosition => {
            return background::list(parts, |p| background::position_quirks(p, quirks))
                .map(PropertyValue::BackgroundPosition);
        }
        P::BackgroundSize => {
            return background::list(parts, background::size).map(PropertyValue::BackgroundSize);
        }
        P::BackgroundRepeat => {
            return background::list(parts, background::repeat)
                .map(PropertyValue::BackgroundRepeat);
        }
        P::BackgroundAttachment => {
            return background::list(parts, |p| Attachment::from_name(ident(single(p)?)?))
                .map(PropertyValue::BackgroundAttachment);
        }
        P::BackgroundOrigin | P::BackgroundClip => {
            return background::list(parts, |p| VisualBox::from_name(ident(single(p)?)?))
                .map(PropertyValue::BackgroundBox);
        }
        P::ContainerName => return container_name(parts).map(PropertyValue::ContainerName),
        P::ClipPath => return crate::shape::clip_path(parts).map(PropertyValue::ClipPath),
        P::BoxShadow => return crate::effects::box_shadow(parts).map(PropertyValue::BoxShadow),
        P::TextShadow => return crate::effects::text_shadow(parts).map(PropertyValue::TextShadow),
        P::MaskImage => {
            return background::list(parts, |p| background::image(single(p)?))
                .map(PropertyValue::MaskImage);
        }
        P::MaskMode => {
            return background::list(parts, |p| crate::MaskMode::from_name(ident(single(p)?)?))
                .map(PropertyValue::MaskMode);
        }
        P::ObjectPosition => {
            return background::position(parts).map(PropertyValue::ObjectPosition);
        }
        P::Filter => return crate::effects::filter(parts).map(PropertyValue::Filter),
        P::Transform => {
            return crate::transform::transform_list(parts).map(PropertyValue::Transform);
        }
        P::Translate => {
            return crate::transform::translate(parts).map(PropertyValue::IndividualTransform);
        }
        P::Rotate => {
            return crate::transform::rotate(parts).map(PropertyValue::IndividualTransform);
        }
        P::Scale => return crate::transform::scale(parts).map(PropertyValue::IndividualTransform),
        P::TransformOrigin => {
            let (position, z) = match parts {
                [x, y, z] => (
                    background::position(&[*x, *y])?,
                    length_percentage(z)
                        .filter(|z| !matches!(z, LengthPercentage::Percentage(_)))?,
                ),
                _ => (background::position(parts)?, LengthPercentage::ZERO),
            };
            return Some(PropertyValue::TransformOrigin(position, z));
        }
        P::PerspectiveOrigin => {
            return background::position(parts).map(PropertyValue::PerspectiveOrigin);
        }
        P::BorderSpacing => {
            // <length [0,∞]>{1,2}; percentages are invalid (CSS 2.2 §17.6.1).
            let one = |v: &Value| {
                length_percentage_quirks(v, quirks)
                    .filter(|d| !d.is_negative() && !matches!(d, LengthPercentage::Percentage(_)))
            };
            return match parts {
                [h] => {
                    let h = one(h)?;
                    Some(PropertyValue::BorderSpacing(h.clone(), h))
                }
                [h, v] => Some(PropertyValue::BorderSpacing(one(h)?, one(v)?)),
                _ => None,
            };
        }
        P::BorderTopLeftRadius
        | P::BorderTopRightRadius
        | P::BorderBottomRightRadius
        | P::BorderBottomLeftRadius => {
            return corner_radius(parts).map(PropertyValue::BorderRadius);
        }
        P::JustifyContent
        | P::AlignContent
        | P::AlignItems
        | P::AlignSelf
        | P::JustifyItems
        | P::JustifySelf => {
            let which = match property {
                P::JustifyContent => AlignProperty::JustifyContent,
                P::AlignContent => AlignProperty::AlignContent,
                P::AlignItems => AlignProperty::AlignItems,
                P::JustifyItems => AlignProperty::JustifyItems,
                P::JustifySelf => AlignProperty::JustifySelf,
                _ => AlignProperty::AlignSelf,
            };
            return flex::alignment(parts, which).map(PropertyValue::Alignment);
        }
        _ => {}
    }
    let [value] = parts else {
        return None;
    };
    let name = || ident(value);
    Some(match property {
        P::Display
        | P::AnimationTimingFunction
        | P::TransitionTimingFunction
        | P::TransitionProperty
        | P::TransitionDuration
        | P::TransitionDelay
        | P::TransitionBehavior
        | P::AnimationName
        | P::AnimationDuration
        | P::AnimationDelay
        | P::AnimationIterationCount
        | P::AnimationDirection
        | P::AnimationFillMode
        | P::AnimationPlayState
        | P::AnimationComposition
        | P::AnimationTimeline
        | P::AnimationRangeStart
        | P::AnimationRangeEnd
        | P::ScrollTimelineName
        | P::ScrollTimelineAxis
        | P::ViewTimelineName
        | P::ViewTimelineAxis
        | P::ViewTimelineInset
        | P::AnchorName
        | P::PositionAnchor
        | P::PositionArea
        | P::ViewTransitionName
        | P::FontFamily
        | P::TextTransform
        | P::TextDecorationLine
        | P::Contain
        | P::FontVariationSettings
        | P::FontFeatureSettings
        | P::FontPalette
        | P::ContainIntrinsicWidth
        | P::ContainIntrinsicHeight
        | P::BackgroundImage
        | P::BackgroundPosition
        | P::BackgroundSize
        | P::BackgroundRepeat
        | P::BackgroundAttachment
        | P::BackgroundOrigin
        | P::BackgroundClip
        | P::ContainerName
        | P::JustifyContent
        | P::AlignContent
        | P::AlignItems
        | P::AlignSelf
        | P::JustifyItems
        | P::JustifySelf
        | P::GridTemplateRows
        | P::GridTemplateColumns
        | P::GridTemplateAreas
        | P::GridAutoRows
        | P::GridAutoColumns
        | P::GridAutoFlow
        | P::GridRowStart
        | P::GridColumnStart
        | P::GridRowEnd
        | P::GridColumnEnd
        | P::BorderTopLeftRadius
        | P::BorderTopRightRadius
        | P::BorderBottomRightRadius
        | P::BorderBottomLeftRadius
        | P::ClipPath
        | P::BoxShadow
        | P::TextShadow
        | P::MaskImage
        | P::MaskMode
        | P::ObjectPosition
        | P::Filter
        | P::Transform
        | P::Translate
        | P::Rotate
        | P::Scale
        | P::TransformOrigin
        | P::PerspectiveOrigin
        | P::BorderSpacing => unreachable!("handled above"),
        P::BorderImageSource => PropertyValue::Image(background::image(value)?),
        P::ObjectFit => PropertyValue::ObjectFit(ObjectFit::from_name(name()?)?),
        P::ImageRendering => PropertyValue::ImageRendering(ImageRendering::from_name(name()?)?),
        P::Perspective => {
            PropertyValue::Perspective(if keyword(value, "none") {
                None
            } else {
                Some(length_percentage(value).filter(|d| {
                    !d.is_negative() && !matches!(d, LengthPercentage::Percentage(_))
                })?)
            })
        }
        P::BackfaceVisibility => {
            PropertyValue::BackfaceVisibility(crate::BackfaceVisibility::from_name(name()?)?)
        }
        P::TransformStyle => {
            PropertyValue::TransformStyle(crate::TransformStyle::from_name(name()?)?)
        }
        P::MixBlendMode => PropertyValue::BlendMode(crate::BlendMode::from_name(name()?)?),
        P::Isolation => PropertyValue::Isolation(crate::Isolation::from_name(name()?)?),
        P::FlexDirection => PropertyValue::FlexDirection(FlexDirection::from_name(name()?)?),
        P::FlexWrap => PropertyValue::FlexWrap(FlexWrap::from_name(name()?)?),
        P::FlexGrow | P::FlexShrink => PropertyValue::Number(flex_factor(value)?),
        P::FlexBasis => PropertyValue::FlexBasis(flex::flex_basis(value)?),
        P::Order => PropertyValue::Integer(integer(value)?),
        P::RowGap | P::ColumnGap => PropertyValue::Gap(flex::gap(value)?),
        P::ContainerType => PropertyValue::ContainerType(ContainerType::from_name(name()?)?),
        P::FontOpticalSizing => {
            PropertyValue::FontOpticalSizing(crate::FontOpticalSizing::from_name(name()?)?)
        }
        P::ContentVisibility => {
            PropertyValue::ContentVisibility(crate::ContentVisibility::from_name(name()?)?)
        }
        P::FontVariantCaps => PropertyValue::FontVariantCaps(FontVariantCaps::from_name(name()?)?),
        P::FontStretch => PropertyValue::FontStretch(font_stretch(value)?),
        P::Position => PropertyValue::Position(Position::from_name(name()?)?),
        P::Top | P::Right | P::Bottom | P::Left => match lp_or_auto_quirks(value, true, quirks) {
            Some(v) => PropertyValue::LengthPercentageOrAuto(v),
            None => crate::anchor::anchored(value, false, |fallback| {
                Some(PropertyValue::LengthPercentageOrAuto(match fallback {
                    Some(lp) => LengthPercentageOrAuto::LengthPercentage(lp.clone()),
                    None => LengthPercentageOrAuto::Auto,
                }))
            })?,
        },
        P::ZIndex => PropertyValue::ZIndex(z_index(value)?),
        P::ColumnCount => PropertyValue::ZIndex(column_count(value)?),
        P::ColumnWidth => PropertyValue::LengthPercentageOrAuto(column_width(value)?),
        P::Float => PropertyValue::Float(Float::from_name(name()?)?),
        P::Clear => PropertyValue::Clear(Clear::from_name(name()?)?),
        P::OverflowX | P::OverflowY => PropertyValue::Overflow(Overflow::from_name(name()?)?),
        P::Visibility => PropertyValue::Visibility(Visibility::from_name(name()?)?),
        P::BorderCollapse => PropertyValue::BorderCollapse(BorderCollapse::from_name(name()?)?),
        P::TableLayout => PropertyValue::TableLayout(TableLayout::from_name(name()?)?),
        P::CaptionSide => PropertyValue::CaptionSide(CaptionSide::from_name(name()?)?),
        P::BreakBefore | P::BreakAfter => {
            PropertyValue::BreakBetween(BreakBetween::from_name(name()?)?)
        }
        P::BreakInside => PropertyValue::BreakInside(BreakInside::from_name(name()?)?),
        // `orphans`, `widows` (CSS Fragmentation 3 §4.4): positive integers.
        P::Orphans | P::Widows => match z_index(value)? {
            ZIndex::Integer(n) if n >= 1 => PropertyValue::ZIndex(ZIndex::Integer(n)),
            _ => return None,
        },
        P::EmptyCells => PropertyValue::EmptyCells(EmptyCells::from_name(name()?)?),
        P::ListStyleType => PropertyValue::ListStyleType(ListStyleType::from_name(name()?)?),
        P::Fill | P::Stroke => PropertyValue::SvgPaint(svg_paint(std::slice::from_ref(value))?),
        P::StrokeWidth => PropertyValue::LengthPercentage(match value.token() {
            // SVG also takes a plain number of user units.
            Some(Token::Number(n)) if n.value >= 0.0 => {
                LengthPercentage::Length(Length::px(n.value))
            }
            _ => nonnegative(value)?,
        }),
        P::FillOpacity | P::StrokeOpacity => {
            PropertyValue::Opacity(opacity(value)?.clamp(0.0, 1.0))
        }
        P::FillRule => PropertyValue::FillRule(FillRule::from_name(name()?)?),
        P::StrokeLinecap => PropertyValue::StrokeLinecap(StrokeLinecap::from_name(name()?)?),
        P::StrokeLinejoin => PropertyValue::StrokeLinejoin(StrokeLinejoin::from_name(name()?)?),
        P::TextAnchor => PropertyValue::TextAnchor(TextAnchor::from_name(name()?)?),
        P::ListStylePosition => {
            PropertyValue::ListStylePosition(ListStylePosition::from_name(name()?)?)
        }
        P::Opacity => PropertyValue::Opacity(opacity(value)?),
        P::VerticalAlign => PropertyValue::VerticalAlign(match name() {
            Some(n) => VerticalAlign::Keyword(VerticalAlignKeyword::from_name(n)?),
            None => VerticalAlign::LengthPercentage(length_percentage_quirks(value, quirks)?),
        }),
        P::Direction => PropertyValue::Direction(Direction::from_name(name()?)?),
        P::WritingMode => PropertyValue::WritingMode(WritingMode::parse(name()?)?),
        P::TextOrientation => PropertyValue::TextOrientation(TextOrientation::from_name(name()?)?),
        P::TextCombineUpright => {
            PropertyValue::TextCombineUpright(TextCombineUpright::from_name(name()?)?)
        }
        P::TextAlign => PropertyValue::TextAlign(TextAlign::from_name(name()?)?),
        P::TextIndent => PropertyValue::LengthPercentage(length_percentage_quirks(value, quirks)?),
        P::LetterSpacing | P::WordSpacing => PropertyValue::Spacing(spacing(value, quirks)?),
        P::UnicodeBidi => PropertyValue::UnicodeBidi(UnicodeBidi::from_name(name()?)?),
        P::LineBreak => PropertyValue::LineBreak(LineBreak::from_name(name()?)?),
        P::WordBreak => PropertyValue::WordBreak(WordBreak::from_name(name()?)?),
        P::OverflowWrap => PropertyValue::OverflowWrap(OverflowWrap::from_name(name()?)?),
        P::Hyphens => PropertyValue::Hyphens(Hyphens::from_name(name()?)?),
        P::WhiteSpace => PropertyValue::WhiteSpace(WhiteSpace::from_name(name()?)?),
        P::TextDecorationStyle => {
            PropertyValue::TextDecorationStyle(TextDecorationStyle::from_name(name()?)?)
        }
        P::TextDecorationColor => PropertyValue::Color(Color::parse(value)?),
        P::OutlineWidth => PropertyValue::BorderWidth(border_width(value)?),
        P::OutlineStyle => PropertyValue::OutlineStyle(OutlineStyle::from_name(ident(value)?)?),
        P::OutlineColor => PropertyValue::Color(Color::parse(value)?),
        P::OutlineOffset => PropertyValue::LengthPercentage(if math_function(value) {
            LengthPercentage::Calc(Box::new(Calc::parse_length(value)?))
        } else {
            LengthPercentage::Length(length(value)?)
        }),
        P::Color
        | P::BackgroundColor
        | P::BorderTopColor
        | P::BorderRightColor
        | P::BorderBottomColor
        | P::BorderLeftColor => PropertyValue::Color(color_quirks(value, quirks)?),
        P::MarginTop | P::MarginRight | P::MarginBottom | P::MarginLeft => {
            PropertyValue::LengthPercentageOrAuto(lp_or_auto_quirks(value, true, quirks)?)
        }
        P::PaddingTop | P::PaddingRight | P::PaddingBottom | P::PaddingLeft => {
            PropertyValue::LengthPercentage(nonnegative_quirks(value, quirks)?)
        }
        P::BorderTopWidth | P::BorderRightWidth | P::BorderBottomWidth | P::BorderLeftWidth => {
            PropertyValue::BorderWidth(border_width_quirks(value, quirks)?)
        }
        P::BorderTopStyle | P::BorderRightStyle | P::BorderBottomStyle | P::BorderLeftStyle => {
            PropertyValue::BorderStyle(BorderStyle::from_name(ident(value)?)?)
        }
        P::Width | P::Height | P::MinWidth | P::MinHeight => match size_quirks(value, quirks) {
            Some(v) => PropertyValue::Size(v),
            None => crate::anchor::anchored(value, true, |fallback| {
                Some(PropertyValue::Size(match fallback {
                    Some(lp) if !lp.is_negative() => Size::LengthPercentage(lp.clone()),
                    Some(_) => return None,
                    None => Size::Auto,
                }))
            })?,
        },
        P::MaxWidth | P::MaxHeight => match max_size(value, quirks) {
            Some(v) => PropertyValue::MaxSize(v),
            None => crate::anchor::anchored(value, true, |fallback| {
                Some(PropertyValue::MaxSize(match fallback {
                    Some(lp) if !lp.is_negative() => MaxSize::LengthPercentage(lp.clone()),
                    Some(_) => return None,
                    None => MaxSize::None,
                }))
            })?,
        },
        P::BoxSizing => PropertyValue::BoxSizing(BoxSizing::from_name(ident(value)?)?),
        P::FontSize => PropertyValue::FontSize(match ident(value) {
            Some(name) => FontSize::Keyword(FontSizeKeyword::from_name(name)?),
            None => FontSize::LengthPercentage(nonnegative_quirks(value, quirks)?),
        }),
        P::FontWeight => PropertyValue::FontWeight(match ident(value) {
            Some(name) => match name.to_ascii_lowercase().as_str() {
                "normal" => FontWeight::Normal,
                "bold" => FontWeight::Bold,
                "bolder" => FontWeight::Bolder,
                "lighter" => FontWeight::Lighter,
                _ => return None,
            },
            None => FontWeight::Number(number_in(value, 1.0, 1000.0)?),
        }),
        P::FontStyle => PropertyValue::FontStyle(FontStyle::from_name(ident(value)?)?),
        P::LineHeight => PropertyValue::LineHeight(if keyword(value, "normal") {
            LineHeight::Normal
        } else if let Some(n) = number_in(value, 0.0, f64::MAX) {
            LineHeight::Number(n)
        } else if number(value).is_some() {
            return None;
        } else {
            LineHeight::LengthPercentage(nonnegative(value)?)
        }),
        _ => unreachable!("logical longhands are handled above"),
    })
}

/// Expand `top [right [bottom [left]]]` to four values.
/// A `border-top`-like value: width, style and color, each defaulted.
pub(crate) fn border_side(parts: &[&Value]) -> Option<[PropertyValue; 3]> {
    border_side_quirks(parts, false)
}

fn border_side_quirks(parts: &[&Value], quirks: bool) -> Option<[PropertyValue; 3]> {
    let (mut width, mut style, mut color) = (None, None, None);
    for v in parts {
        if width.is_none() {
            if let Some(w) = border_width_quirks(v, quirks) {
                width = Some(w);
                continue;
            }
        }
        if style.is_none() {
            if let Some(s) = ident(v).and_then(BorderStyle::from_name) {
                style = Some(s);
                continue;
            }
        }
        if color.is_none() {
            if let Some(c) = color_quirks(v, quirks) {
                color = Some(c);
                continue;
            }
        }
        return None;
    }
    Some([
        PropertyValue::BorderWidth(width.unwrap_or(BorderWidth::Medium)),
        PropertyValue::BorderStyle(style.unwrap_or(BorderStyle::None)),
        PropertyValue::Color(color.unwrap_or(Color::CurrentColor)),
    ])
}

fn four<T: Clone>(items: Vec<T>) -> Option<Vec<T>> {
    let mut items = items;
    match items.len() {
        1 => {
            let v = items[0].clone();
            items.extend([v.clone(), v.clone(), v]);
        }
        2 => {
            items.push(items[0].clone());
            items.push(items[1].clone());
        }
        3 => items.push(items[1].clone()),
        4 => {}
        _ => return None,
    }
    Some(items)
}

/// An SVG `<paint>`: `none`, a color, or `url()` with an optional
/// fallback color.
pub(crate) fn svg_paint(parts: &[&Value]) -> Option<SvgPaint> {
    match parts {
        [one] if keyword(one, "none") => Some(SvgPaint::None),
        [one] => match Color::parse(one) {
            Some(c) => Some(SvgPaint::Color(c)),
            None => url_function(one).map(|u| SvgPaint::Url(u, None)),
        },
        [url, fallback] => {
            let url = url_function(url)?;
            if keyword(fallback, "none") {
                return Some(SvgPaint::Url(url, None));
            }
            Some(SvgPaint::Url(url, Some(Color::parse(fallback)?)))
        }
        _ => None,
    }
}

/// The URL of a `url()` value.
fn url_function(value: &Value) -> Option<String> {
    match crate::background::image(value)? {
        crate::background::Image::Url(url) => Some(url),
        _ => None,
    }
}

/// `list-style` (CSS Lists 3 §3.4): a type, a position and an image in any
/// order. Images are accepted only as `none` (TD-219); a `none` that is
/// not the image's is the type's.
fn list_style(parts: &[&Value]) -> Option<Vec<PropertyValue>> {
    let (mut kind, mut position, mut nones) = (None, None, 0);
    for part in parts {
        let name = ident(part)?;
        if name.eq_ignore_ascii_case("none") {
            nones += 1;
        } else if let Some(p) = ListStylePosition::from_name(name) {
            if position.replace(p).is_some() {
                return None;
            }
        } else if kind.replace(ListStyleType::from_name(name)?).is_some() {
            return None;
        }
    }
    let kind = match (kind, nones) {
        (Some(kind), 0 | 1) => kind,
        (None, 0) => ListStyleType::Disc,
        (None, 1 | 2) => ListStyleType::None,
        _ => return None,
    };
    Some(vec![
        PropertyValue::ListStyleType(kind),
        PropertyValue::ListStylePosition(position.unwrap_or(ListStylePosition::Outside)),
    ])
}

pub(crate) fn shorthand(name: &str, parts: &[&Value]) -> Option<Vec<PropertyValue>> {
    shorthand_quirks(name, parts, false)
}

pub(crate) fn shorthand_quirks(
    name: &str,
    parts: &[&Value],
    quirks: bool,
) -> Option<Vec<PropertyValue>> {
    if let Some(values) = crate::logical::shorthand(name, parts) {
        return values;
    }
    let each = |f: &dyn Fn(&Value) -> Option<PropertyValue>| -> Option<Vec<PropertyValue>> {
        four(parts.iter().map(|v| f(v)).collect::<Option<Vec<_>>>()?)
    };
    match name {
        "margin" => {
            each(&|v| lp_or_auto_quirks(v, true, quirks).map(PropertyValue::LengthPercentageOrAuto))
        }
        "padding" => each(&|v| nonnegative_quirks(v, quirks).map(PropertyValue::LengthPercentage)),
        "border-width" => each(&|v| border_width_quirks(v, quirks).map(PropertyValue::BorderWidth)),
        "border-style" => {
            each(&|v| BorderStyle::from_name(ident(v)?).map(PropertyValue::BorderStyle))
        }
        "border-color" => each(&|v| color_quirks(v, quirks).map(PropertyValue::Color)),
        "inset" => {
            each(&|v| lp_or_auto_quirks(v, true, quirks).map(PropertyValue::LengthPercentageOrAuto))
        }
        "overflow" => {
            let values: Vec<Overflow> = parts
                .iter()
                .map(|v| Overflow::from_name(ident(v)?))
                .collect::<Option<_>>()?;
            let (x, y) = match values.as_slice() {
                [both] => (*both, *both),
                [x, y] => (*x, *y),
                _ => return None,
            };
            Some(vec![PropertyValue::Overflow(x), PropertyValue::Overflow(y)])
        }
        "text-decoration" => text_decoration(parts),
        "list-style" => list_style(parts),
        "columns" => columns(parts),
        // CSS Fragmentation 3 §3.4: legacy aliases; `always` is `page`.
        "page-break-before" | "page-break-after" => match parts {
            [one] => Some(vec![PropertyValue::BreakBetween(match ident(one)? {
                n if n.eq_ignore_ascii_case("always") => BreakBetween::Page,
                n if ["auto", "avoid", "left", "right"]
                    .iter()
                    .any(|k| n.eq_ignore_ascii_case(k)) =>
                {
                    BreakBetween::from_name(n)?
                }
                _ => return None,
            })]),
            _ => None,
        },
        "page-break-inside" => match parts {
            [one] => Some(vec![PropertyValue::BreakInside(match ident(one)? {
                n if n.eq_ignore_ascii_case("auto") => BreakInside::Auto,
                n if n.eq_ignore_ascii_case("avoid") => BreakInside::Avoid,
                _ => return None,
            })]),
            _ => None,
        },
        "border-radius" => {
            let (horizontal, vertical) = match parts
                .iter()
                .position(|v| v.token() == Some(&Token::Delim('/')))
            {
                Some(slash) => (&parts[..slash], &parts[slash + 1..]),
                None => (parts, parts),
            };
            let side = |values: &[&Value]| -> Option<Vec<LengthPercentage>> {
                four(
                    values
                        .iter()
                        .map(|v| nonnegative(v))
                        .collect::<Option<Vec<_>>>()?,
                )
            };
            let (horizontal, vertical) = (side(horizontal)?, side(vertical)?);
            Some(
                horizontal
                    .into_iter()
                    .zip(vertical)
                    .map(|(horizontal, vertical)| {
                        PropertyValue::BorderRadius(CornerRadius {
                            horizontal,
                            vertical,
                        })
                    })
                    .collect(),
            )
        }
        "outline" => {
            let (mut width, mut style, mut color) = (None, None, None);
            for v in parts {
                if width.is_none() {
                    if let Some(w) = border_width(v) {
                        width = Some(w);
                        continue;
                    }
                }
                if style.is_none() {
                    if let Some(s) = ident(v).and_then(OutlineStyle::from_name) {
                        style = Some(s);
                        continue;
                    }
                }
                if color.is_none() {
                    if let Some(c) = Color::parse(v) {
                        color = Some(c);
                        continue;
                    }
                }
                return None;
            }
            Some(vec![
                PropertyValue::BorderWidth(width.unwrap_or(BorderWidth::Medium)),
                PropertyValue::OutlineStyle(style.unwrap_or(OutlineStyle::None)),
                PropertyValue::Color(color.unwrap_or(Color::CurrentColor)),
            ])
        }
        "container" => {
            let (names, kind) = match parts
                .iter()
                .position(|v| v.token() == Some(&Token::Delim('/')))
            {
                Some(slash) => {
                    let [kind] = &parts[slash + 1..] else {
                        return None;
                    };
                    (&parts[..slash], ContainerType::from_name(ident(kind)?)?)
                }
                None => (parts, ContainerType::Normal),
            };
            Some(vec![
                PropertyValue::ContainerName(container_name(names)?),
                PropertyValue::ContainerType(kind),
            ])
        }
        "contain-intrinsic-size" => crate::contain::intrinsic_size(parts),
        "font" => font(parts),
        "flex" => flex(parts),
        "flex-flow" => flex_flow(parts),
        "gap" | "grid-gap" => {
            let (row, column) = match parts {
                [both] => (flex::gap(both)?, flex::gap(both)?),
                [row, column] => (flex::gap(row)?, flex::gap(column)?),
                _ => return None,
            };
            Some(vec![PropertyValue::Gap(row), PropertyValue::Gap(column)])
        }
        "background" => background::shorthand_quirks(parts, quirks),
        "mask" => background::mask_shorthand(parts),
        "grid-row" | "grid-column" => crate::grid::line_shorthand(parts),
        "grid-area" => crate::grid::area_shorthand(parts),
        "grid-template" => crate::grid::template_shorthand(parts),
        "grid" => crate::grid::grid_shorthand(parts),
        "place-content" => flex::place(parts, AlignProperty::AlignContent),
        "place-items" => flex::place(parts, AlignProperty::AlignItems),
        "place-self" => flex::place(parts, AlignProperty::AlignSelf),
        "transition" => crate::animation::transition_shorthand(parts),
        "animation" => crate::animation::animation_shorthand(parts),
        "animation-range" => crate::animation::range_shorthand(parts),
        "scroll-timeline" => crate::animation::timeline_shorthand(parts, false),
        "view-timeline" => crate::animation::timeline_shorthand(parts, true),
        "border" | "border-top" | "border-right" | "border-bottom" | "border-left" => {
            let [width, style, color] = border_side_quirks(parts, quirks)?;
            let sides = if name == "border" { 4 } else { 1 };
            let mut out = Vec::with_capacity(3 * sides);
            for value in [width, style, color] {
                out.extend(std::iter::repeat_n(value, sides));
            }
            Some(out)
        }
        _ => None,
    }
}

impl fmt::Display for LengthPercentageOrAuto {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Auto => f.write_str("auto"),
            Self::LengthPercentage(lp) => write!(f, "{lp}"),
        }
    }
}

impl fmt::Display for PropertyValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Display(d) => write!(f, "{d}"),
            Self::Color(c) => write!(f, "{c}"),
            Self::LengthPercentageOrAuto(v) => write!(f, "{v}"),
            Self::LengthPercentage(lp) => write!(f, "{lp}"),
            Self::MaxSize(MaxSize::None) => f.write_str("none"),
            Self::MaxSize(MaxSize::LengthPercentage(lp)) => write!(f, "{lp}"),
            Self::MaxSize(MaxSize::MinContent) => f.write_str("min-content"),
            Self::MaxSize(MaxSize::MaxContent) => f.write_str("max-content"),
            Self::MaxSize(MaxSize::FitContent(None)) => f.write_str("fit-content"),
            Self::MaxSize(MaxSize::FitContent(Some(lp))) => write!(f, "fit-content({lp})"),
            Self::Size(v) => write!(f, "{v}"),
            Self::FlexDirection(v) => write!(f, "{v}"),
            Self::FlexWrap(v) => write!(f, "{v}"),
            Self::FlexBasis(v) => write!(f, "{v}"),
            Self::Number(n) => write_number(f, *n),
            Self::Integer(n) => write!(f, "{n}"),
            Self::Alignment(v) => write!(f, "{v}"),
            Self::Gap(v) => write!(f, "{v}"),
            Self::Grid(v) => write!(f, "{v}"),
            Self::BorderWidth(BorderWidth::Thin) => f.write_str("thin"),
            Self::BorderWidth(BorderWidth::Medium) => f.write_str("medium"),
            Self::BorderWidth(BorderWidth::Thick) => f.write_str("thick"),
            Self::BorderWidth(BorderWidth::Length(l)) => write!(f, "{l}"),
            Self::BorderWidth(BorderWidth::Calc(c)) => write!(f, "{c}"),
            Self::BorderStyle(s) => write!(f, "{s}"),
            Self::BoxSizing(b) => write!(f, "{b}"),
            Self::FontSize(FontSize::Keyword(k)) => write!(f, "{k}"),
            Self::FontSize(FontSize::LengthPercentage(lp)) => write!(f, "{lp}"),
            Self::FontWeight(FontWeight::Normal) => f.write_str("normal"),
            Self::FontWeight(FontWeight::Bold) => f.write_str("bold"),
            Self::FontWeight(FontWeight::Bolder) => f.write_str("bolder"),
            Self::FontWeight(FontWeight::Lighter) => f.write_str("lighter"),
            Self::FontWeight(FontWeight::Number(n)) => write_number(f, *n),
            Self::FontStyle(s) => write!(f, "{s}"),
            Self::FontFamily(families) => {
                for (index, family) in families.iter().enumerate() {
                    if index > 0 {
                        f.write_str(", ")?;
                    }
                    match family {
                        FamilyName::Named(name) => serialize_string(f, name)?,
                        FamilyName::Generic(generic) => f.write_str(generic.name())?,
                    }
                }
                Ok(())
            }
            Self::LineHeight(LineHeight::Normal) => f.write_str("normal"),
            Self::LineHeight(LineHeight::Number(n)) => write_number(f, *n),
            Self::LineHeight(LineHeight::LengthPercentage(lp)) => write!(f, "{lp}"),
            Self::Position(p) => write!(f, "{p}"),
            Self::ZIndex(ZIndex::Auto) => f.write_str("auto"),
            Self::ZIndex(ZIndex::Integer(n)) => write!(f, "{n}"),
            Self::Float(v) => write!(f, "{v}"),
            Self::ContainerType(v) => write!(f, "{v}"),
            Self::Contain(v) => write!(f, "{v}"),
            Self::ContentVisibility(v) => write!(f, "{v}"),
            Self::FontVariationSettings(v) => crate::font_settings::write_variations(f, v),
            Self::FontFeatureSettings(v) => crate::font_settings::write_features(f, v),
            Self::FontOpticalSizing(v) => write!(f, "{v}"),
            Self::FontPalette(v) => write!(f, "{v}"),
            Self::ContainerName(names) => {
                if names.is_empty() {
                    return f.write_str("none");
                }
                for (i, name) in names.iter().enumerate() {
                    if i > 0 {
                        f.write_str(" ")?;
                    }
                    serialize_identifier(f, name)?;
                }
                Ok(())
            }
            Self::Clear(v) => write!(f, "{v}"),
            Self::Overflow(v) => write!(f, "{v}"),
            Self::Visibility(v) => write!(f, "{v}"),
            Self::BorderCollapse(v) => write!(f, "{v}"),
            Self::BorderSpacing(h, v) if h == v => write!(f, "{h}"),
            Self::BorderSpacing(h, v) => write!(f, "{h} {v}"),
            Self::TableLayout(v) => write!(f, "{v}"),
            Self::CaptionSide(v) => write!(f, "{v}"),
            Self::BreakBetween(v) => write!(f, "{v}"),
            Self::BreakInside(v) => write!(f, "{v}"),
            Self::EmptyCells(v) => write!(f, "{v}"),
            Self::ListStyleType(v) => write!(f, "{v}"),
            Self::SvgPaint(v) => write!(f, "{v}"),
            Self::FillRule(v) => write!(f, "{v}"),
            Self::StrokeLinecap(v) => write!(f, "{v}"),
            Self::StrokeLinejoin(v) => write!(f, "{v}"),
            Self::TextAnchor(v) => write!(f, "{v}"),
            Self::ListStylePosition(v) => write!(f, "{v}"),
            Self::WritingMode(v) => write!(f, "{v}"),
            Self::TextOrientation(v) => write!(f, "{v}"),
            Self::TextCombineUpright(v) => write!(f, "{v}"),
            Self::Opacity(n) => write_number(f, *n),
            Self::Easing(functions) => functions.fmt(f),
            Self::Animation(value) => value.fmt(f),
            Self::Anchor(value) => value.fmt(f),
            Self::Anchored(value) => value.fmt(f),
            Self::VerticalAlign(VerticalAlign::Keyword(k)) => write!(f, "{k}"),
            Self::VerticalAlign(VerticalAlign::LengthPercentage(lp)) => write!(f, "{lp}"),
            Self::TextAlign(v) => write!(f, "{v}"),
            Self::Direction(v) => write!(f, "{v}"),
            Self::TextTransform(t) => {
                let mut words: Vec<&str> = Vec::new();
                if let Some(case) = t.case {
                    words.push(case.name());
                }
                if t.full_width {
                    words.push("full-width");
                }
                if t.full_size_kana {
                    words.push("full-size-kana");
                }
                if words.is_empty() {
                    words.push("none");
                }
                f.write_str(&words.join(" "))
            }
            Self::Spacing(Spacing::Normal) => f.write_str("normal"),
            Self::Spacing(Spacing::LengthPercentage(lp)) => write!(f, "{lp}"),
            Self::UnicodeBidi(v) => write!(f, "{v}"),
            Self::LineBreak(v) => write!(f, "{v}"),
            Self::WordBreak(v) => write!(f, "{v}"),
            Self::OverflowWrap(v) => write!(f, "{v}"),
            Self::Hyphens(v) => write!(f, "{v}"),
            Self::WhiteSpace(v) => write!(f, "{v}"),
            Self::TextDecorationLine(line) => {
                let flags = [
                    (line.underline, "underline"),
                    (line.overline, "overline"),
                    (line.line_through, "line-through"),
                    (line.blink, "blink"),
                ];
                let words: Vec<&str> = flags
                    .iter()
                    .filter(|(on, _)| *on)
                    .map(|(_, w)| *w)
                    .collect();
                f.write_str(if words.is_empty() { "none" } else { "" })?;
                f.write_str(&words.join(" "))
            }
            Self::TextDecorationStyle(v) => write!(f, "{v}"),
            Self::OutlineStyle(v) => write!(f, "{v}"),
            Self::ClipPath(c) => write!(f, "{c}"),
            Self::Transform(t) => write!(f, "{t}"),
            Self::IndividualTransform(t) => write!(f, "{t}"),
            Self::TransformOrigin(p, z) if *z == LengthPercentage::ZERO => write!(f, "{p}"),
            Self::TransformOrigin(p, z) => write!(f, "{p} {z}"),
            Self::PerspectiveOrigin(p) => write!(f, "{p}"),
            Self::Perspective(None) => f.write_str("none"),
            Self::Perspective(Some(d)) => write!(f, "{d}"),
            Self::BackfaceVisibility(v) => write!(f, "{v}"),
            Self::TransformStyle(v) => write!(f, "{v}"),
            Self::BoxShadow(shadows) => {
                if shadows.is_empty() {
                    return f.write_str("none");
                }
                for (i, s) in shadows.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{s}")?;
                }
                Ok(())
            }
            Self::Filter(functions) => {
                if functions.is_empty() {
                    return f.write_str("none");
                }
                for (i, function) in functions.iter().enumerate() {
                    if i > 0 {
                        f.write_str(" ")?;
                    }
                    write!(f, "{function}")?;
                }
                Ok(())
            }
            Self::BlendMode(v) => write!(f, "{v}"),
            Self::Isolation(v) => write!(f, "{v}"),
            Self::BorderRadius(r) if r.horizontal == r.vertical => write!(f, "{}", r.horizontal),
            Self::BorderRadius(r) => write!(f, "{} {}", r.horizontal, r.vertical),
            Self::FontVariantCaps(v) => write!(f, "{v}"),
            Self::FontStretch(FontStretch::Keyword(k)) => write!(f, "{k}"),
            Self::FontStretch(FontStretch::Percentage(p)) => {
                write_number(f, *p)?;
                f.write_str("%")
            }
            Self::BackgroundImage(v) => write_list(f, v),
            Self::BackgroundPosition(v) => write_list(f, v),
            Self::BackgroundSize(v) => write_list(f, v),
            Self::BackgroundRepeat(v) => write_list(f, v),
            Self::BackgroundAttachment(v) => write_list(f, v),
            Self::BackgroundBox(v) => write_list(f, v),
            Self::Image(img) => write!(f, "{img}"),
            Self::TextShadow(shadows) => {
                if shadows.is_empty() {
                    return f.write_str("none");
                }
                for (i, s) in shadows.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{s}")?;
                }
                Ok(())
            }
            Self::MaskImage(v) => write_list(f, v),
            Self::MaskMode(v) => write_list(f, v),
            Self::ObjectFit(v) => write!(f, "{v}"),
            Self::ObjectPosition(v) => write!(f, "{v}"),
            Self::ImageRendering(v) => write!(f, "{v}"),
        }
    }
}

impl fmt::Display for DeclaredValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CssWide(keyword) => f.write_str(keyword.name()),
            Self::Value(value) => write!(f, "{value}"),
            Self::Unparsed(value) => write!(f, "{value}"),
            Self::Custom(value) => write!(f, "{value}"),
        }
    }
}

impl fmt::Display for PropertyDeclaration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.property, self.value)?;
        if self.important {
            f.write_str(" !important")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod mask_shorthand_tests {
    use super::*;
    use crate::{CssParser, Image, MaskMode};

    #[test]
    fn mask_and_webkit_mask_shorthands_expand_to_mask_longhands() {
        let parser = CssParser::default();
        let sheet = parser
            .stylesheet(
                r#".a { mask: url("icon.svg") no-repeat; }
                   .b { -webkit-mask: url("a.svg") alpha center / contain no-repeat; }"#,
            )
            .expect("stylesheet")
            .value;
        assert_eq!(sheet.rules.len(), 2);

        let decls = |idx: usize| -> Vec<PropertyDeclaration> {
            let crate::Rule::Qualified(q) = &sheet.rules[idx] else {
                panic!("expected qualified rule");
            };
            let parsed = crate::parse_block_contents(&q.block, 32).value;
            let mut out = Vec::new();
            for item in parsed {
                if let crate::BlockItem::Declaration(d) = item {
                    out.extend(parse_declaration(&d).expect("mask decl"));
                }
            }
            out
        };

        let a = decls(0);
        assert_eq!(a.len(), 2);
        assert_eq!(a[0].property, PropertyId::MaskImage);
        assert_eq!(
            a[0].value,
            DeclaredValue::Value(PropertyValue::MaskImage(vec![Image::Url(
                "icon.svg".to_owned()
            )]))
        );
        assert_eq!(
            a[1].value,
            DeclaredValue::Value(PropertyValue::MaskMode(vec![MaskMode::MatchSource]))
        );

        let b = decls(1);
        assert_eq!(b.len(), 2);
        assert_eq!(b[0].property, PropertyId::MaskImage);
        assert_eq!(
            b[0].value,
            DeclaredValue::Value(PropertyValue::MaskImage(vec![Image::Url(
                "a.svg".to_owned()
            )]))
        );
        assert_eq!(
            b[1].value,
            DeclaredValue::Value(PropertyValue::MaskMode(vec![MaskMode::Alpha]))
        );
    }
}
