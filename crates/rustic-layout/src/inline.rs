//! Inline formatting context content (CSS 2.2 §9.4.2, CSS Text 3 §4):
//! collection of text and inline boxes, white-space processing,
//! text-transform, bidi levels, UAX #14 break opportunities and shaping.
//!
//! Everything here is independent of the available width, so it is built
//! once per block container and reused by intrinsic sizing, float retries
//! and line breaking ([`crate::lines`]).

use std::ops::Range;

use rustic_css::{
    Direction, Display, FamilyName, FontStyle, FontVariantCaps, Position, PropertyId as P,
    PropertyValue as V, Spacing, TextCase, VerticalAlign, VerticalAlignKeyword, WhiteSpace,
};
use rustic_dom::NodeId;
use rustic_style::{
    ComputedStyle, EastAsianVariant, FontKerning, FontSizeAdjust, FontVariantPosition,
    SizeAdjustMetric, TabSize, TextWrapMode, WhiteSpaceCollapse,
};
use rustic_text::bidi::{BidiInfo, BidiScope, Level, ScopeStyle};
use rustic_text::segment::BreakOpportunity;
use rustic_text::shape::{
    ShapeContext, ShapeError, ShapeLimits, ShapeOptions, ShapedCluster, ShapedGlyph, is_invisible,
    is_word_separator, shape, shape_with_context_and_language,
};
use rustic_text::{
    AxisSetting, Coords, Face, FaceQuery, FaceStyle, FamilyRef, FeatureSetting, FontDatabase,
    Variations,
};

use crate::flow::{FlowError, Work};
use crate::intrinsic::Intrinsic;
use crate::sizing::{box_edges, lp};
use crate::tree::HtmlTag;
use crate::{BoxKind, BoxSnapshot, BoxTree};

/// How an emergency wrap opportunity behaves for line breaking vs min-content sizing.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Emergency {
    /// No emergency break here.
    #[default]
    None,
    /// `overflow-wrap: break-word`: emergency break during line wrapping only.
    BreakOnly,
    /// `overflow-wrap: anywhere` / `word-break: break-word`: emergency break
    /// during line wrapping AND reduces min-content intrinsic size.
    BreakAndMinContent,
}

/// Font-derived vertical metrics of one style, in CSS pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct FontBox {
    pub ascent: f64,
    pub descent: f64,
    pub line_height: f64,
    pub x_height: f64,
    pub size: f64,
    /// How far the alphabetic baseline lies below the dominant one: half
    /// the ascent minus the descent when the dominant baseline is central
    /// (vertical typography), else 0. `ascent` and `descent` are measured
    /// from the dominant baseline.
    pub shift: f64,
}

impl FontBox {
    /// Half-leading: space above the ascent and below the descent.
    pub(crate) fn half_leading(&self) -> f64 {
        (self.line_height - (self.ascent + self.descent)) / 2.0
    }
}

/// `vertical-align` of an inline box (CSS 2.2 §10.8.1).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Align {
    /// Baseline shift downwards from the parent baseline, in pixels.
    Shift(f64),
    TextTop,
    TextBottom,
    Middle,
    Top,
    Bottom,
}

/// A non-atomic inline box (`display:inline`).
#[derive(Clone, Debug)]
pub(crate) struct InlineBox<'a> {
    pub source: usize,
    pub node: NodeId,
    pub style: &'a ComputedStyle,
    pub parent: Option<usize>,
    pub depth: usize,
    pub font: FontBox,
    pub align: Align,
    /// Margin, border and padding widths: (left, right) pairs.
    pub margin: (f64, f64),
    pub border: (f64, f64),
    pub padding: (f64, f64),
    /// Top/bottom border and padding, outside the content area.
    pub border_v: (f64, f64),
    pub padding_v: (f64, f64),
    pub direction: Direction,
    /// Relative-positioning shift, applied after line layout.
    pub relative: (f64, f64),
}

impl InlineBox<'_> {
    /// Width of the start (`open`) or end edge: margin + border + padding.
    pub(crate) fn edge(&self, open: bool) -> f64 {
        let left = self.margin.0 + self.border.0 + self.padding.0;
        let right = self.margin.1 + self.border.1 + self.padding.1;
        match (open, self.direction) {
            (true, Direction::Ltr) | (false, Direction::Rtl) => left,
            _ => right,
        }
    }
}

/// An atomic inline (`inline-block`, `inline-flex` or an inline replaced
/// element): one unbreakable box on a line (CSS 2.2 §9.2.2). The flow engine
/// lays it out as an independent formatting root before line breaking and
/// records its margin box here.
#[derive(Clone, Debug)]
pub(crate) struct AtomicItem {
    pub source: usize,
    pub parent: Option<usize>,
    pub align: Align,
    /// Flow node index, set when the flow node is created.
    pub node: usize,
    /// Outer min-/max-content contributions, for intrinsic sizing.
    pub contribution: Intrinsic,
    /// Margin box (width, height) from the latest layout.
    pub size: (f64, f64),
    /// Baseline below the margin box's top edge.
    pub baseline: f64,
}

/// One text box's contribution.
#[derive(Clone, Debug)]
pub(crate) struct TextItem<'a> {
    pub source: usize,
    pub node: NodeId,
    pub style: &'a ComputedStyle,
    pub parent: Option<usize>,
    pub chain: Vec<usize>,
    pub font: FontBox,
    pub language: Option<String>,
    pub controls: FontControls,
}

/// A style's variable-font request and feature settings (CSS Fonts 4 §7).
#[derive(Clone, Debug, Default)]
pub(crate) struct FontControls {
    base: Variations<'static>,
    axes: Vec<AxisSetting>,
    pub features: Vec<FeatureSetting>,
}

impl FontControls {
    /// The request, explicit axis settings included.
    pub(crate) fn variations(&self) -> Variations<'_> {
        Variations {
            settings: &self.axes,
            ..self.base
        }
    }
}

