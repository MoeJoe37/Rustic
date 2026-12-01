//! Low-level font controls (CSS Fonts 4 §7): `font-feature-settings`,
//! `font-variation-settings`, `font-optical-sizing` and `font-palette`.

use std::fmt;

use crate::Token;
use crate::Value;
use crate::color::write_number;
use crate::properties::{PropertyValue, ident, integer, keyword, keywords, number};
use crate::serialize::serialize_string;

/// An OpenType tag: four printable ASCII characters (U+20–U+7E).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, PartialOrd, Ord)]
pub struct FontTag(pub [u8; 4]);

impl FontTag {
    /// The tag of a CSS `<string>`: exactly four characters in U+20–U+7E.
    pub fn parse(text: &str) -> Option<Self> {
        let bytes = text.as_bytes();
        if bytes.len() != 4 || !bytes.iter().all(|b| (0x20..=0x7E).contains(b)) {
            return None;
        }
        Some(Self([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    /// The tag as text.
    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0).unwrap_or("    ")
    }
}

impl fmt::Display for FontTag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        serialize_string(f, self.as_str())
    }
}

/// One `font-variation-settings` entry: an axis tag and its value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VariationSetting {
    /// The axis.
    pub tag: FontTag,
    /// The axis value in user (design) units.
    pub value: f64,
}

/// One `font-feature-settings` entry: a feature tag and its value
/// (`on` is 1, `off` is 0).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FeatureSetting {
    /// The feature.
    pub tag: FontTag,
    /// Its value; 0 turns the feature off.
    pub value: u32,
}

keywords! {
    /// `font-optical-sizing` values.
    FontOpticalSizing {
        Auto => "auto",
        None => "none",
    }
}

/// `font-palette`: `normal | light | dark | <palette-identifier>`.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum FontPalette {
    /// The font's default palette.
    #[default]
    Normal,
    /// The first palette flagged for light backgrounds.
    Light,
    /// The first palette flagged for dark backgrounds.
    Dark,
    /// A palette defined by `@font-palette-values` (a dashed ident).
    Named(String),
    /// `palette-mix()`: palettes mixed entry by entry.
    Mix(Box<PaletteMix>),
}

/// A `palette-mix()` percentage: a value in 0–100, or a math function
/// kept as written (simplified) until it can be resolved.
#[derive(Clone, Debug, PartialEq)]
pub enum MixPercentage {
    /// A plain percentage.
    Value(f64),
    /// A math function resolving to a percentage, serialized.
    Calc(String),
}

/// `palette-mix( <color-interpolation-method>? , [ <font-palette> &&
/// <percentage [0,100]>? ]# )` (CSS Fonts 4 §8.3), with percentages
/// normalized as CSS Color 5 serializes `color-mix()`.
#[derive(Clone, Debug, PartialEq)]
pub struct PaletteMix {
    /// The interpolation method after `in`, lower-cased (`oklab` is the
    /// default and is not kept).
    pub method: Option<String>,
    /// The mixed palettes and their percentages (`None`: omitted).
    pub items: Vec<(FontPalette, Option<MixPercentage>)>,
}

impl PaletteMix {
    /// The weight of each item in 0–1 (math functions resolve as written;
    /// omitted percentages share what the others leave), normalized to
    /// sum to 1. `None` when every weight is zero.
    pub fn weights(&self) -> Option<Vec<f64>> {
        let explicit: Vec<Option<f64>> = self
            .items
            .iter()
            .map(|(_, p)| match p {
                Some(MixPercentage::Value(v)) => Some(*v),
                Some(MixPercentage::Calc(_)) => Some(50.0),
                None => None,
            })
            .collect();
        let given: f64 = explicit.iter().flatten().sum();
        let missing = explicit.iter().filter(|p| p.is_none()).count();
        let share = if missing > 0 {
            ((100.0 - given) / missing as f64).max(0.0)
        } else {
            0.0
        };
        let weights: Vec<f64> = explicit.iter().map(|p| p.unwrap_or(share)).collect();
        let total: f64 = weights.iter().sum();
        (total > 0.0).then(|| weights.iter().map(|w| w / total).collect())
    }
}

