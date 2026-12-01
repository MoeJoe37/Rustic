//! Extra CSS Text 3/4, CSS Fonts 4, and CSS Content 3 properties cascaded
//! alongside the core [`PropertyId`](rustic_css::PropertyId) table.
//!
//! Keeping these properties in a compact optional extension struct on
//! [`SpecifiedStyle`](crate::SpecifiedStyle) and
//! [`ComputedStyle`](crate::ComputedStyle) preserves `PropertyId::ALL`'s
//! fixed layout while giving full cascade, inheritance, specificity,
//! `!important`, and CSS-wide keyword semantics.

use std::sync::Arc;

use rustic_css::{
    ComponentValue, CssWideKeyword, Declaration, DeclaredValue, Direction, FontVariantCaps, Length,
    LengthUnit, PropertyDeclaration, PropertyId, PropertyName, PropertyValue, TextAlign, Token,
    Value, WhiteSpace,
};

/// One item in a `content` property value (CSS Content 3 §2).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ContentItem {
    /// A literal string (`"..."`).
    String(Arc<str>),
    /// An `attr(<name>)` reference, resolved against the originating element.
    Attr(Arc<str>),
}

/// The `content` property value (CSS Content 3 §2).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum ContentValue {
    /// `normal` (does not generate `::before`/`::after` boxes).
    #[default]
    Normal,
    /// `none` (suppresses box generation).
    None,
    /// One or more content items; even an empty list (`content: ""`) generates
    /// a pseudo-element box.
    Items(Vec<ContentItem>),
}

impl ContentValue {
    /// Whether this `content` value generates a `::before` or `::after` box.
    pub fn generates_pseudo(&self) -> bool {
        matches!(self, Self::Items(_))
    }

    /// Resolve `attr()` items against `attr_lookup` into a flat UTF-8 string.
    pub fn resolve_text(
        &self,
        mut attr_lookup: impl FnMut(&str) -> Option<String>,
    ) -> Option<String> {
        let Self::Items(items) = self else {
            return None;
        };
        let mut out = String::new();
        for item in items {
            match item {
                ContentItem::String(s) => out.push_str(s),
                ContentItem::Attr(name) => {
                    if let Some(val) = attr_lookup(name) {
                        out.push_str(&val);
                    }
                }
            }
        }
        Some(out)
    }
}

/// The `tab-size` property value (CSS Text 3 §4.2).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TabSize {
    /// A non-negative multiple of the block container's space advance width.
    Number(f64),
    /// A non-negative CSS length (resolved to pixels in `ComputedStyle`).
    Length(Length),
}

impl Default for TabSize {
    fn default() -> Self {
        Self::Number(8.0)
    }
}

/// The `text-align-last` property value (CSS Text 3 §7.2).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TextAlignLast {
    /// Follow `text-align` (or `start` when `text-align: justify`).
    #[default]
    Auto,
    /// `start`.
    Start,
    /// `end`.
    End,
    /// `left`.
    Left,
    /// `right`.
    Right,
    /// `center`.
    Center,
    /// `justify`.
    Justify,
    /// `match-parent`.
    MatchParent,
}

/// The `text-justify` property value (CSS Text 3 §7.3).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TextJustify {
    /// `auto`.
    #[default]
    Auto,
    /// `none`.
    None,
    /// `inter-word`.
    InterWord,
    /// `inter-character` (and legacy `distribute`).
    InterCharacter,
}

/// The `hanging` and `each-line` modifiers of `text-indent` (CSS Text 3 §9.1).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TextIndentFlags {
    /// `hanging`: invert which lines are indented.
    pub hanging: bool,
    /// `each-line`: also apply after forced line breaks.
    pub each_line: bool,
}

/// The `text-wrap-style` property (CSS Text 4 §5.5).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TextWrapStyle {
    /// `auto`.
    #[default]
    Auto,
    /// `balance`.
    Balance,
    /// `stable`.
    Stable,
    /// `pretty`.
    Pretty,
}

/// The `white-space-collapse` property (CSS Text 4 §3.1).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WhiteSpaceCollapse {
    /// `collapse`.
    Collapse,
    /// `preserve`.
    Preserve,
    /// `preserve-breaks`.
    PreserveBreaks,
    /// `preserve-spaces`.
    PreserveSpaces,
    /// `break-spaces`.
    BreakSpaces,
}

/// The `text-wrap-mode` property (CSS Text 4 §5.4).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TextWrapMode {
    /// `wrap`.
    Wrap,
    /// `nowrap`.
    Nowrap,
}

/// The `hyphenate-character` property (CSS Text 4 §5.4.1).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum HyphenateCharacter {
    /// `auto`.
    #[default]
    Auto,
    /// An explicit hyphenation string.
    String(Arc<str>),
}

/// The `font-kerning` property (CSS Fonts 4 §6.3).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FontKerning {
    /// `auto`.
    #[default]
    Auto,
    /// `normal` (`kern=1`).
    Normal,
    /// `none` (`kern=0`).
    None,
}

/// The `font-variant-ligatures` property (CSS Fonts 4 §6.4).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FontVariantLigatures {
    /// Explicit `none` (disables all ligature/contextual features).
    pub none: bool,
    /// `common-ligatures` / `no-common-ligatures`.
    pub common: Option<bool>,
    /// `discretionary-ligatures` / `no-discretionary-ligatures`.
    pub discretionary: Option<bool>,
    /// `historical-ligatures` / `no-historical-ligatures`.
    pub historical: Option<bool>,
    /// `contextual` / `no-contextual`.
    pub contextual: Option<bool>,
}

/// The `font-variant-numeric` property (CSS Fonts 4 §6.7).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FontVariantNumeric {
    /// `lining-nums` (`true`) or `oldstyle-nums` (`false`).
    pub lining: Option<bool>,
    /// `proportional-nums` (`true`) or `tabular-nums` (`false`).
    pub proportional: Option<bool>,
    /// `diagonal-fractions` (`true`) or `stacked-fractions` (`false`).
    pub diagonal_fractions: Option<bool>,
    /// `ordinal`.
    pub ordinal: bool,
    /// `slashed-zero`.
    pub slashed_zero: bool,
}

/// East Asian variant set for `font-variant-east-asian` (CSS Fonts 4 §6.8).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EastAsianVariant {
    /// `jis78` (`jp78`).
    Jis78,
    /// `jis83` (`jp83`).
    Jis83,
    /// `jis90` (`jp90`).
    Jis90,
    /// `jis04` (`jp04`).
    Jis04,
    /// `simplified` (`smpl`).
    Simplified,
    /// `traditional` (`trad`).
    Traditional,
}

/// The `font-variant-east-asian` property (CSS Fonts 4 §6.8).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FontVariantEastAsian {
    /// Variant glyph set.
    pub variant: Option<EastAsianVariant>,
    /// `full-width` (`true`) or `proportional-width` (`false`).
    pub full_width: Option<bool>,
    /// `ruby`.
    pub ruby: bool,
}

/// The `font-variant-position` property (CSS Fonts 4 §6.5).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FontVariantPosition {
    /// `normal`.
    #[default]
    Normal,
    /// `sub` (`subs=1`).
    Sub,
    /// `super` (`sups=1`).
    Super,
}

/// The `font-synthesis-*` properties (CSS Fonts 4 §2.8).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FontSynthesis {
    /// `font-synthesis-weight: auto`.
    pub weight: bool,
    /// `font-synthesis-style: auto`.
    pub style: bool,
    /// `font-synthesis-small-caps: auto`.
    pub small_caps: bool,
    /// `font-synthesis-position: auto`.
    pub position: bool,
}

impl Default for FontSynthesis {
    fn default() -> Self {
        Self {
            weight: true,
            style: true,
            small_caps: true,
            position: true,
        }
    }
}

/// Which font metric `font-size-adjust` normalizes (CSS Fonts 4 §3.6).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SizeAdjustMetric {
    /// `ex-height` (default).
    #[default]
    ExHeight,
    /// `cap-height`.
    CapHeight,
    /// `ch-width`.
    ChWidth,
    /// `ic-width`.
    IcWidth,
    /// `ic-height`.
    IcHeight,
}

