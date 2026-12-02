//! Color management, wide-gamut color spaces, HDR transfer functions, tone
//! mapping, gamut mapping, and bounded ICC v2/v4 profile parsing.
//!
//! All color conversions operate in safe Rust using IEEE 754 `f64` matrices
//! internally for numerical precision and return `f32` wide-gamut / HDR
//! [`RgbaF32`] pixels. Linear light is normalized so that SDR diffuse white
//! equals `1.0` (`203.0` nits per ITU-R BT.2408).

use crate::Srgba;
use std::{error::Error, fmt};

/// Diffuse SDR reference white luminance in cd/m² (nits), per ITU-R BT.2408.
pub const SDR_REFERENCE_WHITE_NITS: f32 = 203.0;

/// Peak luminance of SMPTE ST 2084 (PQ) in cd/m² (nits).
pub const PQ_MAX_NITS: f32 = 10_000.0;

/// Supported color spaces for wide-gamut and HDR color management.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ColorSpace {
    /// Standard sRGB (IEC 61966-2-1) with piecewise transfer function.
    Srgb,
    /// Linear-light sRGB (Rec. 709 / sRGB primaries, gamma 1.0).
    LinearSrgb,
    /// Display-P3 (DCI-P3 primaries, D65 white point, sRGB transfer function).
    DisplayP3,
    /// ITU-R BT.2020 SDR (Rec. 2020 primaries, D65 white point, BT.2020 OETF).
    Rec2020,
    /// ITU-R BT.2100 PQ (Rec. 2020 primaries, SMPTE ST 2084 transfer function).
    Rec2020Pq,
    /// ITU-R BT.2100 HLG (Rec. 2020 primaries, Hybrid Log-Gamma transfer function).
    Rec2020Hlg,
}

/// Wide-gamut / HDR pixel with straight-alpha floating-point channels.
///
/// Channels may exceed `[0.0, 1.0]` for extended-range HDR or out-of-gamut
/// intermediate values.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RgbaF32 {
    /// Red channel.
    pub r: f32,
    /// Green channel.
    pub g: f32,
    /// Blue channel.
    pub b: f32,
    /// Straight alpha channel (`0.0` transparent to `1.0` opaque).
    pub a: f32,
}

impl RgbaF32 {
    /// Construct a new wide-gamut / HDR pixel.
    pub const fn new(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self { r, g, b, a }
    }

    /// Construct an opaque wide-gamut / HDR pixel (`a = 1.0`).
    pub const fn rgb(r: f32, g: f32, b: f32) -> Self {
        Self { r, g, b, a: 1.0 }
    }

    /// Convert an 8-bit [`Srgba`] color into an [`RgbaF32`] in `[0.0, 1.0]`.
    pub fn from_srgba(c: Srgba) -> Self {
        Self {
            r: f32::from(c.r) / 255.0,
            g: f32::from(c.g) / 255.0,
            b: f32::from(c.b) / 255.0,
            a: f32::from(c.a) / 255.0,
        }
    }

    /// Quantize and clamp this pixel to 8-bit [`Srgba`]. Non-finite values map to `0`.
    pub fn to_srgba_clamped(self) -> Srgba {
        Srgba {
            r: quantize_u8(self.r),
            g: quantize_u8(self.g),
            b: quantize_u8(self.b),
            a: quantize_u8(self.a),
        }
    }

    /// Return the `[r, g, b]` channels as an array.
    pub const fn channels(self) -> [f32; 3] {
        [self.r, self.g, self.b]
    }
}