/// The automatic axes (`font-weight`, `font-stretch`, `font-style`,
/// `font-optical-sizing`), `font-variation-settings` and
/// `font-feature-settings` (plus high-level `font-kerning` and
/// `font-variant-*` features) of `style` at font size `size`.
pub(crate) fn font_controls(style: &ComputedStyle, size: f64) -> FontControls {
    let weight = match style.get(P::FontWeight) {
        V::FontWeight(rustic_css::FontWeight::Number(n)) => *n,
        V::FontWeight(rustic_css::FontWeight::Bold) => 700.0,
        _ => 400.0,
    };
    let stretch = match style.get(P::FontStretch) {
        V::FontStretch(rustic_css::FontStretch::Percentage(p)) => *p,
        V::FontStretch(rustic_css::FontStretch::Keyword(k)) => k.percentage(),
        _ => 100.0,
    };
    let slope = style.get(P::FontStyle);
    let optical = matches!(
        style.get(P::FontOpticalSizing),
        V::FontOpticalSizing(rustic_css::FontOpticalSizing::Auto)
    );
    let axes = match style.get(P::FontVariationSettings) {
        V::FontVariationSettings(v) => v
            .iter()
            .map(|s| AxisSetting {
                tag: s.tag.0,
                value: s.value as f32,
            })
            .collect(),
        _ => Vec::new(),
    };
    let extras = style.effective_text_extras();
    let mut features = Vec::new();
    let push_feat = |out: &mut Vec<FeatureSetting>, tag: &[u8; 4], value: u32| {
        out.push(FeatureSetting { tag: *tag, value });
    };
    // CSS Fonts 4 §7.1: high-level properties precede `font-feature-settings`.
    match extras.font_kerning {
        FontKerning::Auto => {}
        FontKerning::Normal => push_feat(&mut features, b"kern", 1),
        FontKerning::None => push_feat(&mut features, b"kern", 0),
    }
    let lig = extras.font_variant_ligatures;
    if lig.none {
        for tag in [b"liga", b"clig", b"dlig", b"hlig", b"calt"] {
            push_feat(&mut features, tag, 0);
        }
    } else {
        if let Some(v) = lig.common {
            push_feat(&mut features, b"liga", u32::from(v));
            push_feat(&mut features, b"clig", u32::from(v));
        }
        if let Some(v) = lig.discretionary {
            push_feat(&mut features, b"dlig", u32::from(v));
        }
        if let Some(v) = lig.historical {
            push_feat(&mut features, b"hlig", u32::from(v));
        }
        if let Some(v) = lig.contextual {
            push_feat(&mut features, b"calt", u32::from(v));
        }
    }
    if let V::FontVariantCaps(caps) = style.get(P::FontVariantCaps) {
        match caps {
            FontVariantCaps::Normal => {}
            FontVariantCaps::SmallCaps => push_feat(&mut features, b"smcp", 1),
            FontVariantCaps::AllSmallCaps => {
                push_feat(&mut features, b"c2sc", 1);
                push_feat(&mut features, b"smcp", 1);
            }
            FontVariantCaps::PetiteCaps => push_feat(&mut features, b"pcap", 1),
            FontVariantCaps::AllPetiteCaps => {
                push_feat(&mut features, b"c2pc", 1);
                push_feat(&mut features, b"pcap", 1);
            }
            FontVariantCaps::Unicase => push_feat(&mut features, b"unic", 1),
            FontVariantCaps::TitlingCaps => push_feat(&mut features, b"titl", 1),
        }
    }
    let num = extras.font_variant_numeric;
    match num.lining {
        Some(true) => push_feat(&mut features, b"lnum", 1),
        Some(false) => push_feat(&mut features, b"onum", 1),
        None => {}
    }
    match num.proportional {
        Some(true) => push_feat(&mut features, b"pnum", 1),
        Some(false) => push_feat(&mut features, b"tnum", 1),
        None => {}
    }
    match num.diagonal_fractions {
        Some(true) => push_feat(&mut features, b"frac", 1),
        Some(false) => push_feat(&mut features, b"afrc", 1),
        None => {}
    }
    if num.ordinal {
        push_feat(&mut features, b"ordn", 1);
    }
    if num.slashed_zero {
        push_feat(&mut features, b"zero", 1);
    }
    let ea = extras.font_variant_east_asian;
    if let Some(variant) = ea.variant {
        let tag = match variant {
            EastAsianVariant::Jis78 => b"jp78",
            EastAsianVariant::Jis83 => b"jp83",
            EastAsianVariant::Jis90 => b"jp90",
            EastAsianVariant::Jis04 => b"jp04",
            EastAsianVariant::Simplified => b"smpl",
            EastAsianVariant::Traditional => b"trad",
        };
        push_feat(&mut features, tag, 1);
    }
    match ea.full_width {
        Some(true) => push_feat(&mut features, b"fwid", 1),
        Some(false) => push_feat(&mut features, b"pwid", 1),
        None => {}
    }
    if ea.ruby {
        push_feat(&mut features, b"ruby", 1);
    }
    match extras.font_variant_position {
        FontVariantPosition::Normal => {}
        FontVariantPosition::Sub => push_feat(&mut features, b"subs", 1),
        FontVariantPosition::Super => push_feat(&mut features, b"sups", 1),
    }
    if let V::FontFeatureSettings(v) = style.get(P::FontFeatureSettings) {
        features.extend(v.iter().map(|s| FeatureSetting {
            tag: s.tag.0,
            value: s.value,
        }));
    }
    FontControls {
        base: Variations {
            weight: Some(weight),
            stretch: Some(stretch),
            italic: matches!(slope, V::FontStyle(FontStyle::Italic)),
            // `oblique` without an angle is 14 degrees (CSS Fonts 4 §3.3).
            oblique: matches!(slope, V::FontStyle(FontStyle::Oblique))
                .then_some(extras.font_oblique_angle.unwrap_or(14.0)),
            optical_size: optical.then_some(size),
            settings: &[],
        },
        axes,
        features,
    }
}

/// How a cluster behaves at a line edge (CSS Text 3 §4.1.2–4.1.3).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Space {
    /// Ordinary content.
    None,
    /// A collapsible space: removed at the start and end of a line.
    Collapsible,
    /// A preserved space under `pre-wrap` (or ideographic space): hangs at the end of a line.
    Hanging,
    /// A preserved space that neither collapses nor hangs.
    Preserved,
    /// A preserved tab; its width is the distance to the next tab stop.
    Tab(f64),
    /// A forced line break (preserved newline or `<br>`).
    Forced,
}

/// One unit of line content in logical order.
#[derive(Clone, Debug)]
pub(crate) enum Piece {
    Cluster {
        chars: Range<usize>,
        text: usize,
        face: usize,
        /// The face instance the glyphs come from (variable fonts).
        coords: Coords,
        /// Effective used font size in CSS pixels (including `size-adjust` and
        /// `font-size-adjust`).
        font_size: f64,
        glyphs: Vec<ShapedGlyph>,
        width: f64,
        /// Trailing `letter-spacing` included in `width`, stripped at line end.
        letter_spacing: f64,
        space: Space,
        /// A U+0020 or word separator that can absorb justification.
        justifiable: bool,
        /// Set upright on a vertical line: shaped top to bottom and not
        /// turned (CSS Writing Modes 4 §5.1).
        upright: bool,
    },
    Edge {
        ibox: usize,
        open: bool,
        width: f64,
        at: usize,
    },
    /// An atomic inline, represented by one U+FFFC character.
    Atomic { chars: Range<usize>, atomic: usize },
}

impl Piece {
    pub(crate) fn space(&self) -> Space {
        match self {
            Self::Cluster { space, .. } => *space,
            Self::Edge { .. } | Self::Atomic { .. } => Space::None,
        }
    }

    /// The characters of a cluster or atomic inline.
    pub(crate) fn chars(&self) -> Option<&Range<usize>> {
        match self {
            Self::Cluster { chars, .. } | Self::Atomic { chars, .. } => Some(chars),
            Self::Edge { .. } => None,
        }
    }
}

/// One input of an inline formatting context, in document order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Entry {
    /// A text, inline or atomic inline box with its whole subtree, which
    /// contains no block-level box.
    Box(usize),
    /// An inline box that a block-level descendant splits (CSS 2.2 §9.2.1.1);
    /// `first` says whether its start edge is in this context.
    Open { source: usize, first: bool },
    /// The end of such a box in this context; `last` says whether its end
    /// edge is here.
    Close { source: usize, last: bool },
}