/// The `font-size-adjust` property (CSS Fonts 4 §3.6).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum FontSizeAdjust {
    /// `none`.
    #[default]
    None,
    /// Explicit aspect ratio for `metric`.
    Number {
        /// Which metric to match.
        metric: SizeAdjustMetric,
        /// Desired aspect value.
        value: f64,
    },
    /// `from-font`: use the first available font's metric ratio.
    FromFont(SizeAdjustMetric),
}

/// Identifier for one extra text/font/content property.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum ExtraPropertyId {
    Content,
    TabSize,
    TextAlignLast,
    TextJustify,
    TextIndentFlags,
    TextWrapStyle,
    WhiteSpaceCollapse,
    TextWrapMode,
    HyphenateCharacter,
    FontKerning,
    FontVariantLigatures,
    FontVariantNumeric,
    FontVariantEastAsian,
    FontVariantPosition,
    FontSynthesisWeight,
    FontSynthesisStyle,
    FontSynthesisSmallCaps,
    FontSynthesisPosition,
    FontSizeAdjust,
    FontObliqueAngle,
    FontLanguageOverride,
}

impl ExtraPropertyId {
    pub(crate) const ALL: &'static [Self] = &[
        Self::Content,
        Self::TabSize,
        Self::TextAlignLast,
        Self::TextJustify,
        Self::TextIndentFlags,
        Self::TextWrapStyle,
        Self::WhiteSpaceCollapse,
        Self::TextWrapMode,
        Self::HyphenateCharacter,
        Self::FontKerning,
        Self::FontVariantLigatures,
        Self::FontVariantNumeric,
        Self::FontVariantEastAsian,
        Self::FontVariantPosition,
        Self::FontSynthesisWeight,
        Self::FontSynthesisStyle,
        Self::FontSynthesisSmallCaps,
        Self::FontSynthesisPosition,
        Self::FontSizeAdjust,
        Self::FontObliqueAngle,
        Self::FontLanguageOverride,
    ];

    pub(crate) const fn inherited(self) -> bool {
        !matches!(self, Self::Content)
    }
}

/// Typed declared value for one extra property.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ExtraValue {
    Content(ContentValue),
    TabSize(TabSize),
    TextAlignLast(TextAlignLast),
    TextJustify(TextJustify),
    TextIndentFlags(TextIndentFlags),
    TextWrapStyle(TextWrapStyle),
    WhiteSpaceCollapse(Option<WhiteSpaceCollapse>),
    TextWrapMode(Option<TextWrapMode>),
    HyphenateCharacter(HyphenateCharacter),
    FontKerning(FontKerning),
    FontVariantLigatures(FontVariantLigatures),
    FontVariantNumeric(FontVariantNumeric),
    FontVariantEastAsian(FontVariantEastAsian),
    FontVariantPosition(FontVariantPosition),
    FontSynthesisBool(bool),
    FontSizeAdjust(FontSizeAdjust),
    FontObliqueAngle(Option<f64>),
    FontLanguageOverride(Option<[u8; 4]>),
    CssWide(CssWideKeyword),
}

/// One cascaded extra declaration.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ExtraDeclaration {
    pub(crate) property: ExtraPropertyId,
    pub(crate) value: ExtraValue,
    pub(crate) important: bool,
}

/// All extra text/font/content properties on one specified or computed style.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TextExtras {
    /// `content`.
    pub content: ContentValue,
    /// `tab-size`.
    pub tab_size: TabSize,
    /// `text-align-last`.
    pub text_align_last: TextAlignLast,
    /// `text-justify`.
    pub text_justify: TextJustify,
    /// `text-indent` `hanging` / `each-line` keywords.
    pub text_indent_flags: TextIndentFlags,
    /// `text-wrap-style`.
    pub text_wrap_style: TextWrapStyle,
    /// Explicit `white-space-collapse` override (if set separately from `white-space`).
    pub white_space_collapse: Option<WhiteSpaceCollapse>,
    /// Explicit `text-wrap-mode` override (if set separately from `white-space`).
    pub text_wrap_mode: Option<TextWrapMode>,
    /// `hyphenate-character`.
    pub hyphenate_character: HyphenateCharacter,
    /// `font-kerning`.
    pub font_kerning: FontKerning,
    /// `font-variant-ligatures`.
    pub font_variant_ligatures: FontVariantLigatures,
    /// `font-variant-numeric`.
    pub font_variant_numeric: FontVariantNumeric,
    /// `font-variant-east-asian`.
    pub font_variant_east_asian: FontVariantEastAsian,
    /// `font-variant-position`.
    pub font_variant_position: FontVariantPosition,
    /// `font-synthesis-*`.
    pub font_synthesis: FontSynthesis,
    /// `font-size-adjust`.
    pub font_size_adjust: FontSizeAdjust,
    /// Explicit `font-style: oblique <angle>` in degrees, if given.
    pub font_oblique_angle: Option<f64>,
    /// `font-language-override` 4-byte OpenType language system tag.
    pub font_language_override: Option<[u8; 4]>,
}

impl TextExtras {
    /// Whether all fields hold their initial values.
    pub(crate) fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Inherit all inherited extra fields from `parent`, resetting non-inherited
    /// fields (`content`) to initial.
    pub(crate) fn inherit_from(parent: &Self) -> Self {
        Self {
            content: ContentValue::Normal,
            ..parent.clone()
        }
    }

    /// Effective `(white-space-collapse, text-wrap-mode)` combining the
    /// `white-space` property with any explicit `white-space-collapse` or
    /// `text-wrap-mode` override (CSS Text 4 §3).
    pub fn effective_white_space(&self, ws: WhiteSpace) -> (WhiteSpaceCollapse, TextWrapMode) {
        let (base_collapse, base_wrap) = match ws {
            WhiteSpace::Normal => (WhiteSpaceCollapse::Collapse, TextWrapMode::Wrap),
            WhiteSpace::Nowrap => (WhiteSpaceCollapse::Collapse, TextWrapMode::Nowrap),
            WhiteSpace::Pre => (WhiteSpaceCollapse::Preserve, TextWrapMode::Nowrap),
            WhiteSpace::PreWrap => (WhiteSpaceCollapse::Preserve, TextWrapMode::Wrap),
            WhiteSpace::BreakSpaces => (WhiteSpaceCollapse::BreakSpaces, TextWrapMode::Wrap),
            WhiteSpace::PreLine => (WhiteSpaceCollapse::PreserveBreaks, TextWrapMode::Wrap),
        };
        (
            self.white_space_collapse.unwrap_or(base_collapse),
            self.text_wrap_mode.unwrap_or(base_wrap),
        )
    }