fn quantize_u8(v: f32) -> u8 {
    if !v.is_finite() {
        return 0;
    }
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

// ---------------------------------------------------------------------------
// Transfer functions (EOTF / OETF)
// ---------------------------------------------------------------------------

/// sRGB electro-optical transfer function (encoded sRGB -> linear light).
///
/// Sign-preserving for negative extended-range values.
pub fn srgb_eotf(v: f32) -> f32 {
    if !v.is_finite() {
        return 0.0;
    }
    let sign = if v < 0.0 { -1.0 } else { 1.0 };
    let abs = f64::from(v.abs());
    let linear = if abs <= 0.040_45 {
        abs / 12.92
    } else {
        ((abs + 0.055) / 1.055).powf(2.4)
    };
    (sign * linear) as f32
}

/// sRGB opto-electronic transfer function (linear light -> encoded sRGB).
///
/// Sign-preserving for negative extended-range values.
pub fn srgb_oetf(v: f32) -> f32 {
    if !v.is_finite() {
        return 0.0;
    }
    let sign = if v < 0.0 { -1.0 } else { 1.0 };
    let abs = f64::from(v.abs());
    let encoded = if abs <= 0.003_130_8 {
        abs * 12.92
    } else {
        1.055 * abs.powf(1.0 / 2.4) - 0.055
    };
    (sign * encoded) as f32
}

const BT2020_ALPHA: f64 = 1.099_296_826_809_44;
const BT2020_BETA: f64 = 0.018_053_968_510_807;

/// ITU-R BT.2020 electro-optical transfer function (encoded -> linear light).
///
/// Sign-preserving for negative extended-range values.
pub fn rec2020_eotf(v: f32) -> f32 {
    if !v.is_finite() {
        return 0.0;
    }
    let sign = if v < 0.0 { -1.0 } else { 1.0 };
    let abs = f64::from(v.abs());
    let linear = if abs < 4.5 * BT2020_BETA {
        abs / 4.5
    } else {
        ((abs + (BT2020_ALPHA - 1.0)) / BT2020_ALPHA).powf(1.0 / 0.45)
    };
    (sign * linear) as f32
}

/// ITU-R BT.2020 opto-electronic transfer function (linear light -> encoded).
///
/// Sign-preserving for negative extended-range values.
pub fn rec2020_oetf(v: f32) -> f32 {
    if !v.is_finite() {
        return 0.0;
    }
    let sign = if v < 0.0 { -1.0 } else { 1.0 };
    let abs = f64::from(v.abs());
    let encoded = if abs < BT2020_BETA {
        4.5 * abs
    } else {
        BT2020_ALPHA * abs.powf(0.45) - (BT2020_ALPHA - 1.0)
    };
    (sign * encoded) as f32
}

// SMPTE ST 2084 (PQ) exact rational constants.
const PQ_M1: f64 = 2610.0 / 16384.0;
const PQ_M2: f64 = (2523.0 / 4096.0) * 128.0;
const PQ_C1: f64 = 3424.0 / 4096.0;
const PQ_C2: f64 = (2413.0 / 4096.0) * 32.0;
const PQ_C3: f64 = (2392.0 / 4096.0) * 32.0;

/// SMPTE ST 2084 (PQ) EOTF: maps PQ electrical signal in `[0.0, 1.0]` to
/// normalized linear luminance in `[0.0, 1.0]` where `1.0` equals `10,000` nits.
pub fn pq_eotf(signal: f32) -> f32 {
    if !signal.is_finite() || signal <= 0.0 {
        return 0.0;
    }
    let e = f64::from(signal.min(1.0));
    let ep = e.powf(1.0 / PQ_M2);
    let num = (ep - PQ_C1).max(0.0);
    let den = (PQ_C2 - PQ_C3 * ep).max(f64::EPSILON);
    (num / den).powf(1.0 / PQ_M1) as f32
}

/// SMPTE ST 2084 (PQ) inverse EOTF: maps normalized linear luminance in
/// `[0.0, 1.0]` (where `1.0` equals `10,000` nits) to PQ signal in `[0.0, 1.0]`.
pub fn pq_inverse_eotf(linear: f32) -> f32 {
    if !linear.is_finite() || linear <= 0.0 {
        return 0.0;
    }
    let y = f64::from(linear.min(1.0));
    let ym = y.powf(PQ_M1);
    ((PQ_C1 + PQ_C2 * ym) / (1.0 + PQ_C3 * ym)).powf(PQ_M2) as f32
}

/// Convert PQ electrical signal `[0.0, 1.0]` to linear light normalized so that
/// SDR diffuse white (`203` nits) equals `1.0`.
pub fn pq_eotf_sdr_normalized(signal: f32) -> f32 {
    pq_eotf(signal) * (PQ_MAX_NITS / SDR_REFERENCE_WHITE_NITS)
}

/// Convert SDR-normalized linear light (`1.0` = `203` nits) to PQ electrical
/// signal `[0.0, 1.0]`.
pub fn pq_inverse_eotf_sdr_normalized(linear_sdr: f32) -> f32 {
    pq_inverse_eotf(linear_sdr * (SDR_REFERENCE_WHITE_NITS / PQ_MAX_NITS))
}

// ITU-R BT.2100 HLG constants.
const HLG_A: f64 = 0.178_832_77;
const HLG_B: f64 = 1.0 - 4.0 * HLG_A;
const HLG_C: f64 = 0.559_910_729_529_562; // 0.5 - a * ln(4 * a)

/// ITU-R BT.2100 HLG OETF: maps scene linear light in `[0.0, 1.0]` to HLG
/// signal in `[0.0, 1.0]`.
pub fn hlg_oetf(scene_linear: f32) -> f32 {
    if !scene_linear.is_finite() || scene_linear <= 0.0 {
        return 0.0;
    }
    let e = f64::from(scene_linear);
    let signal = if e <= 1.0 / 12.0 {
        (3.0 * e).sqrt()
    } else {
        HLG_A * (12.0 * e - HLG_B).ln() + HLG_C
    };
    signal as f32
}

/// ITU-R BT.2100 HLG inverse OETF: maps HLG signal in `[0.0, 1.0]` to scene
/// linear light in `[0.0, 1.0]`.
pub fn hlg_inverse_oetf(signal: f32) -> f32 {
    if !signal.is_finite() || signal <= 0.0 {
        return 0.0;
    }
    let ep = f64::from(signal);
    let e = if ep <= 0.5 {
        (ep * ep) / 3.0
    } else {
        (((ep - HLG_C) / HLG_A).exp() + HLG_B) / 12.0
    };
    e as f32
}

/// ITU-R BT.2100 HLG EOTF: maps HLG RGB signal `[0.0, 1.0]` to display linear
/// RGB using the HLG OOTF with `system_gamma` (nominal `1.2` for a `1000`-nit
/// display).
pub fn hlg_eotf(rgb: [f32; 3], system_gamma: f32) -> [f32; 3] {
    let scene = [
        f64::from(hlg_inverse_oetf(rgb[0])),
        f64::from(hlg_inverse_oetf(rgb[1])),
        f64::from(hlg_inverse_oetf(rgb[2])),
    ];
    let gamma = if system_gamma.is_finite() && system_gamma > 0.0 {
        f64::from(system_gamma)
    } else {
        1.2
    };
    let ys = 0.2627 * scene[0] + 0.6780 * scene[1] + 0.0593 * scene[2];
    if ys <= 0.0 {
        return [0.0, 0.0, 0.0];
    }
    let scale = ys.powf(gamma - 1.0);
    [
        (scene[0] * scale) as f32,
        (scene[1] * scale) as f32,
        (scene[2] * scale) as f32,
    ]
}

// ---------------------------------------------------------------------------
// 3x3 chromaticity conversion matrices (CIE 1931 XYZ D65)
// ---------------------------------------------------------------------------

/// Linear sRGB to CIE XYZ (D65) 3×3 matrix (IEC 61966-2-1 / CSS Color 4).
pub const SRGB_TO_XYZ_D65: [[f64; 3]; 3] = [
    [
        0.412_390_799_265_959_5,
        0.357_584_339_383_878,
        0.180_480_788_401_834_3,
    ],
    [
        0.212_639_005_871_510_36,
        0.715_168_678_767_756,
        0.072_192_315_360_733_71,
    ],
    [
        0.019_330_818_715_591_85,
        0.119_194_779_794_625_99,
        0.950_532_152_249_660_7,
    ],
];

/// CIE XYZ (D65) to linear sRGB 3×3 matrix.
pub const XYZ_D65_TO_SRGB: [[f64; 3]; 3] = [
    [
        3.240_969_941_904_521_3,
        -1.537_383_177_570_093_5,
        -0.498_610_760_293_003_3,
    ],
    [
        -0.969_243_636_280_879_8,
        1.875_967_501_507_720_6,
        0.041_555_057_407_175_61,
    ],
    [
        0.055_630_079_696_993_61,
        -0.203_976_958_888_976_57,
        1.056_971_514_242_878_6,
    ],
];

/// Linear Display-P3 to CIE XYZ (D65) 3×3 matrix (SMPTE EG 432-1 / CSS Color 4).
pub const DISPLAY_P3_TO_XYZ_D65: [[f64; 3]; 3] = [
    [
        0.486_570_948_648_216_2,
        0.265_667_693_169_093_06,
        0.198_217_285_234_362_5,
    ],
    [
        0.228_974_564_069_748_8,
        0.691_738_521_836_506_4,
        0.079_286_914_093_745,
    ],
    [0.0, 0.045_113_381_858_902_64, 1.043_944_368_900_976],
];

/// CIE XYZ (D65) to linear Display-P3 3×3 matrix.
pub const XYZ_D65_TO_DISPLAY_P3: [[f64; 3]; 3] = [
    [
        2.493_496_911_941_425,
        -0.931_383_617_919_123_9,
        -0.402_710_784_450_716_84,
    ],
    [
        -0.829_488_969_561_574_7,
        1.762_664_060_318_346_3,
        0.023_624_685_841_943_577,
    ],
    [
        0.035_845_830_243_784_47,
        -0.076_172_389_268_041_82,
        0.956_884_524_007_687_2,
    ],
];

/// Linear Rec. 2020 to CIE XYZ (D65) 3×3 matrix (ITU-R BT.2020 / CSS Color 4).
pub const REC2020_TO_XYZ_D65: [[f64; 3]; 3] = [
    [
        0.636_958_048_301_291_4,
        0.144_616_903_586_208_32,
        0.168_880_975_164_172_1,
    ],
    [
        0.262_700_212_011_267_1,
        0.677_998_071_518_870_8,
        0.059_301_716_469_861_96,
    ],
    [0.0, 0.028_072_693_049_087_428, 1.060_985_057_710_791],
];

/// CIE XYZ (D65) to linear Rec. 2020 3×3 matrix.
pub const XYZ_D65_TO_REC2020: [[f64; 3]; 3] = [
    [
        1.716_651_187_971_267_4,
        -0.355_670_783_776_392_33,
        -0.253_366_281_373_659_74,
    ],
    [
        -0.666_684_351_832_489_2,
        1.616_481_236_634_939_5,
        0.015_768_545_813_911_13,
    ],
    [
        0.017_639_857_445_310_783,
        -0.042_770_613_257_808_524,
        0.942_103_121_235_473_8,
    ],
];

/// Multiply a 3×3 matrix by a 3-element vector.
pub fn mat3_mul(m: &[[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

fn to_linear(rgb: [f32; 3], space: ColorSpace) -> [f64; 3] {
    match space {
        ColorSpace::Srgb | ColorSpace::DisplayP3 => [
            f64::from(srgb_eotf(rgb[0])),
            f64::from(srgb_eotf(rgb[1])),
            f64::from(srgb_eotf(rgb[2])),
        ],
        ColorSpace::LinearSrgb => [f64::from(rgb[0]), f64::from(rgb[1]), f64::from(rgb[2])],
        ColorSpace::Rec2020 => [
            f64::from(rec2020_eotf(rgb[0])),
            f64::from(rec2020_eotf(rgb[1])),
            f64::from(rec2020_eotf(rgb[2])),
        ],
        ColorSpace::Rec2020Pq => [
            f64::from(pq_eotf_sdr_normalized(rgb[0])),
            f64::from(pq_eotf_sdr_normalized(rgb[1])),
            f64::from(pq_eotf_sdr_normalized(rgb[2])),
        ],
        ColorSpace::Rec2020Hlg => [
            f64::from(hlg_inverse_oetf(rgb[0])),
            f64::from(hlg_inverse_oetf(rgb[1])),
            f64::from(hlg_inverse_oetf(rgb[2])),
        ],
    }
}

fn from_linear(linear: [f64; 3], space: ColorSpace) -> [f32; 3] {
    let f = [linear[0] as f32, linear[1] as f32, linear[2] as f32];
    match space {
        ColorSpace::Srgb | ColorSpace::DisplayP3 => {
            [srgb_oetf(f[0]), srgb_oetf(f[1]), srgb_oetf(f[2])]
        }
        ColorSpace::LinearSrgb => f,
        ColorSpace::Rec2020 => [rec2020_oetf(f[0]), rec2020_oetf(f[1]), rec2020_oetf(f[2])],
        ColorSpace::Rec2020Pq => [
            pq_inverse_eotf_sdr_normalized(f[0]),
            pq_inverse_eotf_sdr_normalized(f[1]),
            pq_inverse_eotf_sdr_normalized(f[2]),
        ],
        ColorSpace::Rec2020Hlg => [hlg_oetf(f[0]), hlg_oetf(f[1]), hlg_oetf(f[2])],
    }
}

fn primaries_to_xyz_matrix(space: ColorSpace) -> &'static [[f64; 3]; 3] {
    match space {
        ColorSpace::Srgb | ColorSpace::LinearSrgb => &SRGB_TO_XYZ_D65,
        ColorSpace::DisplayP3 => &DISPLAY_P3_TO_XYZ_D65,
        ColorSpace::Rec2020 | ColorSpace::Rec2020Pq | ColorSpace::Rec2020Hlg => &REC2020_TO_XYZ_D65,
    }
}

fn xyz_to_primaries_matrix(space: ColorSpace) -> &'static [[f64; 3]; 3] {
    match space {
        ColorSpace::Srgb | ColorSpace::LinearSrgb => &XYZ_D65_TO_SRGB,
        ColorSpace::DisplayP3 => &XYZ_D65_TO_DISPLAY_P3,
        ColorSpace::Rec2020 | ColorSpace::Rec2020Pq | ColorSpace::Rec2020Hlg => &XYZ_D65_TO_REC2020,
    }
}

fn same_primaries(a: ColorSpace, b: ColorSpace) -> bool {
    matches!(
        (a, b),
        (
            ColorSpace::Srgb | ColorSpace::LinearSrgb,
            ColorSpace::Srgb | ColorSpace::LinearSrgb
        ) | (ColorSpace::DisplayP3, ColorSpace::DisplayP3)
            | (
                ColorSpace::Rec2020 | ColorSpace::Rec2020Pq | ColorSpace::Rec2020Hlg,
                ColorSpace::Rec2020 | ColorSpace::Rec2020Pq | ColorSpace::Rec2020Hlg
            )
    )
}

/// Convert a pixel from `src` [`ColorSpace`] to `dst` [`ColorSpace`],
/// preserving straight alpha and extended-range values.
pub fn convert_color(pixel: RgbaF32, src: ColorSpace, dst: ColorSpace) -> RgbaF32 {
    if src == dst {
        return pixel;
    }
    let linear_src = to_linear(pixel.channels(), src);
    let linear_dst = if same_primaries(src, dst) {
        linear_src
    } else {
        let xyz = mat3_mul(primaries_to_xyz_matrix(src), linear_src);
        mat3_mul(xyz_to_primaries_matrix(dst), xyz)
    };
    let encoded = from_linear(linear_dst, dst);
    RgbaF32::new(encoded[0], encoded[1], encoded[2], pixel.a)
}

// ---------------------------------------------------------------------------
// Gamut mapping
// ---------------------------------------------------------------------------

/// Strategy for mapping out-of-gamut RGB values into `[0.0, 1.0]`.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum GamutMapMethod {
    /// Hard per-channel clamp to `[0.0, 1.0]`.
    Clip,
    /// Luminance-preserving desaturation toward the achromatic axis until all
    /// channels lie within `[0.0, 1.0]`.
    SoftClip,
}

/// Clamp each channel of `pixel` to `[0.0, 1.0]`. Non-finite values map to `0.0`.
pub fn clip(pixel: RgbaF32) -> RgbaF32 {
    let c = |v: f32| {
        if v.is_finite() {
            v.clamp(0.0, 1.0)
        } else {
            0.0
        }
    };
    RgbaF32::new(c(pixel.r), c(pixel.g), c(pixel.b), c(pixel.a))
}

/// Luminance-preserving soft gamut clip into `[0.0, 1.0]`.
///
/// Computes the pixel's Rec. 709 / sRGB luminance `Y` and desaturates toward
/// `(Y, Y, Y)` by the minimum factor required to bring all channels inside
/// `[0.0, 1.0]`, preserving luminance whenever `0.0 <= Y <= 1.0`.
pub fn soft_clip(pixel: RgbaF32) -> RgbaF32 {
    let a = if pixel.a.is_finite() {
        pixel.a.clamp(0.0, 1.0)
    } else {
        0.0
    };
    if !pixel.r.is_finite() || !pixel.g.is_finite() || !pixel.b.is_finite() {
        return RgbaF32::new(0.0, 0.0, 0.0, a);
    }
    let rgb = [f64::from(pixel.r), f64::from(pixel.g), f64::from(pixel.b)];
    let min_c = rgb[0].min(rgb[1]).min(rgb[2]);
    let max_c = rgb[0].max(rgb[1]).max(rgb[2]);
    if min_c >= 0.0 && max_c <= 1.0 {
        return RgbaF32::new(pixel.r, pixel.g, pixel.b, a);
    }
    let luma = 0.212_639_005_871_510_36 * rgb[0]
        + 0.715_168_678_767_756 * rgb[1]
        + 0.072_192_315_360_733_71 * rgb[2];
    if luma <= 0.0 {
        return RgbaF32::new(0.0, 0.0, 0.0, a);
    }
    if luma >= 1.0 {
        return RgbaF32::new(1.0, 1.0, 1.0, a);
    }
    let mut t = 1.0f64;
    for &c in &rgb {
        if c < 0.0 {
            let denom = luma - c;
            if denom > 0.0 {
                t = t.min(luma / denom);
            }
        } else if c > 1.0 {
            let denom = c - luma;
            if denom > 0.0 {
                t = t.min((1.0 - luma) / denom);
            }
        }
    }
    let t = t.clamp(0.0, 1.0);
    RgbaF32::new(
        (luma + t * (rgb[0] - luma)).clamp(0.0, 1.0) as f32,
        (luma + t * (rgb[1] - luma)).clamp(0.0, 1.0) as f32,
        (luma + t * (rgb[2] - luma)).clamp(0.0, 1.0) as f32,
        a,
    )
}

/// Apply the selected [`GamutMapMethod`] to `pixel`.
pub fn gamut_map(pixel: RgbaF32, method: GamutMapMethod) -> RgbaF32 {
    match method {
        GamutMapMethod::Clip => clip(pixel),
        GamutMapMethod::SoftClip => soft_clip(pixel),
    }
}

// ---------------------------------------------------------------------------
// HDR tone mapping
// ---------------------------------------------------------------------------

/// HDR-to-SDR tone mapping operator.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ToneMapOperator {
    /// Extended Reinhard luminance tone mapping with white-point normalization.
    Reinhard,
    /// ACES filmic approximation (Narkowicz).
    AcesFilmic,
    /// John Hable (Uncharted 2) filmic tone mapping with white-point scaling.
    Hable,
}