/// Whether a box is an atomic inline-level box.
pub(crate) fn is_atomic(b: &BoxSnapshot) -> bool {
    match b.kind() {
        BoxKind::Element(
            Display::InlineBlock | Display::InlineFlex | Display::InlineGrid | Display::InlineTable,
        ) => true,
        BoxKind::Element(Display::Inline) => b.natural_size().is_some(),
        _ => false,
    }
}

/// Where a character came from: its text item and UTF-16 range in that box.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Source {
    pub text: usize,
    pub start: usize,
    pub end: usize,
}

/// The width-independent content of one inline formatting context.
#[derive(Debug)]
pub(crate) struct Ifc<'a> {
    pub root: &'a ComputedStyle,
    pub root_font: FontBox,
    /// Block container's 0.5ch tab-stop threshold (CSS Text 3 §4.2).
    pub tab_threshold: f64,
    pub direction: Direction,
    pub boxes: Vec<InlineBox<'a>>,
    pub texts: Vec<TextItem<'a>>,
    pub atomics: Vec<AtomicItem>,
    pub chars: Vec<char>,
    pub sources: Vec<Source>,
    pub pieces: Vec<Piece>,
    /// Whether a line may end after piece `k` (and whether it must).
    pub breaks: Vec<Option<BreakOpportunity>>,
    pub bidi: BidiInfo,
    pub emergency: Vec<Emergency>,
    pub hyphens: Vec<Option<crate::tailoring::Discretionary>>,
    /// Whether any piece needs a line (content, edges or preserved spaces).
    pub has_content: bool,
    /// The width of a leading `outside` list marker, which hangs before
    /// the start edge of the first line (CSS Lists 3 §3.3).
    pub hang: f64,
}

fn white_space(style: &ComputedStyle) -> Result<WhiteSpace, FlowError> {
    match style.get(P::WhiteSpace) {
        V::WhiteSpace(w) => Ok(*w),
        _ => Err(FlowError::InvalidSnapshot),
    }
}

/// Effective `(white-space-collapse, text-wrap-mode)` combining `white-space`
/// with any CSS Text 4 longhand overrides.
pub(crate) fn effective_white_space(
    style: &ComputedStyle,
) -> Result<(WhiteSpaceCollapse, TextWrapMode), FlowError> {
    let ws = white_space(style)?;
    Ok(style.effective_text_extras().effective_white_space(ws))
}

pub(crate) fn direction_of(style: &ComputedStyle) -> Result<Direction, FlowError> {
    match style.get(P::Direction) {
        V::Direction(d) => Ok(*d),
        _ => Err(FlowError::InvalidSnapshot),
    }
}

fn collapses_spaces(c: WhiteSpaceCollapse) -> bool {
    matches!(
        c,
        WhiteSpaceCollapse::Collapse | WhiteSpaceCollapse::PreserveBreaks
    )
}

fn preserves_breaks(c: WhiteSpaceCollapse) -> bool {
    matches!(
        c,
        WhiteSpaceCollapse::Preserve
            | WhiteSpaceCollapse::PreserveBreaks
            | WhiteSpaceCollapse::BreakSpaces
    )
}

/// Aspect value of `face` for `metric` (CSS Fonts 4 §3.6).
fn face_aspect(face: &Face, metric: SizeAdjustMetric) -> f64 {
    let ratios = face.metrics().em_ratios();
    match metric {
        SizeAdjustMetric::ExHeight => ratios.x_height,
        SizeAdjustMetric::CapHeight => ratios.cap_height,
        SizeAdjustMetric::ChWidth => ratios.zero_advance,
        SizeAdjustMetric::IcWidth | SizeAdjustMetric::IcHeight => ratios.ideograph_advance,
    }
}

/// Compute `font-size-adjust` scale factor for `face` given the element's
/// `first_face` (for `from-font`).
fn size_adjust_factor(adjust: FontSizeAdjust, face: &Face, first_face: Option<&Face>) -> f64 {
    let (metric, desired) = match adjust {
        FontSizeAdjust::None => return 1.0,
        FontSizeAdjust::Number { metric, value } => (metric, value),
        FontSizeAdjust::FromFont(metric) => {
            let Some(first) = first_face else {
                return 1.0;
            };
            (metric, face_aspect(first, metric))
        }
    };
    if desired <= 0.0 {
        return 0.0;
    }
    let actual = face_aspect(face, metric);
    if actual > 1e-6 {
        (desired / actual).clamp(0.0, 100.0)
    } else {
        1.0
    }
}

/// The face chain and vertical metrics of a style's font.
pub(crate) fn font_of(
    style: &ComputedStyle,
    fonts: &FontDatabase,
) -> Result<(Vec<usize>, FontBox), FlowError> {
    let families: &[FamilyName] = match style.get(P::FontFamily) {
        V::FontFamily(f) => f,
        _ => return Err(FlowError::InvalidSnapshot),
    };
    let weight = match style.get(P::FontWeight) {
        V::FontWeight(rustic_css::FontWeight::Number(n)) => *n,
        V::FontWeight(rustic_css::FontWeight::Bold) => 700.0,
        V::FontWeight(_) => 400.0,
        _ => return Err(FlowError::InvalidSnapshot),
    };
    let slope = match style.get(P::FontStyle) {
        V::FontStyle(FontStyle::Italic) => FaceStyle::Italic,
        V::FontStyle(FontStyle::Oblique) => FaceStyle::Oblique,
        V::FontStyle(FontStyle::Normal) => FaceStyle::Normal,
        _ => return Err(FlowError::InvalidSnapshot),
    };
    let stretch = match style.get(P::FontStretch) {
        V::FontStretch(rustic_css::FontStretch::Percentage(p)) => *p,
        V::FontStretch(rustic_css::FontStretch::Keyword(k)) => k.percentage(),
        _ => return Err(FlowError::InvalidSnapshot),
    };
    let query = FaceQuery {
        weight,
        style: slope,
        stretch,
    };
    let chain = fonts.fallback_chain(
        families.iter().map(|f| match f {
            FamilyName::Named(n) => FamilyRef::Named(n),
            FamilyName::Generic(g) => FamilyRef::Generic(g.name()),
        }),
        &query,
    );
    let size = style.font_size_px();
    let fsa = style.effective_text_extras().font_size_adjust;
    let first_face = chain
        .iter()
        .find_map(|&i| fonts.face(i).filter(|f| f.covers_unicode(' ')))
        .or_else(|| chain.first().and_then(|&i| fonts.face(i)));
    let (ascent, descent, gap) = match first_face {
        Some(face) => {
            let m = face.metrics();
            let used = size * face.size_adjust() * size_adjust_factor(fsa, face, Some(face));
            let scale = used / f64::from(face.units_per_em());
            let ascent = face
                .ascent_override()
                .map_or(f64::from(m.ascent) * scale, |o| o * used);
            let descent = face
                .descent_override()
                .map_or(-f64::from(m.descent) * scale, |o| o * used);
            let gap = face
                .line_gap_override()
                .map_or(f64::from(m.line_gap.max(0)) * scale, |o| o * used);
            (ascent, descent, gap)
        }
        // No face at all: CSS still needs a strut; use common proportions.
        None => (0.8 * size, 0.2 * size, 0.0),
    };
    let line_height = match style.get(P::LineHeight) {
        V::LineHeight(rustic_css::LineHeight::Normal) => ascent + descent + gap,
        V::LineHeight(rustic_css::LineHeight::Number(n)) => n * size,
        V::LineHeight(rustic_css::LineHeight::LengthPercentage(v)) => lp(v, size)?,
        _ => return Err(FlowError::InvalidSnapshot),
    };
    // With a central dominant baseline the em box is centered on it.
    let shift = if central_baseline(style) {
        (ascent - descent) / 2.0
    } else {
        0.0
    };
    Ok((
        chain,
        FontBox {
            ascent: ascent - shift,
            descent: descent + shift,
            shift,
            line_height: line_height.max(0.0),
            x_height: style.font_metrics().x_height * size,
            size,
        },
    ))
}

