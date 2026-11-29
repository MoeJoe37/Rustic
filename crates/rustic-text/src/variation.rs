//! Font variations (OpenType `fvar`/`avar`, CSS Fonts 4 §7.2 and §7.3):
//! the axes a variable face offers, the request a style makes of them and
//! the normalized coordinates of the resulting instance.

use std::sync::Arc;

use skrifa::{FontRef, MetadataProvider};

/// One variation axis of a face, in user (design) units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VariationAxis {
    /// The axis tag, such as `wght`.
    pub tag: [u8; 4],
    /// Smallest value.
    pub min: f32,
    /// Default value.
    pub default: f32,
    /// Largest value.
    pub max: f32,
}

/// One explicit axis setting (`font-variation-settings`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AxisSetting {
    /// The axis tag.
    pub tag: [u8; 4],
    /// The value in user units; clamped to the axis range when applied.
    pub value: f32,
}

/// One OpenType feature setting (`font-feature-settings`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FeatureSetting {
    /// The feature tag.
    pub tag: [u8; 4],
    /// Its value; 0 turns the feature off.
    pub value: u32,
}

/// What a style asks of a variable face (CSS Fonts 4 §7.2, font feature
/// and variation resolution): the axes that `font-weight`, `font-stretch`,
/// `font-style` and `font-optical-sizing` set, then the explicit settings,
/// which win. `None` leaves an axis at its default.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Variations<'a> {
    /// `wght`, from `font-weight`.
    pub weight: Option<f64>,
    /// `wdth`, from `font-stretch` (percent).
    pub stretch: Option<f64>,
    /// `ital` = 1 for `font-style: italic`.
    pub italic: bool,
    /// `slnt` = minus this angle in degrees, for `font-style: oblique`.
    pub oblique: Option<f64>,
    /// `opsz`, from the font size in CSS pixels (`font-optical-sizing: auto`).
    pub optical_size: Option<f64>,
    /// `font-variation-settings`, applied last.
    pub settings: &'a [AxisSetting],
}

/// The normalized coordinates of one instance of a face, as 2.14 fixed
/// point bits per axis in `fvar` order. The default instance has none.
#[derive(Clone, Debug, Default, Eq, Hash, PartialEq)]
pub struct Coords(Option<Arc<[i16]>>);

impl Coords {
    /// The default instance.
    pub const DEFAULT: Self = Self(None);

    /// Coordinates from 2.14 bits; all zero (or none) is the default.
    pub fn new(bits: &[i16]) -> Self {
        if bits.iter().all(|&b| b == 0) {
            Self(None)
        } else {
            Self(Some(bits.into()))
        }
    }

    /// Whether this is the default instance.
    pub fn is_default(&self) -> bool {
        self.0.is_none()
    }

    /// The 2.14 bits per axis (empty for the default instance).
    pub fn bits(&self) -> &[i16] {
        self.0.as_deref().unwrap_or(&[])
    }

    /// The coordinates as skrifa's normalized values.
    pub(crate) fn normalized(&self) -> Vec<skrifa::instance::NormalizedCoord> {
        self.bits()
            .iter()
            .map(|&b| skrifa::instance::NormalizedCoord::from_bits(b))
            .collect()
    }
}

/// Axes of the font in `data`; none when it is not variable or its `fvar`
/// cannot be read. At most 64 axes are kept.
pub(crate) fn axes(data: &[u8]) -> Arc<[VariationAxis]> {
    let Ok(font) = FontRef::new(data) else {
        return Arc::from([]);
    };
    font.axes()
        .iter()
        .take(64)
        .filter(|a| a.min_value().is_finite() && a.max_value().is_finite())
        .map(|a| VariationAxis {
            tag: a.tag().to_be_bytes(),
            min: a.min_value(),
            default: a.default_value(),
            max: a.max_value(),
        })
        .collect()
}

/// The user-space settings a request makes of `axes`, automatic axes
/// first (clamped to `weight`/`stretch` ranges when the face has them),
/// explicit settings after them.
pub(crate) fn settings(
    axes: &[VariationAxis],
    request: &Variations<'_>,
    weight: Option<(f64, f64)>,
    stretch: Option<(f64, f64)>,
) -> Vec<([u8; 4], f32)> {
    let has = |tag: &[u8; 4]| axes.iter().any(|a| &a.tag == tag);
    let mut out = Vec::new();
    let clamp = |v: f64, range: Option<(f64, f64)>| match range {
        Some((lo, hi)) => v.clamp(lo, hi),
        None => v,
    };
    if let Some(w) = request.weight
        && has(b"wght")
    {
        out.push((*b"wght", clamp(w, weight) as f32));
    }
    if let Some(s) = request.stretch
        && has(b"wdth")
    {
        out.push((*b"wdth", clamp(s, stretch) as f32));
    }
    if request.italic && has(b"ital") {
        out.push((*b"ital", 1.0));
    }
    if let Some(angle) = request.oblique
        && has(b"slnt")
    {
        out.push((*b"slnt", -angle as f32));
    }
    if let Some(size) = request.optical_size
        && has(b"opsz")
    {
        out.push((*b"opsz", size as f32));
    }
    out.extend(
        request
            .settings
            .iter()
            .filter(|s| s.value.is_finite())
            .map(|s| (s.tag, s.value)),
    );
    out
}

/// Normalized coordinates of `settings` for the font in `data`.
pub(crate) fn coords(data: &[u8], settings: &[([u8; 4], f32)]) -> Coords {
    let Ok(font) = FontRef::new(data) else {
        return Coords::DEFAULT;
    };
    let location = font.axes().location(
        settings
            .iter()
            .map(|(tag, value)| (skrifa::Tag::new(tag), *value)),
    );
    let bits: Vec<i16> = location.coords().iter().map(|c| c.to_bits()).collect();
    Coords::new(&bits)
}