/// Configuration for HDR-to-SDR tone mapping.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ToneMapConfig {
    /// Selected tone mapping operator.
    pub operator: ToneMapOperator,
    /// Maximum content light level (MaxCLL) in nits (e.g. `1000.0`).
    pub max_content_light_level: f32,
    /// Target SDR display peak luminance in nits (default `203.0`).
    pub target_peak_nits: f32,
}

impl Default for ToneMapConfig {
    fn default() -> Self {
        Self {
            operator: ToneMapOperator::AcesFilmic,
            max_content_light_level: 1_000.0,
            target_peak_nits: SDR_REFERENCE_WHITE_NITS,
        }
    }
}

fn hable_partial(x: f64) -> f64 {
    const A: f64 = 0.15;
    const B: f64 = 0.50;
    const C: f64 = 0.10;
    const D: f64 = 0.20;
    const E: f64 = 0.02;
    const F: f64 = 0.30;
    ((x * (A * x + C * B) + D * E) / (x * (A * x + B) + D * F)) - E / F
}

fn aces_channel(x: f64) -> f64 {
    let x = x.max(0.0);
    let num = x * (2.51 * x + 0.03);
    let den = x * (2.43 * x + 0.59) + 0.14;
    (num / den).clamp(0.0, 1.0)
}