fn spacing(style: &ComputedStyle, property: P, size: f64) -> Result<f64, FlowError> {
    match style.get(property) {
        V::Spacing(Spacing::Normal) => Ok(0.0),
        V::Spacing(Spacing::LengthPercentage(v)) => Ok(lp(v, size)?),
        _ => Err(FlowError::InvalidSnapshot),
    }
}

fn align_of(style: &ComputedStyle, parent: &FontBox) -> Result<Align, FlowError> {
    Ok(match style.get(P::VerticalAlign) {
        V::VerticalAlign(VerticalAlign::Keyword(k)) => match k {
            VerticalAlignKeyword::Baseline => Align::Shift(0.0),
            // UA-defined offsets (CSS 2.2 §10.8.1), as in common engines.
            VerticalAlignKeyword::Sub => Align::Shift(parent.size / 5.0),
            VerticalAlignKeyword::Super => Align::Shift(-parent.size / 3.0),
            VerticalAlignKeyword::TextTop => Align::TextTop,
            VerticalAlignKeyword::TextBottom => Align::TextBottom,
            VerticalAlignKeyword::Middle => Align::Middle,
            VerticalAlignKeyword::Top => Align::Top,
            VerticalAlignKeyword::Bottom => Align::Bottom,
        },
        V::VerticalAlign(VerticalAlign::LengthPercentage(v)) => Align::Shift(-lp(v, 0.0)?),
        _ => return Err(FlowError::InvalidSnapshot),
    })
}

/// CSS Text 3 §2.1 `text-transform`, after white-space collapsing.
fn transform(style: &ComputedStyle, c: char, word_start: bool, out: &mut Vec<char>) {
    let t = match style.get(P::TextTransform) {
        V::TextTransform(t) => *t,
        _ => rustic_css::TextTransform::default(),
    };
    let start = out.len();
    match t.case {
        Some(TextCase::Uppercase) => out.extend(c.to_uppercase()),
        Some(TextCase::Lowercase) => out.extend(c.to_lowercase()),
        // Title case is approximated by uppercase (TD-50).
        Some(TextCase::Capitalize) if word_start => out.extend(c.to_uppercase()),
        _ => out.push(c),
    }
    if t.full_width {
        for ch in &mut out[start..] {
            *ch = match *ch {
                ' ' => '\u{3000}',
                '!'..='~' => char::from_u32(u32::from(*ch) + 0xFEE0).unwrap_or(*ch),
                other => other,
            };
        }
    }
}

/// One step of the logical content: text from a box, or an inline box edge.
enum Event {
    Text { item: usize, chars: Range<usize> },
    Atomic { atomic: usize, at: usize },
    Open(usize),
    Close(usize),
    BidiOpen(usize),
    BidiClose(usize),
}

/// Character flags recorded by white-space processing.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Normal,
    Collapsible,
    Preserved,
    Tab,
    Forced,
}

struct Collector<'a, 't, 'f> {
    tree: &'t BoxTree,
    fonts: &'f FontDatabase,
    ifc: Ifc<'a>,
    kinds: Vec<Kind>,
    events: Vec<Event>,
    /// The last emitted character is a collapsible space.
    after_space: bool,
    /// Skip collapsible spaces after a preserved segment break (`pre-line`).
    after_break: bool,
}

impl<'a> Collector<'a, '_, '_> {
    fn push_char(&mut self, c: char, kind: Kind, source: Source, style: &ComputedStyle) {
        let word_start = self.ifc.chars.last().is_none_or(|p| !p.is_alphanumeric());
        let before = self.ifc.chars.len();
        if kind == Kind::Normal {
            transform(style, c, word_start, &mut self.ifc.chars);
        } else {
            self.ifc.chars.push(c);
        }
        let added = self.ifc.chars.len() - before;
        self.kinds.extend(std::iter::repeat_n(kind, added));
        self.ifc.sources.extend(std::iter::repeat_n(source, added));
        self.after_space = kind == Kind::Collapsible;
    }

    /// White-space phase I for one text box (CSS Text 3 §4.1.1).
    fn text(
        &mut self,
        item: usize,
        units: &[u16],
        style: &'a ComputedStyle,
        work: &mut Work<'_>,
    ) -> Result<(), FlowError> {
        let (collapse, _) = effective_white_space(style)?;
        let start = self.ifc.chars.len();
        let mut offset = 0;
        for decoded in char::decode_utf16(units.iter().copied()) {
            work.charge(1)?;
            let (mut c, len) = match decoded {
                Ok(c) => (c, c.len_utf16()),
                Err(_) => ('\u{FFFD}', 1),
            };
            // CSS Text 3 §4.1: only U+000A is a segment break; any U+000D
            // surviving into the DOM (e.g. `&#x0D;`) is treated as U+0020.
            if c == '\r' {
                c = ' ';
            }
            let source = Source {
                text: item,
                start: offset,
                end: offset + len,
            };
            offset += len;
            match c {
                '\n' if preserves_breaks(collapse) => {
                    if collapses_spaces(collapse) {
                        while self.ifc.chars.len() > start
                            && self.kinds.last() == Some(&Kind::Collapsible)
                        {
                            self.kinds.pop();
                            self.ifc.chars.pop();
                            self.ifc.sources.pop();
                        }
                        if self.ifc.chars.len() == start {
                            self.trim_trailing_spaces();
                        }
                    }
                    self.push_char('\n', Kind::Forced, source, style);
                    self.after_break = collapses_spaces(collapse);
                }
                ' ' | '\t' | '\n' if collapses_spaces(collapse) => {
                    if self.after_space || self.after_break {
                        continue;
                    }
                    self.push_char(' ', Kind::Collapsible, source, style);
                }
                '\t' => {
                    self.push_char('\t', Kind::Tab, source, style);
                    self.after_break = false;
                }
                ' ' | '\n' => {
                    // `preserve-spaces` collapses segment breaks to preserved spaces.
                    self.push_char(' ', Kind::Preserved, source, style);
                    self.after_break = false;
                }
                _ => {
                    self.push_char(c, Kind::Normal, source, style);
                    self.after_break = false;
                }
            }
        }
        let end = self.ifc.chars.len();
        if end > start {
            self.events.push(Event::Text {
                item,
                chars: start..end,
            });
        }
        Ok(())
    }

    /// Remove collapsible spaces just before a preserved segment break,
    /// unless an inline box edge separates them (kept for simplicity).
    fn trim_trailing_spaces(&mut self) {
        while self.kinds.last() == Some(&Kind::Collapsible) {
            let Some(Event::Text { chars, .. }) = self.events.last_mut() else {
                break;
            };
            if chars.end != self.ifc.chars.len() {
                break;
            }
            self.kinds.pop();
            self.ifc.chars.pop();
            self.ifc.sources.pop();
            chars.end -= 1;
            if chars.start == chars.end {
                self.events.pop();
            }
        }
    }