    pub(crate) fn set_value(&mut self, property: ExtraPropertyId, value: &ExtraValue) {
        match (property, value) {
            (ExtraPropertyId::Content, ExtraValue::Content(v)) => self.content = v.clone(),
            (ExtraPropertyId::TabSize, ExtraValue::TabSize(v)) => self.tab_size = *v,
            (ExtraPropertyId::TextAlignLast, ExtraValue::TextAlignLast(v)) => {
                self.text_align_last = *v;
            }
            (ExtraPropertyId::TextJustify, ExtraValue::TextJustify(v)) => self.text_justify = *v,
            (ExtraPropertyId::TextIndentFlags, ExtraValue::TextIndentFlags(v)) => {
                self.text_indent_flags = *v;
            }
            (ExtraPropertyId::TextWrapStyle, ExtraValue::TextWrapStyle(v)) => {
                self.text_wrap_style = *v;
            }
            (ExtraPropertyId::WhiteSpaceCollapse, ExtraValue::WhiteSpaceCollapse(v)) => {
                self.white_space_collapse = *v;
            }
            (ExtraPropertyId::TextWrapMode, ExtraValue::TextWrapMode(v)) => {
                self.text_wrap_mode = *v;
            }
            (ExtraPropertyId::HyphenateCharacter, ExtraValue::HyphenateCharacter(v)) => {
                self.hyphenate_character = v.clone();
            }
            (ExtraPropertyId::FontKerning, ExtraValue::FontKerning(v)) => self.font_kerning = *v,
            (ExtraPropertyId::FontVariantLigatures, ExtraValue::FontVariantLigatures(v)) => {
                self.font_variant_ligatures = *v;
            }
            (ExtraPropertyId::FontVariantNumeric, ExtraValue::FontVariantNumeric(v)) => {
                self.font_variant_numeric = *v;
            }
            (ExtraPropertyId::FontVariantEastAsian, ExtraValue::FontVariantEastAsian(v)) => {
                self.font_variant_east_asian = *v;
            }
            (ExtraPropertyId::FontVariantPosition, ExtraValue::FontVariantPosition(v)) => {
                self.font_variant_position = *v;
            }
            (ExtraPropertyId::FontSynthesisWeight, ExtraValue::FontSynthesisBool(v)) => {
                self.font_synthesis.weight = *v;
            }
            (ExtraPropertyId::FontSynthesisStyle, ExtraValue::FontSynthesisBool(v)) => {
                self.font_synthesis.style = *v;
            }
            (ExtraPropertyId::FontSynthesisSmallCaps, ExtraValue::FontSynthesisBool(v)) => {
                self.font_synthesis.small_caps = *v;
            }
            (ExtraPropertyId::FontSynthesisPosition, ExtraValue::FontSynthesisBool(v)) => {
                self.font_synthesis.position = *v;
            }
            (ExtraPropertyId::FontSizeAdjust, ExtraValue::FontSizeAdjust(v)) => {
                self.font_size_adjust = *v;
            }
            (ExtraPropertyId::FontObliqueAngle, ExtraValue::FontObliqueAngle(v)) => {
                self.font_oblique_angle = *v;
            }
            (ExtraPropertyId::FontLanguageOverride, ExtraValue::FontLanguageOverride(v)) => {
                self.font_language_override = *v;
            }
            _ => {}
        }
    }

    pub(crate) fn copy_field(&mut self, property: ExtraPropertyId, from: &Self) {
        match property {
            ExtraPropertyId::Content => self.content = from.content.clone(),
            ExtraPropertyId::TabSize => self.tab_size = from.tab_size,
            ExtraPropertyId::TextAlignLast => self.text_align_last = from.text_align_last,
            ExtraPropertyId::TextJustify => self.text_justify = from.text_justify,
            ExtraPropertyId::TextIndentFlags => self.text_indent_flags = from.text_indent_flags,
            ExtraPropertyId::TextWrapStyle => self.text_wrap_style = from.text_wrap_style,
            ExtraPropertyId::WhiteSpaceCollapse => {
                self.white_space_collapse = from.white_space_collapse;
            }
            ExtraPropertyId::TextWrapMode => self.text_wrap_mode = from.text_wrap_mode,
            ExtraPropertyId::HyphenateCharacter => {
                self.hyphenate_character = from.hyphenate_character.clone();
            }
            ExtraPropertyId::FontKerning => self.font_kerning = from.font_kerning,
            ExtraPropertyId::FontVariantLigatures => {
                self.font_variant_ligatures = from.font_variant_ligatures;
            }
            ExtraPropertyId::FontVariantNumeric => {
                self.font_variant_numeric = from.font_variant_numeric;
            }
            ExtraPropertyId::FontVariantEastAsian => {
                self.font_variant_east_asian = from.font_variant_east_asian;
            }
            ExtraPropertyId::FontVariantPosition => {
                self.font_variant_position = from.font_variant_position;
            }
            ExtraPropertyId::FontSynthesisWeight => {
                self.font_synthesis.weight = from.font_synthesis.weight;
            }
            ExtraPropertyId::FontSynthesisStyle => {
                self.font_synthesis.style = from.font_synthesis.style;
            }
            ExtraPropertyId::FontSynthesisSmallCaps => {
                self.font_synthesis.small_caps = from.font_synthesis.small_caps;
            }
            ExtraPropertyId::FontSynthesisPosition => {
                self.font_synthesis.position = from.font_synthesis.position;
            }
            ExtraPropertyId::FontSizeAdjust => self.font_size_adjust = from.font_size_adjust,
            ExtraPropertyId::FontObliqueAngle => self.font_oblique_angle = from.font_oblique_angle,
            ExtraPropertyId::FontLanguageOverride => {
                self.font_language_override = from.font_language_override;
            }
        }
    }

    pub(crate) fn reset_field(&mut self, property: ExtraPropertyId) {
        let initial = Self::default();
        self.copy_field(property, &initial);
    }
}

/// Resolve `TextAlignLast::MatchParent` against `parent`'s direction and
/// `text-align-last` (CSS Text 3 §7.2).
pub(crate) fn resolve_text_align_last(
    value: TextAlignLast,
    parent_align_last: TextAlignLast,
    parent_align: TextAlign,
    parent_direction: Direction,
) -> TextAlignLast {
    if value != TextAlignLast::MatchParent {
        return value;
    }
    let inherited = match parent_align_last {
        TextAlignLast::Auto => match parent_align {
            TextAlign::Start | TextAlign::Justify | TextAlign::MatchParent => TextAlignLast::Start,
            TextAlign::End => TextAlignLast::End,
            TextAlign::Left => TextAlignLast::Left,
            TextAlign::Right => TextAlignLast::Right,
            TextAlign::Center => TextAlignLast::Center,
            TextAlign::JustifyAll => TextAlignLast::Justify,
        },
        other => other,
    };
    match (inherited, parent_direction) {
        (TextAlignLast::Start, Direction::Ltr) | (TextAlignLast::End, Direction::Rtl) => {
            TextAlignLast::Left
        }
        (TextAlignLast::Start, Direction::Rtl) | (TextAlignLast::End, Direction::Ltr) => {
            TextAlignLast::Right
        }
        (other, _) => other,
    }
}

/// Outcome of inspecting one CSS declaration for extra text/font/content properties.
pub(crate) enum ExtraParse {
    /// Not an extra property; let normal `rustic_css::parse_declaration` handle it.
    NotExtra,
    /// Valid extra declaration(s), optionally accompanied by core longhands
    /// (for dual properties like `text-indent`, `font-style`, `font-variant`,
    /// `white-space`, `font`).
    Parsed {
        core: Vec<PropertyDeclaration>,
        extras: Vec<ExtraDeclaration>,
    },
    /// Recognized extra property name, but invalid value (drop without emitting
    /// `UnknownProperty`).
    InvalidValue,
}

fn significant(values: &[Value]) -> Vec<&Value> {
    values
        .iter()
        .filter(|v| !matches!(v.token(), Some(Token::Whitespace)))
        .collect()
}

fn ident(v: &Value) -> Option<&str> {
    match v.token()? {
        Token::Ident(s) => Some(s.as_str()),
        _ => None,
    }
}

fn css_wide(parts: &[&Value]) -> Option<CssWideKeyword> {
    if parts.len() != 1 {
        return None;
    }
    let name = ident(parts[0])?;
    if name.eq_ignore_ascii_case("initial") {
        Some(CssWideKeyword::Initial)
    } else if name.eq_ignore_ascii_case("inherit") {
        Some(CssWideKeyword::Inherit)
    } else if name.eq_ignore_ascii_case("unset") {
        Some(CssWideKeyword::Unset)
    } else if name.eq_ignore_ascii_case("revert") {
        Some(CssWideKeyword::Revert)
    } else if name.eq_ignore_ascii_case("revert-layer") {
        Some(CssWideKeyword::RevertLayer)
    } else {
        None
    }
}

fn parse_angle_deg(v: &Value) -> Option<f64> {
    match v.token()? {
        Token::Dimension(n, unit) if n.value.is_finite() => {
            let deg = if unit.eq_ignore_ascii_case("deg") {
                n.value
            } else if unit.eq_ignore_ascii_case("rad") {
                n.value.to_degrees()
            } else if unit.eq_ignore_ascii_case("grad") {
                n.value * 0.9
            } else if unit.eq_ignore_ascii_case("turn") {
                n.value * 360.0
            } else {
                return None;
            };
            (-90.0..=90.0).contains(&deg).then_some(deg)
        }
        _ => None,
    }
}

