//! CSS Text 3 §5 tailoring. Locale resources and Level 4 phrases: TD-87.
use crate::{
    flow::{FlowError, Work},
    inline::{Emergency, Ifc, Piece, Space, effective_white_space, wrap_style},
};
use rustic_css::{
    Hyphens, LineBreak, OverflowWrap, PropertyId as P, PropertyValue as V, WordBreak,
};
use rustic_style::{ComputedStyle, HyphenateCharacter, TextWrapMode, WhiteSpaceCollapse};
use rustic_text::{
    FontDatabase,
    hyphen::hyphenation_points,
    segment::{BreakOpportunity as B, grapheme_boundaries, line_breaks, line_breaks_for_break_all},
    shape::{ShapeError, ShapeOptions, ShapedGlyph, shape},
    unicode::{
        LineBreakClass as L, is_east_asian_ambiguous, is_east_asian_wide, line_break_class as lb,
    },
};
/// A glyph inserted only when its discretionary break is selected.
#[derive(Clone, Debug)]
pub(crate) struct Discretionary {
    pub text: usize,
    pub face: usize,
    pub coords: rustic_text::Coords,
    pub glyphs: Vec<ShapedGlyph>,
    pub width: f64,
    pub at: usize,
}
fn values(s: &ComputedStyle) -> Result<(LineBreak, WordBreak, OverflowWrap, Hyphens), FlowError> {
    match (
        s.get(P::LineBreak),
        s.get(P::WordBreak),
        s.get(P::OverflowWrap),
        s.get(P::Hyphens),
    ) {
        (V::LineBreak(l), V::WordBreak(w), V::OverflowWrap(o), V::Hyphens(h)) => {
            Ok((*l, *w, *o, *h))
        }
        _ => Err(FlowError::InvalidSnapshot),
    }
}
fn letters(l: L) -> bool {
    matches!(
        l,
        L::Al
            | L::Hl
            | L::Nu
            | L::Id
            | L::Cj
            | L::Jl
            | L::Jv
            | L::Jt
            | L::H2
            | L::H3
            | L::Sa
            | L::Ak
            | L::As
    )
}
fn chinese_japanese(lang: Option<&str>) -> bool {
    lang.is_some_and(|l| {
        let p = l.split('-').next().unwrap_or("");
        p == "zh" || p == "ja"
    })
}
fn tailored(
    a: char,
    b: char,
    mode: LineBreak,
    lang: Option<&str>,
    previous_id: bool,
    base: B,
) -> B {
    if mode == LineBreak::Anywhere {
        return B::Allowed;
    }
    let loose = mode == LineBreak::Loose;
    let cj = chinese_japanese(lang);
    let mut allowed = base == B::Allowed;
    if matches!(b, '\u{301C}' | '\u{30A0}') {
        allowed = cj && mode != LineBreak::Strict;
    }
    if matches!(b, '\u{2010}' | '\u{2013}') {
        allowed = loose && previous_id;
    }
    if lb(b) == L::Cj
        || matches!(
            b,
            '\u{3005}' | '\u{303B}' | '\u{309D}' | '\u{309E}' | '\u{30FD}' | '\u{30FE}'
        )
        || lb(a) == L::In && lb(b) == L::In
    {
        allowed = loose;
    }
    if matches!(
        b,
        '\u{30FB}'
            | '\u{FF1A}'
            | '\u{FF1B}'
            | '\u{FF65}'
            | '\u{203C}'
            | '\u{2047}'
            | '\u{2048}'
            | '\u{2049}'
            | '\u{FF01}'
            | '\u{FF1F}'
    ) {
        allowed = loose && cj;
    }
    let wide = |c| is_east_asian_wide(c) || is_east_asian_ambiguous(c);
    if lb(b) == L::Po && wide(b) || lb(a) == L::Pr && wide(a) {
        allowed = loose && cj;
    }
    if allowed { B::Allowed } else { B::Prohibited }
}
/// Compute break flags and discretionary glyphs without changing source text.
pub(crate) fn apply(
    ifc: &mut Ifc<'_>,
    fonts: &FontDatabase,
    work: &mut Work<'_>,
) -> Result<(), FlowError> {
    work.charge(ifc.chars.len())?;
    let n = ifc.chars.len();
    let base = line_breaks(&ifc.chars);
    let all = line_breaks_for_break_all(&ifc.chars);
    let graphemes = grapheme_boundaries(&ifc.chars);
    let mut normal = vec![None; n + 1];
    let mut emergency = vec![Emergency::None; n + 1];
    let mut hyphens = vec![false; n + 1];
    let mut auto = vec![false; n + 1];
    let mut k = 0;
    while k < n {
        if !ifc.chars[k].is_ascii_alphabetic() {
            k += 1;
            continue;
        }
        let start = k;
        while k < n && (ifc.chars[k].is_ascii_alphabetic() || ifc.chars[k] == '\u{AD}') {
            k += 1;
        }
        let chars = &ifc.chars[start..k];
        if !chars.contains(&'\u{AD}') {
            let word: String = chars.iter().collect();
            let item = &ifc.texts[ifc.sources[start].text];
            if let Some(lang) = item.language.as_deref() {
                for point in hyphenation_points(&word, lang) {
                    auto[start + point] = true;
                }
            }
        }
    }
    for e in 1..n {
        if base[e] == B::Mandatory {
            normal[e] = Some(B::Mandatory);
            continue;
        }
        if !graphemes[e] {
            continue;
        }
        let style = wrap_style(ifc, e - 1, e);
        let (collapse, wrap) = effective_white_space(style)?;
        if wrap == TextWrapMode::Nowrap {
            continue;
        }
        let (line, word, overflow, hyphen) = values(style)?;
        // CSS Text 4 §5.2: without a phrase dictionary, `word-break: auto-phrase`
        // falls back to `word-break: normal` (standard UAX #14 line breaking)
        // instead of aborting page layout (TD-87).
        let (a, b) = (ifc.chars[e - 1], ifc.chars[e]);
        let item = &ifc.texts[ifc.sources[e - 1].text];
        let initial = if word == WordBreak::BreakAll {
            all[e]
        } else {
            base[e]
        };
        let mut choice = tailored(
            a,
            b,
            line,
            item.language.as_deref(),
            lb(a) == L::Id || word == WordBreak::BreakAll && letters(lb(a)),
            initial,
        );
        if line != LineBreak::Anywhere
            && word == WordBreak::KeepAll
            && letters(lb(a))
            && letters(lb(b))
        {
            choice = B::Prohibited;
        }
        if collapse == WhiteSpaceCollapse::BreakSpaces && matches!(a, ' ' | '\t') {
            choice = B::Allowed;
        } else if matches!(
            collapse,
            WhiteSpaceCollapse::Preserve | WhiteSpaceCollapse::PreserveSpaces
        ) && matches!(a, ' ' | '\t')
            && !matches!(b, ' ' | '\t')
        {
            // CSS Text 3 §4.1.3: soft wrap opportunity after a sequence of preserved spaces/tabs.
            choice = B::Allowed;
        }
        // CSS Text 3 §5.5: both `overflow-wrap: anywhere` / `word-break: break-word`
        // and `overflow-wrap: break-word` break mid-word only as an emergency fallback
        // during line wrapping; only `anywhere`/`break-word` reduces min-content.
        emergency[e] = if overflow == OverflowWrap::Anywhere || word == WordBreak::BreakWord {
            Emergency::BreakAndMinContent
        } else if overflow == OverflowWrap::BreakWord {
            Emergency::BreakOnly
        } else {
            Emergency::None
        };
        if a == '\u{AD}' {
            choice = if hyphen == Hyphens::None {
                B::Prohibited
            } else {
                B::Allowed
            };
        }
        let hyphenated =
            hyphen != Hyphens::None && (a == '\u{AD}' || hyphen == Hyphens::Auto && auto[e]);
        if hyphenated && line != LineBreak::Anywhere && word != WordBreak::BreakAll {
            choice = B::Allowed;
            hyphens[e] = true;
        }
        normal[e] = (choice == B::Allowed).then_some(B::Allowed);
    }
    ifc.breaks = vec![None; ifc.pieces.len()];
    ifc.emergency = vec![Emergency::None; ifc.pieces.len()];
    ifc.hyphens = vec![None; ifc.pieces.len()];
    let mut last_forced_end: Option<usize> = None;
    for k in 0..ifc.pieces.len() {
        let next_close = matches!(ifc.pieces.get(k + 1), Some(Piece::Edge { open: false, .. }));
        let end = match &ifc.pieces[k] {
            Piece::Cluster { chars, space, .. } => {
                if *space == Space::Forced {
                    ifc.breaks[k] = Some(B::Mandatory);
                    last_forced_end = Some(chars.end);
                    continue;
                }
                last_forced_end = None;
                chars.end
            }
            Piece::Atomic { chars, .. } => {
                last_forced_end = None;
                chars.end
            }
            Piece::Edge {
                open: false, at, ..
            } => {
                if last_forced_end == Some(*at) {
                    continue;
                }
                *at
            }
            Piece::Edge { .. } => continue,
        };
        if next_close || end == 0 || end >= n {
            continue;
        }
        ifc.breaks[k] = normal[end];
        ifc.emergency[k] = emergency[end];
        if hyphens[end] {
            let source = ifc.sources[end - 1];
            let item = &ifc.texts[source.text];
            let custom_chars: Vec<char> =
                match &item.style.effective_text_extras().hyphenate_character {
                    HyphenateCharacter::Auto => {
                        let ch = if item.chain.iter().any(|&i| {
                            fonts
                                .face(i)
                                .is_some_and(|f| f.glyph_index('\u{2010}').is_some())
                        }) {
                            '\u{2010}'
                        } else {
                            '-'
                        };
                        vec![ch]
                    }
                    HyphenateCharacter::String(s) => s.chars().collect(),
                };
            if custom_chars.is_empty() {
                let face = item.chain.first().copied().unwrap_or(0);
                ifc.hyphens[k] = Some(Discretionary {
                    text: source.text,
                    face,
                    coords: rustic_text::Coords::DEFAULT,
                    glyphs: Vec::new(),
                    width: 0.0,
                    at: end - 1,
                });
            } else {
                let options = ShapeOptions {
                    variations: item.controls.variations(),
                    features: &item.controls.features,
                    size: item.font.size,
                    rtl: ifc.bidi.levels()[end - 1].is_rtl(),
                    letter_spacing: 0.0,
                    word_spacing: 0.0,
                    vertical: false,
                };
                let shaped = match shape(fonts, &item.chain, &custom_chars, &options) {
                    Ok(shaped) => shaped,
                    Err(ShapeError::Cancelled) => return Err(FlowError::Cancelled),
                    Err(ShapeError::LimitExceeded) => return Err(FlowError::WorkLimit),
                    Err(_) => continue,
                };
                if let Some(first) = shaped.first() {
                    let face = first.face;
                    let coords = first.coords.clone();
                    let mut glyphs = Vec::new();
                    let mut width = 0.0;
                    for c in shaped {
                        glyphs.extend(c.glyphs);
                        width += c.advance;
                    }
                    ifc.hyphens[k] = Some(Discretionary {
                        text: source.text,
                        face,
                        coords,
                        glyphs,
                        width,
                        at: end - 1,
                    });
                }
            }
        }
    }
    Ok(())
}