    fn special(
        &mut self,
        c: char,
        source: usize,
        style: &'a ComputedStyle,
        parent: Option<usize>,
    ) -> Result<(), FlowError> {
        let item = self.add_text_item(source, style, parent)?;
        let start = self.ifc.chars.len();
        let kind = if c == '\n' {
            Kind::Forced
        } else {
            Kind::Normal
        };
        self.ifc.chars.push(c);
        self.kinds.push(kind);
        self.ifc.sources.push(Source {
            text: item,
            start: 0,
            end: 0,
        });
        self.after_space = false;
        self.after_break = kind == Kind::Forced;
        self.events.push(Event::Text {
            item,
            chars: start..start + 1,
        });
        Ok(())
    }

    /// An atomic inline: one U+FFFC for bidi and line breaking (CSS Text 3
    /// §5.1 treats it like an ideograph; UAX #14 class CB breaks around it).
    fn atomic(
        &mut self,
        source: usize,
        style: &'a ComputedStyle,
        parent: Option<usize>,
    ) -> Result<(), FlowError> {
        let parent_style = parent.map_or(self.ifc.root, |p| self.ifc.boxes[p].style);
        let parent_font = parent.map_or(self.ifc.root_font, |p| self.ifc.boxes[p].font);
        let item = self.add_text_item(source, parent_style, parent)?;
        let atomic = self.ifc.atomics.len();
        self.ifc.atomics.push(AtomicItem {
            source,
            parent,
            align: align_of(style, &parent_font)?,
            node: usize::MAX,
            contribution: Intrinsic::default(),
            size: (0.0, 0.0),
            baseline: 0.0,
        });
        let at = self.ifc.chars.len();
        self.ifc.chars.push('\u{FFFC}');
        self.kinds.push(Kind::Normal);
        self.ifc.sources.push(Source {
            text: item,
            start: 0,
            end: 0,
        });
        self.after_space = false;
        self.after_break = false;
        self.events.push(Event::Atomic { atomic, at });
        Ok(())
    }

    fn add_text_item(
        &mut self,
        source: usize,
        style: &'a ComputedStyle,
        parent: Option<usize>,
    ) -> Result<usize, FlowError> {
        let (chain, font) = font_of(style, self.fonts)?;
        self.ifc.texts.push(TextItem {
            source,
            language: self.tree.boxes()[source].language().map(str::to_owned),
            node: self.tree.boxes()[source].node(),
            style,
            parent,
            chain,
            controls: font_controls(style, font.size),
            font,
        });
        Ok(self.ifc.texts.len() - 1)
    }
}

/// Collect, process, analyze and shape one inline formatting context made
/// of `entries` (in document order) of a block container styled `root`.
pub(crate) fn build<'a>(
    tree: &'a BoxTree,
    ends: &[usize],
    root: &'a ComputedStyle,
    entries: &[Entry],
    fonts: &FontDatabase,
    work: &mut Work<'_>,
) -> Result<Ifc<'a>, FlowError> {
    let direction = direction_of(root)?;
    let (root_chain, root_font) = font_of(root, fonts)?;
    let tab_threshold = 0.5 * root.font_metrics().zero_advance * root_font.size;
    let mut c = Collector {
        tree,
        fonts,
        ifc: Ifc {
            root,
            root_font,
            tab_threshold,
            direction,
            boxes: Vec::new(),
            texts: Vec::new(),
            atomics: Vec::new(),
            chars: Vec::new(),
            sources: Vec::new(),
            pieces: Vec::new(),
            breaks: Vec::new(),
            bidi: BidiInfo::new(&[], None),
            emergency: Vec::new(),
            hyphens: Vec::new(),
            has_content: false,
            hang: 0.0,
        },
        kinds: Vec::new(),
        events: Vec::new(),
        after_space: false,
        after_break: true,
    };
    let boxes = tree.boxes();
    // Inline boxes split by block-level descendants, outermost first.
    let mut outer: Vec<usize> = Vec::new();
    for &entry in entries {
        work.charge(1)?;
        let child = match entry {
            Entry::Box(child) => child,
            Entry::Open { source, first } => {
                let b = &boxes[source];
                let style = b.style().ok_or(FlowError::InvalidSnapshot)?;
                let index = inline_box(
                    &mut c.ifc,
                    tree,
                    source,
                    style,
                    outer.last().copied(),
                    fonts,
                )?;
                if !first {
                    c.events.push(Event::BidiOpen(index));
                }
                if first {
                    c.events.push(Event::Open(index));
                    c.after_break = false;
                }
                outer.push(index);
                continue;
            }
            Entry::Close { last, .. } => {
                let index = outer.pop().ok_or(FlowError::InvalidSnapshot)?;
                if last {
                    c.events.push(Event::Close(index));
                } else {
                    c.events.push(Event::BidiClose(index));
                }
                continue;
            }
        };
        // (box end, inline box index) of open inline boxes.
        let mut open: Vec<(usize, usize)> = Vec::new();
        let mut k = child;
        while k < ends[child] {
            work.charge(1)?;
            while open.last().is_some_and(|&(end, _)| end <= k) {
                if let Some((_, b)) = open.pop() {
                    c.events.push(Event::Close(b));
                }
            }
            let parent = open.last().map(|&(_, b)| b).or(outer.last().copied());
            let b = &boxes[k];
            let style = b.style().ok_or(FlowError::InvalidSnapshot)?;
            if is_atomic(b) {
                c.atomic(k, style, parent)?;
                k = ends[k];
                continue;
            }
            match b.kind() {
                BoxKind::Text => {
                    let item = c.add_text_item(k, style, parent)?;
                    c.text(item, b.text(), style, work)?;
                }
                BoxKind::Element(_) => {
                    if b.requires_special_layout() {
                        match b.html_tag() {
                            HtmlTag::Br => {
                                c.special('\n', k, style, parent)?;
                                k = ends[k];
                                continue;
                            }
                            HtmlTag::Wbr => {
                                c.special('\u{200B}', k, style, parent)?;
                                k = ends[k];
                                continue;
                            }
                            _ => {
                                // Unsupported inline special elements (e.g.
                                // `<audio>` or foreign elements) degrade to a
                                // normal inline box instead of failing layout.
                            }
                        }
                    }
                    // Any non-atomic inline element (including out-of-flow or
                    // unsupported display modes that reach inline collection)
                    // degrades to an in-place inline box (TD-70).
                    let index = inline_box(&mut c.ifc, tree, k, style, parent, fonts)?;
                    c.events.push(Event::Open(index));
                    c.after_break = false;
                    open.push((ends[k], index));
                }
            }
            k += 1;
        }
        while let Some((_, b)) = open.pop() {
            c.events.push(Event::Close(b));
        }
    }
    let Collector {
        mut ifc,
        kinds,
        events,
        ..
    } = c;
    ifc.bidi = scoped_bidi(&ifc, &events)?;
    shape_events(&mut ifc, &root_chain, &kinds, &events, fonts, work)?;
    crate::tailoring::apply(&mut ifc, fonts, work)?;
    ifc.has_content = ifc.pieces.iter().any(|p| match p {
        Piece::Cluster { space, .. } => *space != Space::Collapsible,
        Piece::Edge { width, .. } => *width != 0.0,
        Piece::Atomic { .. } => true,
    });
    ifc.hang = ifc
        .pieces
        .iter()
        .map_while(|piece| match piece {
            Piece::Cluster { text, width, .. }
                if tree.boxes()[ifc.texts[*text].source].is_outside_marker() =>
            {
                Some(*width)
            }
            _ => None,
        })
        .sum();
    Ok(ifc)
}