/// Tone-map a linear extended-range HDR pixel into linear SDR `[0.0, 1.0]`.
///
/// Negative or non-finite channels are clamped to `0.0`; alpha is clamped to
/// `[0.0, 1.0]`.
pub fn tone_map(pixel: RgbaF32, config: ToneMapConfig) -> RgbaF32 {
    let a = if pixel.a.is_finite() {
        pixel.a.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let clean = |v: f32| {
        if v.is_finite() && v > 0.0 {
            f64::from(v)
        } else {
            0.0
        }
    };
    let rgb = [clean(pixel.r), clean(pixel.g), clean(pixel.b)];

    let target = if config.target_peak_nits.is_finite() && config.target_peak_nits > 0.0 {
        f64::from(config.target_peak_nits)
    } else {
        f64::from(SDR_REFERENCE_WHITE_NITS)
    };
    let max_cll = if config.max_content_light_level.is_finite()
        && config.max_content_light_level > target as f32
    {
        f64::from(config.max_content_light_level)
    } else {
        target
    };
    let white_point = (max_cll / target).max(1.0);

    let out = match config.operator {
        ToneMapOperator::Reinhard => {
            let luma = 0.212_639_005_871_510_36 * rgb[0]
                + 0.715_168_678_767_756 * rgb[1]
                + 0.072_192_315_360_733_71 * rgb[2];
            if luma <= 0.0 {
                [0.0, 0.0, 0.0]
            } else {
                let lw2 = white_point * white_point;
                let mapped_luma = (luma * (1.0 + luma / lw2)) / (1.0 + luma);
                let scale = mapped_luma / luma;
                [
                    (rgb[0] * scale).clamp(0.0, 1.0),
                    (rgb[1] * scale).clamp(0.0, 1.0),
                    (rgb[2] * scale).clamp(0.0, 1.0),
                ]
            }
        }
        ToneMapOperator::AcesFilmic => {
            // Scale exposure softly when content headroom exceeds SDR.
            let exposure = (target / max_cll).sqrt().clamp(0.25, 1.0);
            [
                aces_channel(rgb[0] * exposure),
                aces_channel(rgb[1] * exposure),
                aces_channel(rgb[2] * exposure),
            ]
        }
        ToneMapOperator::Hable => {
            let denom = hable_partial(white_point).max(f64::EPSILON);
            [
                (hable_partial(rgb[0]) / denom).clamp(0.0, 1.0),
                (hable_partial(rgb[1]) / denom).clamp(0.0, 1.0),
                (hable_partial(rgb[2]) / denom).clamp(0.0, 1.0),
            ]
        }
    };

    RgbaF32::new(out[0] as f32, out[1] as f32, out[2] as f32, a)
}

// ---------------------------------------------------------------------------
// Bounded safe-Rust ICC v2/v4 profile parser
// ---------------------------------------------------------------------------

/// Maximum number of tags accepted in a single ICC profile.
pub const MAX_ICC_TAGS: usize = 256;

/// ICC rendering intent from the 128-byte profile header.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum IccRenderingIntent {
    /// Perceptual (0).
    Perceptual,
    /// Media-relative colorimetric (1).
    RelativeColorimetric,
    /// Saturation (2).
    Saturation,
    /// ICC-absolute colorimetric (3).
    AbsoluteColorimetric,
}