fn parse_non_negative_length(v: &Value) -> Option<Length> {
    match v.token()? {
        Token::Number(n) if n.value == 0.0 => Some(Length::px(0.0)),
        Token::Dimension(n, unit) if n.value.is_finite() && n.value >= 0.0 => {
            let unit = LengthUnit::from_name(unit)?;
            Some(Length {
                value: n.value,
                unit,
            })
        }
        _ => None,
    }
}

fn parse_content(parts: &[&Value]) -> Option<ContentValue> {
    if parts.is_empty() {
        return None;
    }
    if parts.len() == 1 {
        if let Some(name) = ident(parts[0]) {
            if name.eq_ignore_ascii_case("normal") {
                return Some(ContentValue::Normal);
            }
            if name.eq_ignore_ascii_case("none") {
                return Some(ContentValue::None);
            }
        }
    }
    // CSS Content 3 allows `/ <alt-text>` after the main content list.
    let main = match parts
        .iter()
        .position(|v| v.token() == Some(&Token::Delim('/')))
    {
        Some(slash) => &parts[..slash],
        None => parts,
    };
    if main.is_empty() {
        return None;
    }
    let mut items = Vec::with_capacity(main.len());
    for part in main {
        match &part.value {
            ComponentValue::Token(Token::String(s)) => {
                items.push(ContentItem::String(Arc::from(s.as_str())));
            }
            ComponentValue::Token(Token::Ident(name))
                if name.eq_ignore_ascii_case("open-quote") =>
            {
                items.push(ContentItem::String(Arc::from("\u{201C}")));
            }
            ComponentValue::Token(Token::Ident(name))
                if name.eq_ignore_ascii_case("close-quote") =>
            {
                items.push(ContentItem::String(Arc::from("\u{201D}")));
            }
            ComponentValue::Token(Token::Ident(name))
                if name.eq_ignore_ascii_case("no-open-quote")
                    || name.eq_ignore_ascii_case("no-close-quote") => {}
            ComponentValue::Function { name, arguments } if name.eq_ignore_ascii_case("attr") => {
                let args = significant(arguments);
                if args.len() != 1 {
                    return None;
                }
                let attr_name = ident(args[0])?;
                items.push(ContentItem::Attr(Arc::from(attr_name)));
            }
            _ => return None,
        }
    }
    Some(ContentValue::Items(items))
}

fn parse_tab_size(parts: &[&Value]) -> Option<TabSize> {
    if parts.len() != 1 {
        return None;
    }
    match parts[0].token()? {
        Token::Number(n) if n.value.is_finite() && n.value >= 0.0 => Some(TabSize::Number(n.value)),
        _ => parse_non_negative_length(parts[0]).map(TabSize::Length),
    }
}

fn parse_text_align_last(parts: &[&Value]) -> Option<TextAlignLast> {
    if parts.len() != 1 {
        return None;
    }
    let name = ident(parts[0])?;
    if name.eq_ignore_ascii_case("auto") {
        Some(TextAlignLast::Auto)
    } else if name.eq_ignore_ascii_case("start") {
        Some(TextAlignLast::Start)
    } else if name.eq_ignore_ascii_case("end") {
        Some(TextAlignLast::End)
    } else if name.eq_ignore_ascii_case("left") {
        Some(TextAlignLast::Left)
    } else if name.eq_ignore_ascii_case("right") {
        Some(TextAlignLast::Right)
    } else if name.eq_ignore_ascii_case("center") {
        Some(TextAlignLast::Center)
    } else if name.eq_ignore_ascii_case("justify") {
        Some(TextAlignLast::Justify)
    } else if name.eq_ignore_ascii_case("match-parent") {
        Some(TextAlignLast::MatchParent)
    } else {
        None
    }
}

fn parse_text_justify(parts: &[&Value]) -> Option<TextJustify> {
    if parts.len() != 1 {
        return None;
    }
    let name = ident(parts[0])?;
    if name.eq_ignore_ascii_case("auto") {
        Some(TextJustify::Auto)
    } else if name.eq_ignore_ascii_case("none") {
        Some(TextJustify::None)
    } else if name.eq_ignore_ascii_case("inter-word") {
        Some(TextJustify::InterWord)
    } else if name.eq_ignore_ascii_case("inter-character")
        || name.eq_ignore_ascii_case("distribute")
    {
        Some(TextJustify::InterCharacter)
    } else {
        None
    }
}

fn parse_white_space_collapse(parts: &[&Value]) -> Option<WhiteSpaceCollapse> {
    if parts.len() != 1 {
        return None;
    }
    let name = ident(parts[0])?;
    if name.eq_ignore_ascii_case("collapse") {
        Some(WhiteSpaceCollapse::Collapse)
    } else if name.eq_ignore_ascii_case("preserve") {
        Some(WhiteSpaceCollapse::Preserve)
    } else if name.eq_ignore_ascii_case("preserve-breaks") {
        Some(WhiteSpaceCollapse::PreserveBreaks)
    } else if name.eq_ignore_ascii_case("preserve-spaces") {
        Some(WhiteSpaceCollapse::PreserveSpaces)
    } else if name.eq_ignore_ascii_case("break-spaces") {
        Some(WhiteSpaceCollapse::BreakSpaces)
    } else {
        None
    }
}

fn parse_text_wrap_mode(parts: &[&Value]) -> Option<TextWrapMode> {
    if parts.len() != 1 {
        return None;
    }
    let name = ident(parts[0])?;
    if name.eq_ignore_ascii_case("wrap") {
        Some(TextWrapMode::Wrap)
    } else if name.eq_ignore_ascii_case("nowrap") {
        Some(TextWrapMode::Nowrap)
    } else {
        None
    }
}

fn parse_text_wrap_style(parts: &[&Value]) -> Option<TextWrapStyle> {
    if parts.len() != 1 {
        return None;
    }
    let name = ident(parts[0])?;
    if name.eq_ignore_ascii_case("auto") {
        Some(TextWrapStyle::Auto)
    } else if name.eq_ignore_ascii_case("balance") {
        Some(TextWrapStyle::Balance)
    } else if name.eq_ignore_ascii_case("stable") {
        Some(TextWrapStyle::Stable)
    } else if name.eq_ignore_ascii_case("pretty") {
        Some(TextWrapStyle::Pretty)
    } else {
        None
    }
}

fn parse_hyphenate_character(parts: &[&Value]) -> Option<HyphenateCharacter> {
    if parts.len() != 1 {
        return None;
    }
    match parts[0].token()? {
        Token::Ident(k) if k.eq_ignore_ascii_case("auto") => Some(HyphenateCharacter::Auto),
        Token::String(s) => Some(HyphenateCharacter::String(Arc::from(s.as_str()))),
        _ => None,
    }
}

fn parse_font_kerning(parts: &[&Value]) -> Option<FontKerning> {
    if parts.len() != 1 {
        return None;
    }
    let name = ident(parts[0])?;
    if name.eq_ignore_ascii_case("auto") {
        Some(FontKerning::Auto)
    } else if name.eq_ignore_ascii_case("normal") {
        Some(FontKerning::Normal)
    } else if name.eq_ignore_ascii_case("none") {
        Some(FontKerning::None)
    } else {
        None
    }
}

fn parse_font_variant_ligatures(parts: &[&Value]) -> Option<FontVariantLigatures> {
    if parts.is_empty() {
        return None;
    }
    if parts.len() == 1 {
        let name = ident(parts[0])?;
        if name.eq_ignore_ascii_case("normal") {
            return Some(FontVariantLigatures::default());
        }
        if name.eq_ignore_ascii_case("none") {
            return Some(FontVariantLigatures {
                none: true,
                ..FontVariantLigatures::default()
            });
        }
    }
    let mut out = FontVariantLigatures::default();
    for part in parts {
        let name = ident(part)?.to_ascii_lowercase();
        let slot = match name.as_str() {
            "common-ligatures" => (&mut out.common, true),
            "no-common-ligatures" => (&mut out.common, false),
            "discretionary-ligatures" => (&mut out.discretionary, true),
            "no-discretionary-ligatures" => (&mut out.discretionary, false),
            "historical-ligatures" => (&mut out.historical, true),
            "no-historical-ligatures" => (&mut out.historical, false),
            "contextual" => (&mut out.contextual, true),
            "no-contextual" => (&mut out.contextual, false),
            _ => return None,
        };
        if slot.0.replace(slot.1).is_some() {
            return None;
        }
    }
    Some(out)
}