fn inline_box<'a>(
    ifc: &mut Ifc<'a>,
    tree: &BoxTree,
    k: usize,
    style: &'a ComputedStyle,
    parent: Option<usize>,
    fonts: &FontDatabase,
) -> Result<usize, FlowError> {
    let (_, font) = font_of(style, fonts)?;
    let parent_font = parent.map_or(ifc.root_font, |p| ifc.boxes[p].font);
    // Percentages of inline box padding/margins resolve against the
    // containing block width, which is unknown here (TD-50): they use 0.
    let (padding, border) = box_edges(style, 0.0)?;
    let margin =
        |p| -> Result<f64, FlowError> { Ok(crate::sizing::auto(style, p, 0.0)?.unwrap_or(0.0)) };
    let relative = if matches!(style.get(P::Position), V::Position(Position::Relative)) {
        let side = |p| crate::sizing::auto(style, p, 0.0);
        let (l, r, t, bo) = (
            side(P::Left)?,
            side(P::Right)?,
            side(P::Top)?,
            side(P::Bottom)?,
        );
        let x = match (l, r) {
            (Some(l), _) => l,
            (None, Some(r)) => -r,
            _ => 0.0,
        };
        let y = match (t, bo) {
            (Some(t), _) => t,
            (None, Some(b)) => -b,
            _ => 0.0,
        };
        (x, y)
    } else {
        (0.0, 0.0)
    };
    let depth = parent.map_or(0, |p| ifc.boxes[p].depth + 1);
    ifc.boxes.push(InlineBox {
        source: k,
        node: tree.boxes()[k].node(),
        style,
        parent,
        depth,
        font,
        align: align_of(style, &parent_font)?,
        margin: (margin(P::MarginLeft)?, margin(P::MarginRight)?),
        border: (border.left.get(), border.right.get()),
        padding: (padding.left.get(), padding.right.get()),
        border_v: (border.top.get(), border.bottom.get()),
        padding_v: (padding.top.get(), padding.bottom.get()),
        direction: direction_of(style)?,
        relative,
    });
    Ok(ifc.boxes.len() - 1)
}

/// Effective language string for HarfRust (`font-language-override` beats DOM `lang`).
fn effective_language(style: &ComputedStyle, dom_lang: Option<&str>) -> Option<String> {
    if let Some(tag) = style.effective_text_extras().font_language_override {
        return Some(format!(
            "x-hbot-{:02x}{:02x}{:02x}{:02x}",
            tag[0], tag[1], tag[2], tag[3]
        ));
    }
    dom_lang.map(str::to_owned)
}