/// ICC XYZ tristimulus value decoded from s15Fixed16Number components.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct IccXyz {
    /// X tristimulus component.
    pub x: f64,
    /// Y tristimulus component.
    pub y: f64,
    /// Z tristimulus component.
    pub z: f64,
}

/// Errors produced by [`IccProfile::parse`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IccError {
    /// Input exceeds caller's `max_bytes` budget or `MAX_ICC_TAGS`.
    ExceedsLimit,
    /// Input is shorter than the 128-byte header or declared tag/profile size.
    Truncated,
    /// Header signature (`acsp`), version, size, or rendering intent is invalid.
    InvalidHeader,
    /// Tag table entry has out-of-bounds offset/size or invalid tag payload.
    InvalidTag,
}

impl fmt::Display for IccError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::ExceedsLimit => "ICC profile exceeds size or tag count limit",
            Self::Truncated => "ICC profile is truncated",
            Self::InvalidHeader => "ICC profile header is invalid",
            Self::InvalidTag => "ICC profile tag table or tag payload is invalid",
        })
    }
}

impl Error for IccError {}

/// Parsed ICC v2/v4 profile metadata and chromaticity tags.
#[derive(Clone, Debug, PartialEq)]
pub struct IccProfile {
    /// Declared profile size in bytes.
    pub profile_size: u32,
    /// ICC major version (`2` or `4`).
    pub version_major: u8,
    /// ICC minor version (0..=15).
    pub version_minor: u8,
    /// ICC bugfix version (0..=15).
    pub version_bugfix: u8,
    /// Data color space signature (for example `b"RGB "`).
    pub color_space: [u8; 4],
    /// Profile Connection Space signature (for example `b"XYZ "` or `b"Lab "`).
    pub pcs: [u8; 4],
    /// Header rendering intent.
    pub rendering_intent: IccRenderingIntent,
    /// Red matrix column (`rXYZ`), if present.
    pub red_xyz: Option<IccXyz>,
    /// Green matrix column (`gXYZ`), if present.
    pub green_xyz: Option<IccXyz>,
    /// Blue matrix column (`bXYZ`), if present.
    pub blue_xyz: Option<IccXyz>,
    /// Media white point (`wtpt`), if present.
    pub white_point: Option<IccXyz>,
    /// Profile description (`desc`), if present.
    pub description: Option<String>,
}

