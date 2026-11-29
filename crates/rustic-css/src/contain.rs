//! CSS Containment 2: `contain`, `content-visibility` and
//! `contain-intrinsic-width`/`-height` (with the `contain-intrinsic-size`
//! shorthand).

use std::fmt;

use crate::properties::{PropertyValue, ident, keyword, keywords, length};
use crate::{LengthPercentage, LengthPercentageOrAuto, Value};

/// `contain`: the containment types that apply (`none` when all are off).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Containment {
    /// Size containment (`size`).
    pub size: bool,
    /// Inline-size containment (`inline-size`).
    pub inline_size: bool,
    /// Layout containment (`layout`).
    pub layout: bool,
    /// Style containment (`style`).
    pub style: bool,
    /// Paint containment (`paint`).
    pub paint: bool,
    /// Written as `strict` or `content` (serialization only).
    pub named: bool,
}

impl Containment {
    /// `strict`: size, layout, style and paint.
    pub const STRICT: Self = Self {
        size: true,
        inline_size: false,
        layout: true,
        style: true,
        paint: true,
        named: true,
    };
    /// `content`: layout, style and paint.
    pub const CONTENT: Self = Self {
        size: false,
        inline_size: false,
        layout: true,
        style: true,
        paint: true,
        named: true,
    };

    /// Whether no containment applies.
    pub fn is_none(self) -> bool {
        !(self.size || self.inline_size || self.layout || self.style || self.paint)
    }

    /// Both types, as `content-visibility: hidden` (or an off-screen `auto`)
    /// adds them (CSS Containment 2 §4).
    pub fn union(self, other: Self) -> Self {
        Self {
            size: self.size || other.size,
            inline_size: self.inline_size || other.inline_size,
            layout: self.layout || other.layout,
            style: self.style || other.style,
            paint: self.paint || other.paint,
            named: false,
        }
    }
}

impl fmt::Display for Containment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.named && *self == Self::STRICT {
            return f.write_str("strict");
        }
        if self.named && *self == Self::CONTENT {
            return f.write_str("content");
        }
        let names: Vec<&str> = [
            (self.size, "size"),
            (self.inline_size, "inline-size"),
            (self.layout, "layout"),
            (self.style, "style"),
            (self.paint, "paint"),
        ]
        .iter()
        .filter(|(on, _)| *on)
        .map(|(_, name)| *name)
        .collect();
        if names.is_empty() {
            f.write_str("none")
        } else {
            f.write_str(&names.join(" "))
        }
    }
}

keywords! {
    /// `content-visibility` values.
    ContentVisibility {
        Visible => "visible",
        Auto => "auto",
        Hidden => "hidden",
    }
}

/// `contain`: `none | strict | content | [ [size | inline-size] || layout
/// || style || paint ]`.
pub(crate) fn contain(parts: &[&Value]) -> Option<PropertyValue> {
    let names: Vec<String> = parts
        .iter()
        .map(|v| ident(v).map(str::to_ascii_lowercase))
        .collect::<Option<_>>()?;
    let value = match names.as_slice() {
        [one] if one == "none" => Containment::default(),
        [one] if one == "strict" => Containment::STRICT,
        [one] if one == "content" => Containment::CONTENT,
        [] => return None,
        names => {
            let mut c = Containment::default();
            for name in names {
                let flag = match name.as_str() {
                    "size" if !c.inline_size => &mut c.size,
                    "inline-size" if !c.size => &mut c.inline_size,
                    "layout" => &mut c.layout,
                    "style" => &mut c.style,
                    "paint" => &mut c.paint,
                    _ => return None,
                };
                if std::mem::replace(flag, true) {
                    return None;
                }
            }
            c
        }
    };
    Some(PropertyValue::Contain(value))
}

/// One `contain-intrinsic-*` value: `none`, `<length [0,∞]>` or `auto
/// <length [0,∞]>`. The value is stored as `auto | <length>`, with `auto`
/// for `none`, so it serializes as `auto`, which this parser also accepts
/// for `none` (TD-225). The `auto` keyword's remembered size is not kept:
/// `auto <length>` computes to the length.
pub(crate) fn intrinsic(parts: &[&Value]) -> Option<PropertyValue> {
    let len = |v: &Value| {
        let l = length(v)?;
        (l.value >= 0.0).then_some(LengthPercentageOrAuto::LengthPercentage(
            LengthPercentage::Length(l),
        ))
    };
    let value = match parts {
        [one] if keyword(one, "none") || keyword(one, "auto") => LengthPercentageOrAuto::Auto,
        [one] => len(one)?,
        [auto, l] if keyword(auto, "auto") => len(l)?,
        _ => return None,
    };
    Some(PropertyValue::LengthPercentageOrAuto(value))
}

/// `contain-intrinsic-size`: one or two `contain-intrinsic-*` values
/// (width, then height; one sets both).
pub(crate) fn intrinsic_size(parts: &[&Value]) -> Option<Vec<PropertyValue>> {
    // Split into values: `auto` binds to the length after it.
    let mut values: Vec<&[&Value]> = Vec::new();
    let mut i = 0;
    while i < parts.len() {
        let take = if keyword(parts[i], "auto") { 2 } else { 1 };
        values.push(parts.get(i..i + take)?);
        i += take;
    }
    match values.as_slice() {
        [both] => {
            let v = intrinsic(both)?;
            Some(vec![v.clone(), v])
        }
        [w, h] => Some(vec![intrinsic(w)?, intrinsic(h)?]),
        _ => None,
    }
}