impl fmt::Display for PaletteMix {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("palette-mix(")?;
        if let Some(method) = &self.method {
            write!(f, "in {method}, ")?;
        }
        for (i, (palette, percentage)) in self.items.iter().enumerate() {
            if i > 0 {
                f.write_str(", ")?;
            }
            write!(f, "{palette}")?;
            match percentage {
                Some(MixPercentage::Value(v)) => {
                    f.write_str(" ")?;
                    write_number(f, *v)?;
                    f.write_str("%")?;
                }
                Some(MixPercentage::Calc(c)) => write!(f, " {c}")?,
                None => {}
            }
        }
        f.write_str(")")
    }
}

const RECTANGULAR: [&str; 12] = [
    "srgb",
    "srgb-linear",
    "display-p3",
    "a98-rgb",
    "prophoto-rgb",
    "rec2020",
    "lab",
    "oklab",
    "xyz",
    "xyz-d50",
    "xyz-d65",
    "display-p3-linear",
];
const POLAR: [&str; 4] = ["hsl", "hwb", "lch", "oklch"];
const HUE: [&str; 4] = ["shorter", "longer", "increasing", "decreasing"];

/// The argument values of a function named `name`, whitespace dropped.
fn arguments<'a>(value: &'a Value, name: &str) -> Option<Vec<&'a Value>> {
    match &value.value {
        crate::ComponentValue::Function { name: n, arguments } if n.eq_ignore_ascii_case(name) => {
            Some(arguments.iter().filter(|v| !v.is_whitespace()).collect())
        }
        _ => None,
    }
}

fn mix_percentage(value: &Value) -> Option<MixPercentage> {
    if let Some(Token::Percentage(n)) = value.token() {
        return (0.0..=100.0)
            .contains(&n.value)
            .then_some(MixPercentage::Value(n.value));
    }
    if crate::properties::math_function(value) {
        let calc = crate::Calc::parse_length_percentage(value)?;
        if calc.kind() != crate::CalcKind::Percentage {
            return None;
        }
        return Some(MixPercentage::Calc(calc.to_string()));
    }
    None
}

/// One `<font-palette>` value (a keyword, a dashed ident or a nested
/// `palette-mix()`).
fn palette_value(value: &Value) -> Option<FontPalette> {
    if let Some(args) = arguments(value, "palette-mix") {
        return palette_mix(&args).map(|m| FontPalette::Mix(Box::new(m)));
    }
    let name = ident(value)?;
    Some(match name.to_ascii_lowercase().as_str() {
        "normal" => FontPalette::Normal,
        "light" => FontPalette::Light,
        "dark" => FontPalette::Dark,
        _ if name.starts_with("--") => FontPalette::Named(name.to_owned()),
        _ => return None,
    })
}

fn palette_mix(args: &[&Value]) -> Option<PaletteMix> {
    let groups: Vec<&[&Value]> = args.split(|v| v.token() == Some(&Token::Comma)).collect();
    let mut groups = groups.as_slice();
    let mut method = None;
    if let Some(first) = groups
        .first()
        .filter(|first| first.first().is_some_and(|v| keyword(v, "in")))
    {
        let words: Vec<String> = first[1..]
            .iter()
            .map(|v| ident(v).map(str::to_ascii_lowercase))
            .collect::<Option<_>>()?;
        let space = words.first()?;
        let valid = match words.len() {
            1 => RECTANGULAR.contains(&space.as_str()) || POLAR.contains(&space.as_str()),
            3 => {
                POLAR.contains(&space.as_str())
                    && HUE.contains(&words[1].as_str())
                    && words[2] == "hue"
            }
            _ => false,
        };
        if !valid {
            return None;
        }
        let text = words.join(" ");
        method = (text != "oklab").then_some(text);
        groups = &groups[1..];
    }
    if groups.is_empty() {
        return None;
    }
    let mut items = Vec::new();
    for group in groups {
        let item = match group {
            [p] => (palette_value(p)?, None),
            [a, b] => match mix_percentage(a) {
                Some(pct) => (palette_value(b)?, Some(pct)),
                None => (palette_value(a)?, Some(mix_percentage(b)?)),
            },
            _ => return None,
        };
        items.push(item);
    }
    normalize(&mut items);
    Some(PaletteMix { method, items })
}