impl IccProfile {
    /// Parse an ICC v2/v4 profile from `bytes`, enforcing `max_bytes` and
    /// checked bounds on all header fields and tag table offsets.
    pub fn parse(bytes: &[u8], max_bytes: usize) -> Result<Self, IccError> {
        if bytes.len() > max_bytes {
            return Err(IccError::ExceedsLimit);
        }
        if bytes.len() < 128 {
            return Err(IccError::Truncated);
        }

        let profile_size = read_u32_be(bytes, 0).ok_or(IccError::Truncated)?;
        let declared = profile_size as usize;
        if declared < 128 || declared > max_bytes {
            return Err(IccError::InvalidHeader);
        }
        if declared > bytes.len() {
            return Err(IccError::Truncated);
        }

        // Magic signature at bytes 36..40 must be "acsp".
        if bytes.get(36..40) != Some(b"acsp".as_slice()) {
            return Err(IccError::InvalidHeader);
        }

        let version_major = bytes[8];
        let version_minor = bytes[9] >> 4;
        let version_bugfix = bytes[9] & 0x0f;
        if version_major != 2 && version_major != 4 {
            return Err(IccError::InvalidHeader);
        }

        let color_space = [bytes[16], bytes[17], bytes[18], bytes[19]];
        let pcs = [bytes[20], bytes[21], bytes[22], bytes[23]];

        let intent_raw = read_u32_be(bytes, 64).ok_or(IccError::Truncated)?;
        let rendering_intent = match intent_raw {
            0 => IccRenderingIntent::Perceptual,
            1 => IccRenderingIntent::RelativeColorimetric,
            2 => IccRenderingIntent::Saturation,
            3 => IccRenderingIntent::AbsoluteColorimetric,
            _ => return Err(IccError::InvalidHeader),
        };

        let profile_slice = &bytes[..declared];
        let mut red_xyz = None;
        let mut green_xyz = None;
        let mut blue_xyz = None;
        let mut white_point = None;
        let mut description = None;

        if declared >= 132 {
            let tag_count = read_u32_be(profile_slice, 128).ok_or(IccError::Truncated)? as usize;
            if tag_count > MAX_ICC_TAGS {
                return Err(IccError::ExceedsLimit);
            }
            let table_bytes = tag_count.checked_mul(12).ok_or(IccError::InvalidTag)?;
            let table_end = 132usize
                .checked_add(table_bytes)
                .ok_or(IccError::InvalidTag)?;
            if table_end > declared {
                return Err(IccError::Truncated);
            }

            for i in 0..tag_count {
                let entry_off = 132 + i * 12;
                let sig = [
                    profile_slice[entry_off],
                    profile_slice[entry_off + 1],
                    profile_slice[entry_off + 2],
                    profile_slice[entry_off + 3],
                ];
                let tag_offset =
                    read_u32_be(profile_slice, entry_off + 4).ok_or(IccError::InvalidTag)? as usize;
                let tag_size =
                    read_u32_be(profile_slice, entry_off + 8).ok_or(IccError::InvalidTag)? as usize;
                if tag_offset < 128 {
                    return Err(IccError::InvalidTag);
                }
                let tag_end = tag_offset
                    .checked_add(tag_size)
                    .ok_or(IccError::InvalidTag)?;
                if tag_end > declared {
                    return Err(IccError::InvalidTag);
                }
                let payload = &profile_slice[tag_offset..tag_end];

                match &sig {
                    b"rXYZ" => red_xyz = Some(parse_xyz_tag(payload)?),
                    b"gXYZ" => green_xyz = Some(parse_xyz_tag(payload)?),
                    b"bXYZ" => blue_xyz = Some(parse_xyz_tag(payload)?),
                    b"wtpt" => white_point = Some(parse_xyz_tag(payload)?),
                    b"desc" => description = Some(parse_desc_tag(payload)?),
                    _ => {}
                }
            }
        }

        Ok(Self {
            profile_size,
            version_major,
            version_minor,
            version_bugfix,
            color_space,
            pcs,
            rendering_intent,
            red_xyz,
            green_xyz,
            blue_xyz,
            white_point,
            description,
        })
    }