fn parse_font_variant_numeric(parts: &[&Value]) -> Option<FontVariantNumeric> {
    if parts.is_empty() {
        return None;
    }
    if parts.len() == 1 && ident(parts[0]).is_some_and(|k| k.eq_ignore_ascii_case("normal")) {
        return Some(FontVariantNumeric::default());
    }
    let mut out = FontVariantNumeric::default();
    for part in parts {
        let name = ident(part)?.to_ascii_lowercase();
        match name.as_str() {
            "lining-nums" => {
                if out.lining.replace(true).is_some() {
                    return None;
                }
            }
            "oldstyle-nums" => {
                if out.lining.replace(false).is_some() {
                    return None;
                }
            }
            "proportional-nums" => {
                if out.proportional.replace(true).is_some() {
                    return None;
                }
            }
            "tabular-nums" => {
                if out.proportional.replace(false).is_some() {
                    return None;
                }
            }
            "diagonal-fractions" => {
                if out.diagonal_fractions.replace(true).is_some() {
                    return None;
                }
            }
            "stacked-fractions" => {
                if out.diagonal_fractions.replace(false).is_some() {
                    return None;
                }
            }
            "ordinal" => {
                if std::mem::replace(&mut out.ordinal, true) {
                    return None;
                }
            }
            "slashed-zero" => {
                if std::mem::replace(&mut out.slashed_zero, true) {
                    return None;
                }
            }
            _ => return None,
        }
    }
    Some(out)
}

fn parse_font_variant_east_asian(parts: &[&Value]) -> Option<FontVariantEastAsian> {
    if parts.is_empty() {
        return None;
    }
    if parts.len() == 1 && ident(parts[0]).is_some_and(|k| k.eq_ignore_ascii_case("normal")) {
        return Some(FontVariantEastAsian::default());
    }
    let mut out = FontVariantEastAsian::default();
    for part in parts {
        let name = ident(part)?.to_ascii_lowercase();
        match name.as_str() {
            "jis78" => {
                if out.variant.replace(EastAsianVariant::Jis78).is_some() {
                    return None;
                }
            }
            "jis83" => {
                if out.variant.replace(EastAsianVariant::Jis83).is_some() {
                    return None;
                }
            }
            "jis90" => {
                if out.variant.replace(EastAsianVariant::Jis90).is_some() {
                    return None;
                }
            }
            "jis04" => {
                if out.variant.replace(EastAsianVariant::Jis04).is_some() {
                    return None;
                }
            }
            "simplified" => {
                if out.variant.replace(EastAsianVariant::Simplified).is_some() {
                    return None;
                }
            }
            "traditional" => {
                if out.variant.replace(EastAsianVariant::Traditional).is_some() {
                    return None;
                }
            }
            "full-width" => {
                if out.full_width.replace(true).is_some() {
                    return None;
                }
            }
            "proportional-width" => {
                if out.full_width.replace(false).is_some() {
                    return None;
                }
            }
            "ruby" => {
                if std::mem::replace(&mut out.ruby, true) {
                    return None;
                }
            }
            _ => return None,
        }
    }
    Some(out)
}

fn parse_font_variant_position(parts: &[&Value]) -> Option<FontVariantPosition> {
    if parts.len() != 1 {
        return None;
    }
    let name = ident(parts[0])?;
    if name.eq_ignore_ascii_case("normal") {
        Some(FontVariantPosition::Normal)
    } else if name.eq_ignore_ascii_case("sub") {
        Some(FontVariantPosition::Sub)
    } else if name.eq_ignore_ascii_case("super") {
        Some(FontVariantPosition::Super)
    } else {
        None
    }
}

fn parse_font_synthesis_bool(parts: &[&Value]) -> Option<bool> {
    if parts.len() != 1 {
        return None;
    }
    let name = ident(parts[0])?;
    if name.eq_ignore_ascii_case("auto") {
        Some(true)
    } else if name.eq_ignore_ascii_case("none") {
        Some(false)
    } else {
        None
    }
}

fn parse_size_adjust_metric(name: &str) -> Option<SizeAdjustMetric> {
    if name.eq_ignore_ascii_case("ex-height") {
        Some(SizeAdjustMetric::ExHeight)
    } else if name.eq_ignore_ascii_case("cap-height") {
        Some(SizeAdjustMetric::CapHeight)
    } else if name.eq_ignore_ascii_case("ch-width") {
        Some(SizeAdjustMetric::ChWidth)
    } else if name.eq_ignore_ascii_case("ic-width") {
        Some(SizeAdjustMetric::IcWidth)
    } else if name.eq_ignore_ascii_case("ic-height") {
        Some(SizeAdjustMetric::IcHeight)
    } else {
        None
    }
}

fn parse_font_size_adjust(parts: &[&Value]) -> Option<FontSizeAdjust> {
    match parts {
        [one] => match one.token()? {
            Token::Ident(k) if k.eq_ignore_ascii_case("none") => Some(FontSizeAdjust::None),
            Token::Ident(k) if k.eq_ignore_ascii_case("from-font") => {
                Some(FontSizeAdjust::FromFont(SizeAdjustMetric::ExHeight))
            }
            Token::Number(n) if n.value.is_finite() && n.value >= 0.0 => {
                Some(FontSizeAdjust::Number {
                    metric: SizeAdjustMetric::ExHeight,
                    value: n.value,
                })
            }
            _ => None,
        },
        [first, second] => {
            let metric = parse_size_adjust_metric(ident(first)?)?;
            match second.token()? {
                Token::Ident(k) if k.eq_ignore_ascii_case("from-font") => {
                    Some(FontSizeAdjust::FromFont(metric))
                }
                Token::Number(n) if n.value.is_finite() && n.value >= 0.0 => {
                    Some(FontSizeAdjust::Number {
                        metric,
                        value: n.value,
                    })
                }
                _ => None,
            }
        }
        _ => None,
    }
}

fn parse_font_language_override(parts: &[&Value]) -> Option<Option<[u8; 4]>> {
    if parts.len() != 1 {
        return None;
    }
    match parts[0].token()? {
        Token::Ident(k) if k.eq_ignore_ascii_case("normal") => Some(None),
        Token::String(s) => {
            let bytes = s.as_bytes();
            if bytes.is_empty()
                || bytes.len() > 4
                || !bytes
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || *b == b' ')
            {
                return None;
            }
            let mut tag = [b' '; 4];
            tag[..bytes.len()].copy_from_slice(bytes);
            Some(Some(tag))
        }
        _ => None,
    }
}