/// CSS Color 5 `color-mix()` serialization of the percentages: omitted
/// ones share what plain explicit ones leave of 100%, and when every
/// item then has the same share of exactly 100% they are all omitted.
/// Math functions are kept as written and stop the normalization.
fn normalize(items: &mut [(FontPalette, Option<MixPercentage>)]) {
    if items
        .iter()
        .any(|(_, p)| matches!(p, Some(MixPercentage::Calc(_))))
    {
        return;
    }
    let given: f64 = items
        .iter()
        .filter_map(|(_, p)| match p {
            Some(MixPercentage::Value(v)) => Some(*v),
            _ => None,
        })
        .sum();
    let missing = items.iter().filter(|(_, p)| p.is_none()).count();
    if missing == items.len() {
        return;
    }
    if missing > 0 {
        let share = ((100.0 - given) / missing as f64).max(0.0);
        for (_, p) in items.iter_mut() {
            if p.is_none() {
                *p = Some(MixPercentage::Value(share));
            }
        }
    }
    let even = 100.0 / items.len() as f64;
    if items
        .iter()
        .all(|(_, p)| matches!(p, Some(MixPercentage::Value(v)) if (v - even).abs() < 1e-9))
    {
        for (_, p) in items.iter_mut() {
            *p = None;
        }
    }
}

impl fmt::Display for FontPalette {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Normal => f.write_str("normal"),
            Self::Light => f.write_str("light"),
            Self::Dark => f.write_str("dark"),
            Self::Named(name) => crate::serialize::serialize_identifier(f, name),
            Self::Mix(mix) => write!(f, "{mix}"),
        }
    }
}

/// Entries split at commas, each without leading or trailing whitespace.
fn entries<'a, 'b>(parts: &'b [&'a Value]) -> Vec<&'b [&'a Value]> {
    parts.split(|v| v.token() == Some(&Token::Comma)).collect()
}

fn tag(value: &Value) -> Option<FontTag> {
    match value.token()? {
        Token::String(s) => FontTag::parse(s),
        _ => None,
    }
}

/// `font-variation-settings: normal | [ <opentype-tag> <number> ]#`. The
/// specified value keeps every setting; the last of an axis wins.
pub(crate) fn variation_settings(parts: &[&Value]) -> Option<PropertyValue> {
    if matches!(parts, [one] if keyword(one, "normal")) {
        return Some(PropertyValue::FontVariationSettings(Vec::new()));
    }
    let mut out: Vec<VariationSetting> = Vec::new();
    for entry in entries(parts) {
        let [t, n] = entry else {
            return None;
        };
        let setting = VariationSetting {
            tag: tag(t)?,
            value: number(n)?,
        };
        out.push(setting);
    }
    Some(PropertyValue::FontVariationSettings(out))
}

/// `font-feature-settings: normal | [ <opentype-tag> [ <integer [0,∞]> |
/// on | off ]? ]#`. Every setting is kept; the last of a feature wins.
pub(crate) fn feature_settings(parts: &[&Value]) -> Option<PropertyValue> {
    if matches!(parts, [one] if keyword(one, "normal")) {
        return Some(PropertyValue::FontFeatureSettings(Vec::new()));
    }
    let mut out: Vec<FeatureSetting> = Vec::new();
    for entry in entries(parts) {
        let (t, value) = match entry {
            [t] => (t, 1),
            [t, v] => {
                let value = if keyword(v, "on") {
                    1
                } else if keyword(v, "off") {
                    0
                } else {
                    u32::try_from(integer(v)?).ok()?
                };
                (t, value)
            }
            _ => return None,
        };
        let setting = FeatureSetting {
            tag: tag(t)?,
            value,
        };
        out.push(setting);
    }
    Some(PropertyValue::FontFeatureSettings(out))
}

/// `font-palette`.
pub(crate) fn palette(parts: &[&Value]) -> Option<PropertyValue> {
    let [one] = parts else {
        return None;
    };
    palette_value(one).map(PropertyValue::FontPalette)
}

pub(crate) fn write_variations(f: &mut fmt::Formatter<'_>, v: &[VariationSetting]) -> fmt::Result {
    if v.is_empty() {
        return f.write_str("normal");
    }
    for (i, s) in v.iter().enumerate() {
        if i > 0 {
            f.write_str(", ")?;
        }
        write!(f, "{} ", s.tag)?;
        write_number(f, s.value)?;
    }
    Ok(())
}

pub(crate) fn write_features(f: &mut fmt::Formatter<'_>, v: &[FeatureSetting]) -> fmt::Result {
    if v.is_empty() {
        return f.write_str("normal");
    }
    for (i, s) in v.iter().enumerate() {
        if i > 0 {
            f.write_str(", ")?;
        }
        write!(f, "{}", s.tag)?;
        if s.value != 1 {
            write!(f, " {}", s.value)?;
        }
    }
    Ok(())
}