    /// Return the 3×3 RGB-to-XYZ matrix formed by `rXYZ`, `gXYZ`, and `bXYZ`,
    /// if all three matrix column tags are present.
    pub fn to_xyz_matrix(&self) -> Option<[[f64; 3]; 3]> {
        let r = self.red_xyz?;
        let g = self.green_xyz?;
        let b = self.blue_xyz?;
        Some([[r.x, g.x, b.x], [r.y, g.y, b.y], [r.z, g.z, b.z]])
    }
}

fn read_u32_be(bytes: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let slice = bytes.get(offset..end)?;
    Some(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_s15_fixed16(bytes: &[u8], offset: usize) -> Option<f64> {
    let end = offset.checked_add(4)?;
    let slice = bytes.get(offset..end)?;
    let raw = i32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]);
    Some(f64::from(raw) / 65_536.0)
}

fn parse_xyz_tag(payload: &[u8]) -> Result<IccXyz, IccError> {
    if payload.len() < 20 || payload.get(0..4) != Some(b"XYZ ".as_slice()) {
        return Err(IccError::InvalidTag);
    }
    let x = read_s15_fixed16(payload, 8).ok_or(IccError::InvalidTag)?;
    let y = read_s15_fixed16(payload, 12).ok_or(IccError::InvalidTag)?;
    let z = read_s15_fixed16(payload, 16).ok_or(IccError::InvalidTag)?;
    Ok(IccXyz { x, y, z })
}