/// Turn events into pieces, shaping each text event per bidi level run.
fn shape_events(
    ifc: &mut Ifc<'_>,
    root_chain: &[usize],
    kinds: &[Kind],
    events: &[Event],
    fonts: &FontDatabase,
    work: &mut Work<'_>,
) -> Result<(), FlowError> {
    let levels = ifc.bidi.levels().to_vec();
    // Block container's space advance (including block letter-spacing and word-spacing)
    // for `<number>` `tab-size` (CSS Text 3 §4.2).
    let root_space_advance: std::cell::OnceCell<f64> = std::cell::OnceCell::new();
    let get_root_space = || -> Result<f64, FlowError> {
        if let Some(&v) = root_space_advance.get() {
            return Ok(v);
        }
        let root_size = ifc.root_font.size;
        let root_letter = spacing(ifc.root, P::LetterSpacing, root_size)?;
        let root_word = spacing(ifc.root, P::WordSpacing, root_size)?;
        let root_controls = font_controls(ifc.root, root_size);
        let root_opts = ShapeOptions {
            variations: root_controls.variations(),
            features: &root_controls.features,
            size: root_size,
            rtl: false,
            letter_spacing: root_letter,
            word_spacing: root_word,
            vertical: false,
        };
        let adv = shape(fonts, root_chain, &[' '], &root_opts)
            .ok()
            .and_then(|c| c.first().map(|c| c.advance))
            .unwrap_or(root_size / 4.0 + root_letter + root_word);
        let _ = root_space_advance.set(adv);
        Ok(adv)
    };
    for event in events {
        match *event {
            Event::BidiOpen(_) | Event::BidiClose(_) => {}
            Event::Open(b) | Event::Close(b) => {
                let open = matches!(event, Event::Open(_));
                ifc.pieces.push(Piece::Edge {
                    ibox: b,
                    open,
                    width: ifc.boxes[b].edge(open),
                    at: 0,
                });
            }
            Event::Atomic { atomic, at } => {
                ifc.pieces.push(Piece::Atomic {
                    chars: at..at + 1,
                    atomic,
                });
            }
            Event::Text { item, ref chars } => {
                let style = ifc.texts[item].style;
                let size = ifc.texts[item].font.size;
                let letter = spacing(style, P::LetterSpacing, size)?;
                let word = spacing(style, P::WordSpacing, size)?;
                let (collapse, wrap) = effective_white_space(style)?;
                let extras = style.effective_text_extras();
                if let Some(piece) = combined(ifc, item, chars.clone(), kinds, fonts, letter, work)?
                {
                    ifc.pieces.push(piece);
                    continue;
                }
                let lang = effective_language(style, ifc.texts[item].language.as_deref());
                let fsa = extras.font_size_adjust;
                let first_face = ifc.texts[item]
                    .chain
                    .iter()
                    .find_map(|&i| fonts.face(i).filter(|f| f.covers_unicode(' ')))
                    .or_else(|| ifc.texts[item].chain.first().and_then(|&i| fonts.face(i)));
                let upright = upright_chars(style, &ifc.chars[chars.clone()]);
                let mut start = chars.start;
                while start < chars.end {
                    // A run of one level and one kind class (spaces/tabs/breaks
                    // are shaped one by one so their kind stays exact).
                    let special = kinds[start] != Kind::Normal;
                    let mut end = start + 1;
                    let up = upright[start - chars.start];
                    while !special
                        && end < chars.end
                        && levels[end] == levels[start]
                        && kinds[end] == Kind::Normal
                        && upright[end - chars.start] == up
                    {
                        end += 1;
                    }
                    work.charge(end - start)?;
                    let controls = &ifc.texts[item].controls;
                    let fsa_scale = if fsa == FontSizeAdjust::None {
                        1.0
                    } else {
                        // Resolve against the face matching the first character in this run.
                        let run_face = ifc.texts[item]
                            .chain
                            .iter()
                            .find_map(|&i| {
                                fonts
                                    .face(i)
                                    .filter(|f| f.glyph_index(ifc.chars[start]).is_some())
                            })
                            .or(first_face);
                        run_face.map_or(1.0, |f| size_adjust_factor(fsa, f, first_face))
                    };
                    let shaped_size = size * fsa_scale;
                    let root_extras = ifc.root.effective_text_extras();
                    let root_align = match ifc.root.get(P::TextAlign) {
                        V::TextAlign(a) => *a,
                        _ => rustic_css::TextAlign::Start,
                    };
                    let inter_char_justify = root_extras.text_justify
                        == rustic_style::TextJustify::InterCharacter
                        && (matches!(
                            root_align,
                            rustic_css::TextAlign::Justify | rustic_css::TextAlign::JustifyAll
                        ) || root_extras.text_align_last
                            == rustic_style::TextAlignLast::Justify);
                    let mut no_lig_features;
                    let run_features: &[FeatureSetting] = if inter_char_justify {
                        no_lig_features = Vec::with_capacity(4 + controls.features.len());
                        for tag in [b"liga", b"clig", b"dlig", b"hlig"] {
                            no_lig_features.push(FeatureSetting {
                                tag: *tag,
                                value: 0,
                            });
                        }
                        no_lig_features.extend_from_slice(&controls.features);
                        &no_lig_features
                    } else {
                        &controls.features
                    };
                    let options = ShapeOptions {
                        variations: controls.variations(),
                        features: run_features,
                        size: shaped_size,
                        rtl: levels[start].is_rtl(),
                        letter_spacing: letter,
                        word_spacing: word,
                        vertical: up,
                    };
                    let chain = &ifc.texts[item].chain;
                    let clusters = match shape_with_context_and_language(
                        fonts,
                        chain,
                        &ifc.chars[start..end],
                        &options,
                        lang.as_deref(),
                        ShapeContext {
                            before: &ifc.chars[..start],
                            after: &ifc.chars[end..],
                        },
                        &ShapeLimits::default(),
                        work.cancellation(),
                    ) {
                        Ok(clusters) => clusters,
                        Err(ShapeError::Cancelled) => return Err(FlowError::Cancelled),
                        Err(ShapeError::LimitExceeded) => return Err(FlowError::WorkLimit),
                        Err(_) => fallback_clusters(
                            &ifc.chars[start..end],
                            &kinds[start..end],
                            shaped_size,
                            letter,
                            word,
                        ),
                    };
                    for cluster in clusters {
                        let range = cluster.range.start + start..cluster.range.end + start;
                        let first = ifc.chars[range.start];
                        let space = match kinds[range.start] {
                            Kind::Normal => {
                                // CSS Text 3 §4.1.2: other space separators (U+3000) hang at EOL
                                // unless `white-space-collapse: break-spaces` or `white-space: pre`.
                                if first == '\u{3000}'
                                    && collapse != WhiteSpaceCollapse::BreakSpaces
                                    && !(collapse == WhiteSpaceCollapse::Preserve
                                        && wrap == TextWrapMode::Nowrap)
                                {
                                    Space::Hanging
                                } else {
                                    Space::None
                                }
                            }
                            Kind::Collapsible => Space::Collapsible,
                            Kind::Preserved => match (collapse, wrap) {
                                (
                                    WhiteSpaceCollapse::Preserve
                                    | WhiteSpaceCollapse::PreserveSpaces,
                                    TextWrapMode::Wrap,
                                ) => Space::Hanging,
                                _ => Space::Preserved,
                            },
                            Kind::Tab => {
                                let interval = match extras.tab_size {
                                    TabSize::Number(n) => n * get_root_space()?,
                                    TabSize::Length(l) => l.to_px().unwrap_or(0.0),
                                };
                                Space::Tab(interval.max(0.0))
                            }
                            Kind::Forced => Space::Forced,
                        };
                        let face_scale = fonts.face(cluster.face).map_or(1.0, Face::size_adjust);
                        let (glyphs, width, cluster_ls) = match space {
                            Space::Forced | Space::Tab(_) => (Vec::new(), 0.0, 0.0),
                            _ => {
                                let ls = if cluster.glyphs.is_empty() {
                                    0.0
                                } else {
                                    letter
                                };
                                (cluster.glyphs, cluster.advance, ls)
                            }
                        };
                        ifc.pieces.push(Piece::Cluster {
                            justifiable: first == ' ' || is_word_separator(first),
                            chars: range,
                            text: item,
                            face: cluster.face,
                            coords: cluster.coords,
                            font_size: shaped_size * face_scale,
                            glyphs,
                            width,
                            letter_spacing: cluster_ls,
                            space,
                            upright: up,
                        });
                    }
                    start = end;
                }
            }
        }
    }
    // Record each edge's character position (the next character's index).
    let mut next = ifc.chars.len();
    for piece in ifc.pieces.iter_mut().rev() {
        match piece {
            Piece::Cluster { chars, .. } | Piece::Atomic { chars, .. } => next = chars.start,
            Piece::Edge { at, .. } => *at = next,
        }
    }
    Ok(())
}

/// Fallback per-character clusters when font shaping fails (e.g., no loaded
/// font or malformed OpenType tables) so page layout degrades gracefully.
fn fallback_clusters(
    chars: &[char],
    kinds: &[Kind],
    size: f64,
    letter: f64,
    word: f64,
) -> Vec<ShapedCluster> {
    let em = if size.is_finite() && size > 0.0 {
        size
    } else {
        0.0
    };
    chars
        .iter()
        .enumerate()
        .map(|(i, &c)| {
            let advance = match kinds[i] {
                Kind::Forced | Kind::Tab => 0.0,
                _ if is_invisible(c) => 0.0,
                Kind::Collapsible | Kind::Preserved => (0.25 * em + word).max(0.0),
                Kind::Normal => {
                    let base = if is_word_separator(c) {
                        0.25 * em + word
                    } else {
                        0.5 * em
                    };
                    (base + letter).max(0.0)
                }
            };
            ShapedCluster {
                range: i..i + 1,
                face: 0,
                glyphs: Vec::new(),
                coords: Coords::DEFAULT,
                advance,
            }
        })
        .collect()
}