/// Parse one CSS declaration if it is an extra text/font/content property or a
/// dual property that also updates extra state (such as `text-indent` with
/// `hanging`/`each-line`, `font-style: oblique <angle>`, `font-variant`,
/// `white-space`, or `font`).
pub(crate) fn parse_extra(d: &Declaration) -> ExtraParse {
    let name = d.name.to_ascii_lowercase();
    let parts = significant(&d.value);
    let imp = d.important;
    let one_extra = |property: ExtraPropertyId, value: ExtraValue| ExtraParse::Parsed {
        core: Vec::new(),
        extras: vec![ExtraDeclaration {
            property,
            value,
            important: imp,
        }],
    };
    let wide_extra = |properties: &[ExtraPropertyId], kw: CssWideKeyword| ExtraParse::Parsed {
        core: Vec::new(),
        extras: properties
            .iter()
            .map(|&property| ExtraDeclaration {
                property,
                value: ExtraValue::CssWide(kw),
                important: imp,
            })
            .collect(),
    };
    match name.as_str() {
        "content" => {
            if let Some(kw) = css_wide(&parts) {
                return wide_extra(&[ExtraPropertyId::Content], kw);
            }
            match parse_content(&parts) {
                Some(v) => one_extra(ExtraPropertyId::Content, ExtraValue::Content(v)),
                None => ExtraParse::InvalidValue,
            }
        }
        "tab-size" => {
            if let Some(kw) = css_wide(&parts) {
                return wide_extra(&[ExtraPropertyId::TabSize], kw);
            }
            match parse_tab_size(&parts) {
                Some(v) => one_extra(ExtraPropertyId::TabSize, ExtraValue::TabSize(v)),
                None => ExtraParse::InvalidValue,
            }
        }
        "text-align-last" => {
            if let Some(kw) = css_wide(&parts) {
                return wide_extra(&[ExtraPropertyId::TextAlignLast], kw);
            }
            match parse_text_align_last(&parts) {
                Some(v) => one_extra(ExtraPropertyId::TextAlignLast, ExtraValue::TextAlignLast(v)),
                None => ExtraParse::InvalidValue,
            }
        }
        "text-justify" => {
            if let Some(kw) = css_wide(&parts) {
                return wide_extra(&[ExtraPropertyId::TextJustify], kw);
            }
            match parse_text_justify(&parts) {
                Some(v) => one_extra(ExtraPropertyId::TextJustify, ExtraValue::TextJustify(v)),
                None => ExtraParse::InvalidValue,
            }
        }
        "text-indent" => {
            if let Some(kw) = css_wide(&parts) {
                return ExtraParse::Parsed {
                    core: vec![PropertyDeclaration {
                        property: PropertyName::Longhand(PropertyId::TextIndent),
                        value: DeclaredValue::CssWide(kw),
                        important: imp,
                    }],
                    extras: vec![ExtraDeclaration {
                        property: ExtraPropertyId::TextIndentFlags,
                        value: ExtraValue::CssWide(kw),
                        important: imp,
                    }],
                };
            }
            // Split optional `hanging` / `each-line` keywords from the length-percentage.
            let mut flags = TextIndentFlags::default();
            let mut lp_tokens: Vec<Value> = Vec::new();
            for part in &parts {
                if let Some(k) = ident(part) {
                    if k.eq_ignore_ascii_case("hanging") {
                        if std::mem::replace(&mut flags.hanging, true) {
                            return ExtraParse::InvalidValue;
                        }
                        continue;
                    }
                    if k.eq_ignore_ascii_case("each-line") {
                        if std::mem::replace(&mut flags.each_line, true) {
                            return ExtraParse::InvalidValue;
                        }
                        continue;
                    }
                }
                lp_tokens.push((*part).clone());
            }
            if lp_tokens.is_empty() {
                return ExtraParse::InvalidValue;
            }
            let synth = Declaration {
                name: d.name.clone(),
                value: lp_tokens,
                important: imp,
                span: d.span,
            };
            match rustic_css::parse_declaration(&synth) {
                Ok(core) => ExtraParse::Parsed {
                    core,
                    extras: vec![ExtraDeclaration {
                        property: ExtraPropertyId::TextIndentFlags,
                        value: ExtraValue::TextIndentFlags(flags),
                        important: imp,
                    }],
                },
                Err(_) => ExtraParse::InvalidValue,
            }
        }
        "white-space" => {
            if let Some(kw) = css_wide(&parts) {
                return ExtraParse::Parsed {
                    core: vec![PropertyDeclaration {
                        property: PropertyName::Longhand(PropertyId::WhiteSpace),
                        value: DeclaredValue::CssWide(kw),
                        important: imp,
                    }],
                    extras: vec![
                        ExtraDeclaration {
                            property: ExtraPropertyId::WhiteSpaceCollapse,
                            value: ExtraValue::CssWide(kw),
                            important: imp,
                        },
                        ExtraDeclaration {
                            property: ExtraPropertyId::TextWrapMode,
                            value: ExtraValue::CssWide(kw),
                            important: imp,
                        },
                    ],
                };
            }
            if let Ok(core) = rustic_css::parse_declaration(d) {
                return ExtraParse::Parsed {
                    core,
                    extras: vec![
                        ExtraDeclaration {
                            property: ExtraPropertyId::WhiteSpaceCollapse,
                            value: ExtraValue::WhiteSpaceCollapse(None),
                            important: imp,
                        },
                        ExtraDeclaration {
                            property: ExtraPropertyId::TextWrapMode,
                            value: ExtraValue::TextWrapMode(None),
                            important: imp,
                        },
                    ],
                };
            }
            // CSS Text 4 §3: white-space shorthand of white-space-collapse and text-wrap-mode.
            if !parts.is_empty() && parts.len() <= 2 {
                let mut collapse: Option<WhiteSpaceCollapse> = None;
                let mut wrap: Option<TextWrapMode> = None;
                let mut ok = true;
                for part in &parts {
                    if let Some(c) = parse_white_space_collapse(&[*part]) {
                        if collapse.replace(c).is_some() {
                            ok = false;
                            break;
                        }
                    } else if let Some(w) = parse_text_wrap_mode(&[*part]) {
                        if wrap.replace(w).is_some() {
                            ok = false;
                            break;
                        }
                    } else {
                        ok = false;
                        break;
                    }
                }
                if ok {
                    return ExtraParse::Parsed {
                        core: vec![PropertyDeclaration {
                            property: PropertyName::Longhand(PropertyId::WhiteSpace),
                            value: DeclaredValue::Value(PropertyValue::WhiteSpace(
                                WhiteSpace::Normal,
                            )),
                            important: imp,
                        }],
                        extras: vec![
                            ExtraDeclaration {
                                property: ExtraPropertyId::WhiteSpaceCollapse,
                                value: ExtraValue::WhiteSpaceCollapse(Some(
                                    collapse.unwrap_or(WhiteSpaceCollapse::Collapse),
                                )),
                                important: imp,
                            },
                            ExtraDeclaration {
                                property: ExtraPropertyId::TextWrapMode,
                                value: ExtraValue::TextWrapMode(Some(
                                    wrap.unwrap_or(TextWrapMode::Wrap),
                                )),
                                important: imp,
                            },
                        ],
                    };
                }
            }
            ExtraParse::InvalidValue
        }
        "white-space-collapse" => {
            if let Some(kw) = css_wide(&parts) {
                return wide_extra(&[ExtraPropertyId::WhiteSpaceCollapse], kw);
            }
            match parse_white_space_collapse(&parts) {
                Some(v) => one_extra(
                    ExtraPropertyId::WhiteSpaceCollapse,
                    ExtraValue::WhiteSpaceCollapse(Some(v)),
                ),
                None => ExtraParse::InvalidValue,
            }
        }
        "text-wrap-mode" => {
            if let Some(kw) = css_wide(&parts) {
                return wide_extra(&[ExtraPropertyId::TextWrapMode], kw);
            }
            match parse_text_wrap_mode(&parts) {
                Some(v) => one_extra(
                    ExtraPropertyId::TextWrapMode,
                    ExtraValue::TextWrapMode(Some(v)),
                ),
                None => ExtraParse::InvalidValue,
            }
        }
        "text-wrap-style" => {
            if let Some(kw) = css_wide(&parts) {
                return wide_extra(&[ExtraPropertyId::TextWrapStyle], kw);
            }
            match parse_text_wrap_style(&parts) {
                Some(v) => one_extra(ExtraPropertyId::TextWrapStyle, ExtraValue::TextWrapStyle(v)),
                None => ExtraParse::InvalidValue,
            }
        }
        "text-wrap" => {
            if let Some(kw) = css_wide(&parts) {
                return wide_extra(
                    &[
                        ExtraPropertyId::TextWrapMode,
                        ExtraPropertyId::TextWrapStyle,
                    ],
                    kw,
                );
            }
            if parts.is_empty() || parts.len() > 2 {
                return ExtraParse::InvalidValue;
            }
            let mut mode: Option<TextWrapMode> = None;
            let mut style: Option<TextWrapStyle> = None;
            for part in &parts {
                if let Some(m) = parse_text_wrap_mode(&[*part]) {
                    if mode.replace(m).is_some() {
                        return ExtraParse::InvalidValue;
                    }
                } else if let Some(s) = parse_text_wrap_style(&[*part]) {
                    if style.replace(s).is_some() {
                        return ExtraParse::InvalidValue;
                    }
                } else {
                    return ExtraParse::InvalidValue;
                }
            }
            ExtraParse::Parsed {
                core: Vec::new(),
                extras: vec![
                    ExtraDeclaration {
                        property: ExtraPropertyId::TextWrapMode,
                        value: ExtraValue::TextWrapMode(Some(mode.unwrap_or(TextWrapMode::Wrap))),
                        important: imp,
                    },
                    ExtraDeclaration {
                        property: ExtraPropertyId::TextWrapStyle,
                        value: ExtraValue::TextWrapStyle(style.unwrap_or(TextWrapStyle::Auto)),
                        important: imp,
                    },
                ],
            }
        }
        "hyphenate-character" => {
            if let Some(kw) = css_wide(&parts) {
                return wide_extra(&[ExtraPropertyId::HyphenateCharacter], kw);
            }
            match parse_hyphenate_character(&parts) {
                Some(v) => one_extra(
                    ExtraPropertyId::HyphenateCharacter,
                    ExtraValue::HyphenateCharacter(v),
                ),
                None => ExtraParse::InvalidValue,
            }
        }
        "font-kerning" => {
            if let Some(kw) = css_wide(&parts) {
                return wide_extra(&[ExtraPropertyId::FontKerning], kw);
            }
            match parse_font_kerning(&parts) {
                Some(v) => one_extra(ExtraPropertyId::FontKerning, ExtraValue::FontKerning(v)),
                None => ExtraParse::InvalidValue,
            }
        }
        "font-variant-ligatures" => {
            if let Some(kw) = css_wide(&parts) {
                return wide_extra(&[ExtraPropertyId::FontVariantLigatures], kw);
            }
            match parse_font_variant_ligatures(&parts) {
                Some(v) => one_extra(
                    ExtraPropertyId::FontVariantLigatures,
                    ExtraValue::FontVariantLigatures(v),
                ),
                None => ExtraParse::InvalidValue,
            }
        }
        "font-variant-numeric" => {
            if let Some(kw) = css_wide(&parts) {
                return wide_extra(&[ExtraPropertyId::FontVariantNumeric], kw);
            }
            match parse_font_variant_numeric(&parts) {
                Some(v) => one_extra(
                    ExtraPropertyId::FontVariantNumeric,
                    ExtraValue::FontVariantNumeric(v),
                ),
                None => ExtraParse::InvalidValue,
            }
        }
        "font-variant-east-asian" => {
            if let Some(kw) = css_wide(&parts) {
                return wide_extra(&[ExtraPropertyId::FontVariantEastAsian], kw);
            }
            match parse_font_variant_east_asian(&parts) {
                Some(v) => one_extra(
                    ExtraPropertyId::FontVariantEastAsian,
                    ExtraValue::FontVariantEastAsian(v),
                ),
                None => ExtraParse::InvalidValue,
            }
        }
        "font-variant-position" => {
            if let Some(kw) = css_wide(&parts) {
                return wide_extra(&[ExtraPropertyId::FontVariantPosition], kw);
            }
            match parse_font_variant_position(&parts) {
                Some(v) => one_extra(
                    ExtraPropertyId::FontVariantPosition,
                    ExtraValue::FontVariantPosition(v),
                ),
                None => ExtraParse::InvalidValue,
            }
        }
        "font-variant" => {
            if let Some(kw) = css_wide(&parts) {
                return ExtraParse::Parsed {
                    core: vec![PropertyDeclaration {
                        property: PropertyName::Longhand(PropertyId::FontVariantCaps),
                        value: DeclaredValue::CssWide(kw),
                        important: imp,
                    }],
                    extras: [
                        ExtraPropertyId::FontVariantLigatures,
                        ExtraPropertyId::FontVariantNumeric,
                        ExtraPropertyId::FontVariantEastAsian,
                        ExtraPropertyId::FontVariantPosition,
                    ]
                    .into_iter()
                    .map(|property| ExtraDeclaration {
                        property,
                        value: ExtraValue::CssWide(kw),
                        important: imp,
                    })
                    .collect(),
                };
            }
            if parts.is_empty() {
                return ExtraParse::InvalidValue;
            }
            let mut caps = FontVariantCaps::Normal;
            let mut ligs = FontVariantLigatures::default();
            let mut nums = FontVariantNumeric::default();
            let mut ea = FontVariantEastAsian::default();
            let mut pos = FontVariantPosition::Normal;
            if parts.len() == 1 && ident(parts[0]).is_some_and(|k| k.eq_ignore_ascii_case("normal"))
            {
                // All reset to normal.
            } else if parts.len() == 1
                && ident(parts[0]).is_some_and(|k| k.eq_ignore_ascii_case("none"))
            {
                ligs.none = true;
            } else {
                let mut seen_caps = false;
                let mut seen_pos = false;
                for part in &parts {
                    let Some(k) = ident(part) else {
                        return ExtraParse::InvalidValue;
                    };
                    if let Some(c) = FontVariantCaps::from_name(k) {
                        if c == FontVariantCaps::Normal || std::mem::replace(&mut seen_caps, true) {
                            return ExtraParse::InvalidValue;
                        }
                        caps = c;
                    } else if let Some(p) = parse_font_variant_position(&[*part]) {
                        if p == FontVariantPosition::Normal
                            || std::mem::replace(&mut seen_pos, true)
                        {
                            return ExtraParse::InvalidValue;
                        }
                        pos = p;
                    } else if let Some(l) = parse_font_variant_ligatures(&[*part]) {
                        if l == FontVariantLigatures::default() || l.none {
                            return ExtraParse::InvalidValue;
                        }
                        if let Some(v) = l.common {
                            if ligs.common.replace(v).is_some() {
                                return ExtraParse::InvalidValue;
                            }
                        }
                        if let Some(v) = l.discretionary {
                            if ligs.discretionary.replace(v).is_some() {
                                return ExtraParse::InvalidValue;
                            }
                        }
                        if let Some(v) = l.historical {
                            if ligs.historical.replace(v).is_some() {
                                return ExtraParse::InvalidValue;
                            }
                        }
                        if let Some(v) = l.contextual {
                            if ligs.contextual.replace(v).is_some() {
                                return ExtraParse::InvalidValue;
                            }
                        }
                    } else if let Some(n) = parse_font_variant_numeric(&[*part]) {
                        if n == FontVariantNumeric::default() {
                            return ExtraParse::InvalidValue;
                        }
                        if let Some(v) = n.lining {
                            if nums.lining.replace(v).is_some() {
                                return ExtraParse::InvalidValue;
                            }
                        }
                        if let Some(v) = n.proportional {
                            if nums.proportional.replace(v).is_some() {
                                return ExtraParse::InvalidValue;
                            }
                        }
                        if let Some(v) = n.diagonal_fractions {
                            if nums.diagonal_fractions.replace(v).is_some() {
                                return ExtraParse::InvalidValue;
                            }
                        }
                        if n.ordinal && std::mem::replace(&mut nums.ordinal, true) {
                            return ExtraParse::InvalidValue;
                        }
                        if n.slashed_zero && std::mem::replace(&mut nums.slashed_zero, true) {
                            return ExtraParse::InvalidValue;
                        }
                    } else if let Some(e) = parse_font_variant_east_asian(&[*part]) {
                        if e == FontVariantEastAsian::default() {
                            return ExtraParse::InvalidValue;
                        }
                        if let Some(v) = e.variant {
                            if ea.variant.replace(v).is_some() {
                                return ExtraParse::InvalidValue;
                            }
                        }
                        if let Some(v) = e.full_width {
                            if ea.full_width.replace(v).is_some() {
                                return ExtraParse::InvalidValue;
                            }
                        }
                        if e.ruby && std::mem::replace(&mut ea.ruby, true) {
                            return ExtraParse::InvalidValue;
                        }
                    } else {
                        return ExtraParse::InvalidValue;
                    }
                }
            }
            ExtraParse::Parsed {
                core: vec![PropertyDeclaration {
                    property: PropertyName::Longhand(PropertyId::FontVariantCaps),
                    value: DeclaredValue::Value(PropertyValue::FontVariantCaps(caps)),
                    important: imp,
                }],
                extras: vec![
                    ExtraDeclaration {
                        property: ExtraPropertyId::FontVariantLigatures,
                        value: ExtraValue::FontVariantLigatures(ligs),
                        important: imp,
                    },
                    ExtraDeclaration {
                        property: ExtraPropertyId::FontVariantNumeric,
                        value: ExtraValue::FontVariantNumeric(nums),
                        important: imp,
                    },
                    ExtraDeclaration {
                        property: ExtraPropertyId::FontVariantEastAsian,
                        value: ExtraValue::FontVariantEastAsian(ea),
                        important: imp,
                    },
                    ExtraDeclaration {
                        property: ExtraPropertyId::FontVariantPosition,
                        value: ExtraValue::FontVariantPosition(pos),
                        important: imp,
                    },
                ],
            }
        }
        "font-synthesis-weight" => {
            if let Some(kw) = css_wide(&parts) {
                return wide_extra(&[ExtraPropertyId::FontSynthesisWeight], kw);
            }
            match parse_font_synthesis_bool(&parts) {
                Some(v) => one_extra(
                    ExtraPropertyId::FontSynthesisWeight,
                    ExtraValue::FontSynthesisBool(v),
                ),
                None => ExtraParse::InvalidValue,
            }
        }
        "font-synthesis-style" => {
            if let Some(kw) = css_wide(&parts) {
                return wide_extra(&[ExtraPropertyId::FontSynthesisStyle], kw);
            }
            match parse_font_synthesis_bool(&parts) {
                Some(v) => one_extra(
                    ExtraPropertyId::FontSynthesisStyle,
                    ExtraValue::FontSynthesisBool(v),
                ),
                None => ExtraParse::InvalidValue,
            }
        }
        "font-synthesis-small-caps" => {
            if let Some(kw) = css_wide(&parts) {
                return wide_extra(&[ExtraPropertyId::FontSynthesisSmallCaps], kw);
            }
            match parse_font_synthesis_bool(&parts) {
                Some(v) => one_extra(
                    ExtraPropertyId::FontSynthesisSmallCaps,
                    ExtraValue::FontSynthesisBool(v),
                ),
                None => ExtraParse::InvalidValue,
            }
        }
        "font-synthesis-position" => {
            if let Some(kw) = css_wide(&parts) {
                return wide_extra(&[ExtraPropertyId::FontSynthesisPosition], kw);
            }
            match parse_font_synthesis_bool(&parts) {
                Some(v) => one_extra(
                    ExtraPropertyId::FontSynthesisPosition,
                    ExtraValue::FontSynthesisBool(v),
                ),
                None => ExtraParse::InvalidValue,
            }
        }
        "font-synthesis" => {
            if let Some(kw) = css_wide(&parts) {
                return wide_extra(
                    &[
                        ExtraPropertyId::FontSynthesisWeight,
                        ExtraPropertyId::FontSynthesisStyle,
                        ExtraPropertyId::FontSynthesisSmallCaps,
                        ExtraPropertyId::FontSynthesisPosition,
                    ],
                    kw,
                );
            }
            if parts.is_empty() {
                return ExtraParse::InvalidValue;
            }
            let mut s = FontSynthesis {
                weight: false,
                style: false,
                small_caps: false,
                position: false,
            };
            if !(parts.len() == 1
                && ident(parts[0]).is_some_and(|k| k.eq_ignore_ascii_case("none")))
            {
                for part in &parts {
                    let Some(k) = ident(part) else {
                        return ExtraParse::InvalidValue;
                    };
                    let flag = if k.eq_ignore_ascii_case("weight") {
                        &mut s.weight
                    } else if k.eq_ignore_ascii_case("style") {
                        &mut s.style
                    } else if k.eq_ignore_ascii_case("small-caps") {
                        &mut s.small_caps
                    } else if k.eq_ignore_ascii_case("position") {
                        &mut s.position
                    } else {
                        return ExtraParse::InvalidValue;
                    };
                    if std::mem::replace(flag, true) {
                        return ExtraParse::InvalidValue;
                    }
                }
            }
            ExtraParse::Parsed {
                core: Vec::new(),
                extras: vec![
                    ExtraDeclaration {
                        property: ExtraPropertyId::FontSynthesisWeight,
                        value: ExtraValue::FontSynthesisBool(s.weight),
                        important: imp,
                    },
                    ExtraDeclaration {
                        property: ExtraPropertyId::FontSynthesisStyle,
                        value: ExtraValue::FontSynthesisBool(s.style),
                        important: imp,
                    },
                    ExtraDeclaration {
                        property: ExtraPropertyId::FontSynthesisSmallCaps,
                        value: ExtraValue::FontSynthesisBool(s.small_caps),
                        important: imp,
                    },
                    ExtraDeclaration {
                        property: ExtraPropertyId::FontSynthesisPosition,
                        value: ExtraValue::FontSynthesisBool(s.position),
                        important: imp,
                    },
                ],
            }
        }
        "font-size-adjust" => {
            if let Some(kw) = css_wide(&parts) {
                return wide_extra(&[ExtraPropertyId::FontSizeAdjust], kw);
            }
            match parse_font_size_adjust(&parts) {
                Some(v) => one_extra(
                    ExtraPropertyId::FontSizeAdjust,
                    ExtraValue::FontSizeAdjust(v),
                ),
                None => ExtraParse::InvalidValue,
            }
        }
        "font-language-override" => {
            if let Some(kw) = css_wide(&parts) {
                return wide_extra(&[ExtraPropertyId::FontLanguageOverride], kw);
            }
            match parse_font_language_override(&parts) {
                Some(v) => one_extra(
                    ExtraPropertyId::FontLanguageOverride,
                    ExtraValue::FontLanguageOverride(v),
                ),
                None => ExtraParse::InvalidValue,
            }
        }
        "font-style" => {
            if let Some(kw) = css_wide(&parts) {
                return ExtraParse::Parsed {
                    core: vec![PropertyDeclaration {
                        property: PropertyName::Longhand(PropertyId::FontStyle),
                        value: DeclaredValue::CssWide(kw),
                        important: imp,
                    }],
                    extras: vec![ExtraDeclaration {
                        property: ExtraPropertyId::FontObliqueAngle,
                        value: ExtraValue::CssWide(kw),
                        important: imp,
                    }],
                };
            }
            if let [first, second] = parts.as_slice() {
                if ident(first).is_some_and(|k| k.eq_ignore_ascii_case("oblique")) {
                    if let Some(deg) = parse_angle_deg(second) {
                        return ExtraParse::Parsed {
                            core: vec![PropertyDeclaration {
                                property: PropertyName::Longhand(PropertyId::FontStyle),
                                value: DeclaredValue::Value(PropertyValue::FontStyle(
                                    rustic_css::FontStyle::Oblique,
                                )),
                                important: imp,
                            }],
                            extras: vec![ExtraDeclaration {
                                property: ExtraPropertyId::FontObliqueAngle,
                                value: ExtraValue::FontObliqueAngle(Some(deg)),
                                important: imp,
                            }],
                        };
                    }
                    return ExtraParse::InvalidValue;
                }
            }
            match rustic_css::parse_declaration(d) {
                Ok(core) => ExtraParse::Parsed {
                    core,
                    extras: vec![ExtraDeclaration {
                        property: ExtraPropertyId::FontObliqueAngle,
                        value: ExtraValue::FontObliqueAngle(None),
                        important: imp,
                    }],
                },
                Err(_) => ExtraParse::NotExtra,
            }
        }
        _ => ExtraParse::NotExtra,
    }
}