fn parse_desc_tag(payload: &[u8]) -> Result<String, IccError> {
    if payload.len() < 12 {
        return Err(IccError::InvalidTag);
    }
    let tag_type = &payload[0..4];
    if tag_type == b"desc" {
        let ascii_len = read_u32_be(payload, 8).ok_or(IccError::InvalidTag)? as usize;
        let end = 12usize.checked_add(ascii_len).ok_or(IccError::InvalidTag)?;
        if end > payload.len() {
            return Err(IccError::Truncated);
        }
        let raw = &payload[12..end];
        let trimmed = match raw.iter().position(|&b| b == 0) {
            Some(pos) => &raw[..pos],
            None => raw,
        };
        Ok(String::from_utf8_lossy(trimmed).into_owned())
    } else if tag_type == b"mluc" {
        if payload.len() < 16 {
            return Err(IccError::InvalidTag);
        }
        let record_count = read_u32_be(payload, 8).ok_or(IccError::InvalidTag)? as usize;
        let record_size = read_u32_be(payload, 12).ok_or(IccError::InvalidTag)? as usize;
        if record_count == 0 {
            return Ok(String::new());
        }
        if record_size < 12 {
            return Err(IccError::InvalidTag);
        }
        let first_end = 16usize
            .checked_add(record_size)
            .ok_or(IccError::InvalidTag)?;
        if first_end > payload.len() {
            return Err(IccError::Truncated);
        }
        // Record layout: 2-byte lang, 2-byte country, 4-byte length, 4-byte offset.
        let str_len = read_u32_be(payload, 20).ok_or(IccError::InvalidTag)? as usize;
        let str_off = read_u32_be(payload, 24).ok_or(IccError::InvalidTag)? as usize;
        let str_end = str_off.checked_add(str_len).ok_or(IccError::InvalidTag)?;
        if str_end > payload.len() || str_len % 2 != 0 {
            return Err(IccError::InvalidTag);
        }
        let utf16_iter = payload[str_off..str_end]
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]));
        let decoded: String = char::decode_utf16(utf16_iter)
            .map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER))
            .collect();
        Ok(decoded)
    } else {
        Err(IccError::InvalidTag)
    }
}
