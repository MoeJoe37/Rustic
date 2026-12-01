//! `@font-palette-values` rules (CSS Fonts 4 §8.2): named color palettes
//! that `font-palette` selects, each for the faces of some families, built
//! from one of the face's `CPAL` palettes with some entries overridden.

use std::sync::Arc;

use rustic_css::{AtRule, BlockItem, Color, Token, Value, parse_block_contents};

use crate::font_face::{commas, family_name, ident, significant};

/// The `base-palette` descriptor.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FontPaletteBase {
    /// `light`: the first palette flagged for light backgrounds.
    Light,
    /// `dark`: the first palette flagged for dark backgrounds.
    Dark,
    /// A palette index.
    Index(u16),
}

/// A valid `@font-palette-values` rule.
#[derive(Clone, Debug, PartialEq)]
pub struct FontPaletteValuesRule {
    /// The rule's `<dashed-ident>`, the name `font-palette` uses.
    pub name: Arc<str>,
    /// The `font-family` descriptor: the families the palette applies to.
    pub families: Vec<Arc<str>>,
    /// The `base-palette` descriptor; `None` starts from the default one.
    pub base: Option<FontPaletteBase>,
    /// The `override-colors` descriptor: palette indexes and absolute
    /// colors, in order (a later entry for an index wins).
    pub overrides: Vec<(u16, Color)>,
    /// The conditional rules it sits in (indices into [`crate::StyleSheet::media`]).
    pub media: Vec<usize>,
}

/// A non-negative `<integer>`, saturated to the `u16` range of palette
/// and entry indexes.
fn index(value: &Value) -> Option<u16> {
    match value.token()? {
        Token::Number(n) if n.integer && n.value >= 0.0 => Some(n.value.min(65535.0) as u16),
        _ => None,
    }
}

fn base_palette(values: &[Value]) -> Option<FontPaletteBase> {
    match significant(values).as_slice() {
        [one] => match ident(one) {
            Some(name) if name.eq_ignore_ascii_case("light") => Some(FontPaletteBase::Light),
            Some(name) if name.eq_ignore_ascii_case("dark") => Some(FontPaletteBase::Dark),
            Some(_) => None,
            None => index(one).map(FontPaletteBase::Index),
        },
        _ => None,
    }
}

/// `[ <integer [0,∞]> <absolute-color-base> ]#`: `currentcolor` (and so
/// any color that depends on it) is not allowed.
fn override_colors(values: &[Value]) -> Option<Vec<(u16, Color)>> {
    commas(values)
        .into_iter()
        .map(|part| match significant(part).as_slice() {
            [i, color] => {
                let color = Color::parse(color).filter(|c| !matches!(c, Color::CurrentColor))?;
                Some((index(i)?, color))
            }
            _ => None,
        })
        .collect()
}

/// Parse an `@font-palette-values` rule; `None` if its prelude is not a
/// single `<dashed-ident>`. Invalid descriptors are ignored; a rule
/// without a valid `font-family` applies to no face but is kept, as in
/// the CSSOM.
pub(crate) fn font_palette_values_rule(
    at: &AtRule,
    media: Vec<usize>,
) -> Option<FontPaletteValuesRule> {
    let name = match significant(&at.prelude).as_slice() {
        [one] => match ident(one) {
            Some(name) if name.starts_with("--") && name.len() > 2 => Arc::<str>::from(name),
            _ => return None,
        },
        _ => return None,
    };
    let mut rule = FontPaletteValuesRule {
        name,
        families: Vec::new(),
        base: None,
        overrides: Vec::new(),
        media,
    };
    for item in parse_block_contents(at.block.as_deref()?, 0).value {
        let BlockItem::Declaration(d) = item else {
            continue;
        };
        if d.important {
            continue;
        }
        let value = &d.value;
        match d.name.to_ascii_lowercase().as_str() {
            "font-family" => {
                let families: Option<Vec<_>> = commas(value).into_iter().map(family_name).collect();
                if let Some(families) = families.filter(|f| !f.is_empty()) {
                    rule.families = families;
                }
            }
            "base-palette" => {
                if let Some(base) = base_palette(value) {
                    rule.base = Some(base);
                }
            }
            "override-colors" => {
                if let Some(overrides) = override_colors(value) {
                    rule.overrides = overrides;
                }
            }
            _ => {}
        }
    }
    Some(rule)
}