/// `text-combine-upright: all` on a `vertical-rl` or `vertical-lr` line
/// (CSS Writing Modes 4 §9.1): the text box's characters are shaped
/// horizontally and set as one upright cluster one em long, centered on
/// the line. Wider compositions are not compressed. `None` when the text
/// is not combined (other modes, preserved white space or breaks, or more
/// than one face).
fn combined(
    ifc: &Ifc<'_>,
    item: usize,
    chars: Range<usize>,
    kinds: &[Kind],
    fonts: &FontDatabase,
    letter: f64,
    work: &mut Work<'_>,
) -> Result<Option<Piece>, FlowError> {
    use rustic_css::{TextCombineUpright, WritingMode};
    let text = &ifc.texts[item];
    if !matches!(
        text.style.get(P::TextCombineUpright),
        V::TextCombineUpright(TextCombineUpright::All)
    ) || !matches!(
        text.style.writing_mode(),
        WritingMode::VerticalRl | WritingMode::VerticalLr
    ) || chars.is_empty()
        || kinds[chars.clone()].iter().any(|&k| k != Kind::Normal)
    {
        return Ok(None);
    }
    work.charge(chars.len())?;
    let font = text.font;
    let options = ShapeOptions {
        variations: text.controls.variations(),
        features: &text.controls.features,
        size: font.size,
        rtl: false,
        letter_spacing: letter,
        word_spacing: 0.0,
        vertical: false,
    };
    let clusters = match shape(fonts, &text.chain, &ifc.chars[chars.clone()], &options) {
        Ok(clusters) => clusters,
        Err(ShapeError::Cancelled) => return Err(FlowError::Cancelled),
        Err(ShapeError::LimitExceeded) => return Err(FlowError::WorkLimit),
        Err(_) => return Ok(None),
    };
    let Some((face, coords)) = clusters.first().map(|c| (c.face, c.coords.clone())) else {
        return Ok(None);
    };
    if clusters.iter().any(|c| c.face != face) {
        return Ok(None);
    }
    let width: f64 = clusters.iter().map(|c| c.advance).sum();
    // The horizontal em box is centered in the one-em upright advance;
    // offsets lead from the line-center pen to each glyph's origin, as for
    // vertically shaped glyphs.
    let (ascent, descent) = (font.ascent + font.shift, font.descent - font.shift);
    let drop = (font.size - (ascent + descent)) / 2.0 + ascent;
    let mut glyphs = Vec::new();
    let mut pen = 0.0;
    for cluster in &clusters {
        for g in &cluster.glyphs {
            glyphs.push(ShapedGlyph {
                glyph: g.glyph,
                advance: 0.0,
                x_offset: pen + g.x_offset - width / 2.0,
                y_offset: g.y_offset - drop,
            });
            pen += g.advance;
        }
        pen += cluster.advance - cluster.glyphs.iter().map(|g| g.advance).sum::<f64>();
    }
    if let Some(last) = glyphs.last_mut() {
        last.advance = font.size;
    }
    Ok(Some(Piece::Cluster {
        chars,
        text: item,
        face,
        coords,
        font_size: font.size,
        glyphs,
        width: font.size,
        letter_spacing: 0.0,
        space: Space::None,
        justifiable: false,
        upright: true,
    }))
}

/// Whether the dominant baseline is the central one (CSS Inline 3 §4.1:
/// `vertical-rl` and `vertical-lr` with `text-orientation` other than
/// `sideways`); otherwise it is the alphabetic one.
pub(crate) fn central_baseline(style: &ComputedStyle) -> bool {
    use rustic_css::{TextOrientation, WritingMode};
    matches!(
        style.writing_mode(),
        WritingMode::VerticalRl | WritingMode::VerticalLr
    ) && !matches!(
        style.get(P::TextOrientation),
        V::TextOrientation(TextOrientation::Sideways)
    )
}

/// Which characters of a text run are set upright (CSS Writing Modes 4
/// §5.1): none on a horizontal or `sideways-*` line; with `text-orientation:
/// mixed`, each grapheme cluster whose first character has UAX #50
/// `Vertical_Orientation` U or Tu; all with `upright`.
fn upright_chars(style: &ComputedStyle, chars: &[char]) -> Vec<bool> {
    use rustic_css::{TextOrientation, WritingMode};
    if !matches!(
        style.writing_mode(),
        WritingMode::VerticalRl | WritingMode::VerticalLr
    ) {
        return vec![false; chars.len()];
    }
    match style.get(P::TextOrientation) {
        V::TextOrientation(TextOrientation::Upright) => vec![true; chars.len()],
        V::TextOrientation(TextOrientation::Mixed) => {
            let boundaries = rustic_text::segment::grapheme_boundaries(chars);
            let mut out = Vec::with_capacity(chars.len());
            let mut current = false;
            for (i, &c) in chars.iter().enumerate() {
                if boundaries[i] {
                    current = rustic_text::unicode::vertical_orientation(c).is_upright();
                }
                out.push(current);
            }
            out
        }
        _ => vec![false; chars.len()],
    }
}

/// The nearest common inline ancestor's `white-space` decides soft wraps
/// between two characters (CSS Text 3 §5.1).
pub(crate) fn wrap_style<'a>(ifc: &Ifc<'a>, a: usize, b: usize) -> &'a ComputedStyle {
    let (ta, tb) = (ifc.sources[a].text, ifc.sources[b].text);
    if ta == tb {
        return ifc.texts[ta].style;
    }
    let mut x = ifc.texts[ta].parent;
    let mut y = ifc.texts[tb].parent;
    let depth = |v: Option<usize>| v.map_or(0, |i| ifc.boxes[i].depth + 1);
    while depth(x) > depth(y) {
        x = x.and_then(|i| ifc.boxes[i].parent);
    }
    while depth(y) > depth(x) {
        y = y.and_then(|i| ifc.boxes[i].parent);
    }
    while x != y {
        x = x.and_then(|i| ifc.boxes[i].parent);
        y = y.and_then(|i| ifc.boxes[i].parent);
    }
    x.map_or(ifc.root, |i| ifc.boxes[i].style)
}

fn scoped_bidi(ifc: &Ifc<'_>, events: &[Event]) -> Result<BidiInfo, FlowError> {
    use rustic_css::UnicodeBidi as U;
    let scope =
        |style: &ComputedStyle, range: Range<usize>| -> Result<Option<BidiScope>, FlowError> {
            let kind = match style.get(P::UnicodeBidi) {
                V::UnicodeBidi(U::Normal) => return Ok(None),
                V::UnicodeBidi(U::Embed) => ScopeStyle::Embed,
                V::UnicodeBidi(U::BidiOverride) => ScopeStyle::Override,
                V::UnicodeBidi(U::Isolate) => ScopeStyle::Isolate,
                V::UnicodeBidi(U::IsolateOverride) => ScopeStyle::IsolateOverride,
                V::UnicodeBidi(U::Plaintext) => ScopeStyle::Plaintext,
                _ => return Err(FlowError::InvalidSnapshot),
            };
            Ok(Some(BidiScope {
                range,
                rtl: direction_of(style)? == Direction::Rtl,
                style: kind,
            }))
        };
    let mut scopes = Vec::new();
    let mut stack = Vec::new();
    let mut cursor = 0;
    for e in events {
        match e {
            Event::Text { chars, .. } => cursor = chars.end,
            Event::Atomic { at, .. } => cursor = at + 1,
            Event::Open(b) | Event::BidiOpen(b) => stack.push((*b, cursor)),
            Event::Close(b) | Event::BidiClose(b) => {
                let (open, start) = stack.pop().ok_or(FlowError::InvalidSnapshot)?;
                if open != *b {
                    return Err(FlowError::InvalidSnapshot);
                }
                if let Some(s) = scope(ifc.boxes[*b].style, start..cursor)? {
                    scopes.push(s);
                }
            }
        }
    }
    let plaintext = matches!(ifc.root.get(P::UnicodeBidi), V::UnicodeBidi(U::Plaintext));
    if !plaintext
        && matches!(
            ifc.root.get(P::UnicodeBidi),
            V::UnicodeBidi(U::BidiOverride | U::IsolateOverride)
        )
    {
        if let Some(s) = scope(ifc.root, 0..ifc.chars.len())? {
            scopes.insert(0, s);
        }
    }
    BidiInfo::with_scopes(
        &ifc.chars,
        if plaintext {
            None
        } else {
            Some(if ifc.direction == Direction::Rtl {
                Level::RTL
            } else {
                Level::LTR
            })
        },
        &scopes,
    )
    .map_err(|_| FlowError::InvalidSnapshot)
}
