//! Unicode script classification and per-OS system font fallback tables.
//!
//! When a requested font family lacks a glyph for a code point (`glyph_id == 0`),
//! shaping classifies the character into a [`FallbackScript`] and walks the
//! ordered [`system_fallback_families`] for the active [`FontPlatform`] before
//! scanning any remaining installed faces in [`crate::FontDatabase`].

use crate::shape::is_invisible;

/// Target desktop operating system for system font directories and per-script
/// fallback family chains.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FontPlatform {
    /// Linux and Unix-like desktops using fontconfig/DejaVu/Noto conventions.
    Linux,
    /// Microsoft Windows.
    Windows,
    /// Apple macOS.
    MacOs,
}

impl FontPlatform {
    /// Every supported desktop platform, in canonical order.
    pub const ALL: [Self; 3] = [Self::Linux, Self::Windows, Self::MacOs];

    /// The platform this binary was compiled for.
    pub const fn current() -> Self {
        if cfg!(target_os = "windows") {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::MacOs
        } else {
            Self::Linux
        }
    }
}

/// Broad Unicode script bucket used to choose OS-appropriate fallback font
/// families without external script-database dependencies.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FallbackScript {
    /// Latin letters and extensions.
    Latin,
    /// Greek and Coptic scripts.
    Greek,
    /// Cyrillic script and extensions.
    Cyrillic,
    /// Arabic script and presentation forms.
    Arabic,
    /// Hebrew script and presentation forms.
    Hebrew,
    /// Devanagari and Vedic scripts.
    Devanagari,
    /// Bengali script.
    Bengali,
    /// Tamil script.
    Tamil,
    /// Thai script.
    Thai,
    /// CJK Unified Ideographs, radicals, strokes, Bopomofo and CJK punctuation.
    Han,
    /// Japanese Hiragana and Katakana.
    HiraganaKatakana,
    /// Korean Hangul syllables and Jamo.
    Hangul,
    /// Pictographic emoji, dingbats and regional indicator symbols.
    Emoji,
    /// Mathematical operators, letterlike symbols, arrows and math alphanumerics.
    Math,
    /// Shared punctuation, digits, whitespace, combining marks and other scripts.
    Common,
}

impl FallbackScript {
    /// Every [`FallbackScript`] variant, in canonical order.
    pub const ALL: [Self; 15] = [
        Self::Latin,
        Self::Greek,
        Self::Cyrillic,
        Self::Arabic,
        Self::Hebrew,
        Self::Devanagari,
        Self::Bengali,
        Self::Tamil,
        Self::Thai,
        Self::Han,
        Self::HiraganaKatakana,
        Self::Hangul,
        Self::Emoji,
        Self::Math,
        Self::Common,
    ];

    /// Classify a single Unicode scalar value into its [`FallbackScript`].
    pub const fn for_char(c: char) -> Self {
        match c as u32 {
            // Latin: Basic, Latin-1 letters (excluding × 0xD7 and ÷ 0xF7),
            // Extended A–G, IPA/Phonetic extensions, presentation ligatures
            // and fullwidth Latin letters.
            0x0041..=0x005A
            | 0x0061..=0x007A
            | 0x00C0..=0x00D6
            | 0x00D8..=0x00F6
            | 0x00F8..=0x02AF
            | 0x1D00..=0x1EFF
            | 0x2C60..=0x2C7F
            | 0xA720..=0xA7FF
            | 0xAB30..=0xAB6F
            | 0xFB00..=0xFB06
            | 0xFF21..=0xFF3A
            | 0xFF41..=0xFF5A
            | 0x10780..=0x107BF
            | 0x1DF00..=0x1DFFF => Self::Latin,

            // Greek and Coptic, Greek Extended, Ancient Greek Numbers/Music.
            0x0370..=0x03FF | 0x1F00..=0x1FFF | 0x10140..=0x1018F | 0x1D200..=0x1D24F => {
                Self::Greek
            }

            // Cyrillic and Supplements / Extended A–D.
            0x0400..=0x052F
            | 0x2DE0..=0x2DFF
            | 0xA640..=0xA69F
            | 0x1C80..=0x1C8F
            | 0x1E030..=0x1E08F => Self::Cyrillic,

            // Hebrew and Hebrew Presentation Forms.
            0x0590..=0x05FF | 0xFB1D..=0xFB4F => Self::Hebrew,

            // Arabic, Supplement, Extended A/B and Presentation Forms A/B
            // (excluding U+FEFF BOM).
            0x0600..=0x06FF
            | 0x0750..=0x077F
            | 0x0870..=0x08FF
            | 0xFB50..=0xFDFF
            | 0xFE70..=0xFEFE => Self::Arabic,

            // Devanagari, Extended, Extended-A and Vedic Extensions.
            0x0900..=0x097F | 0x1CD0..=0x1CFF | 0xA8E0..=0xA8FF | 0x11B00..=0x11B5F => {
                Self::Devanagari
            }

            // Bengali.
            0x0980..=0x09FF => Self::Bengali,

            // Tamil and Tamil Supplement.
            0x0B80..=0x0BFF | 0x11FC0..=0x11FFF => Self::Tamil,

            // Thai.
            0x0E00..=0x0E7F => Self::Thai,

            // Hangul Jamo, Compatibility Jamo, Syllables and Halfwidth Jamo.
            0x1100..=0x11FF
            | 0x3130..=0x318F
            | 0xA960..=0xA97F
            | 0xAC00..=0xD7FF
            | 0xFFA0..=0xFFDC => Self::Hangul,

            // Hiragana, Katakana, Phonetic Extensions, Halfwidth Katakana and
            // Kana Supplements / Extensions.
            0x3040..=0x30FF | 0x31F0..=0x31FF | 0xFF65..=0xFF9F | 0x1AFF0..=0x1B16F => {
                Self::HiraganaKatakana
            }

            // Emoji: BMP symbols/dingbats commonly rendered as emoji, plus
            // supplementary pictographs, emoticons, flags and tag characters.
            0x231A..=0x231B
            | 0x23E9..=0x23F3
            | 0x23F8..=0x23FA
            | 0x2600..=0x27BF
            | 0x2B50
            | 0x2B55
            | 0x3030
            | 0x303D
            | 0x3297
            | 0x3299
            | 0x1F000..=0x1F02F
            | 0x1F0A0..=0x1F2FF
            | 0x1F300..=0x1F7FF
            | 0x1F800..=0x1FBFF
            | 0xE0020..=0xE007F => Self::Emoji,

            // Mathematical operators, arrows, letterlike symbols, superscripts,
            // miscellaneous math symbols A/B, supplemental operators and
            // mathematical alphanumeric symbols.
            0x2070..=0x209F
            | 0x2100..=0x214F
            | 0x2190..=0x22FF
            | 0x2308..=0x230B
            | 0x2320..=0x2321
            | 0x27C0..=0x27FF
            | 0x2900..=0x2AFF
            | 0x1D400..=0x1D7FF => Self::Math,

            // CJK Unified Ideographs (BMP + Ext A–I), Radicals, Strokes,
            // CJK Symbols and Punctuation, Bopomofo and Compatibility Ideographs.
            0x2E80..=0x302F
            | 0x3031..=0x303C
            | 0x303E..=0x303F
            | 0x3100..=0x312F
            | 0x31A0..=0x31EF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0x20000..=0x2EE5F
            | 0x2F800..=0x2FA1F
            | 0x30000..=0x323AF => Self::Han,

            _ => Self::Common,
        }
    }

    /// Classify a grapheme cluster by its first non-[`FallbackScript::Common`]
    /// visible scalar, defaulting to [`FallbackScript::Common`].
    pub fn for_cluster(chars: &[char]) -> Self {
        chars
            .iter()
            .copied()
            .filter(|&c| !is_invisible(c))
            .map(Self::for_char)
            .find(|&script| script != Self::Common)
            .unwrap_or(Self::Common)
    }
}

/// Classify a Unicode scalar value into a [`FallbackScript`].
pub const fn classify_script(c: char) -> FallbackScript {
    FallbackScript::for_char(c)
}

/// Ordered system font family fallback list for `(platform, script)`.
///
/// Families are tried in order when the requested CSS family lacks a glyph for
/// a character belonging to `script`.
pub const fn system_fallback_families(
    platform: FontPlatform,
    script: FallbackScript,
) -> &'static [&'static str] {
    match (platform, script) {
        // Linux
        (
            FontPlatform::Linux,
            FallbackScript::Latin
            | FallbackScript::Greek
            | FallbackScript::Cyrillic
            | FallbackScript::Common,
        ) => &["DejaVu Sans", "Liberation Sans", "Noto Sans", "FreeSans"],
        (FontPlatform::Linux, FallbackScript::Arabic) => {
            &["Noto Sans Arabic", "DejaVu Sans", "FreeSans", "Noto Sans"]
        }
        (FontPlatform::Linux, FallbackScript::Hebrew) => &[
            "Noto Sans Hebrew",
            "DejaVu Sans",
            "FreeSans",
            "Liberation Sans",
            "Noto Sans",
        ],
        (FontPlatform::Linux, FallbackScript::Devanagari) => &[
            "Noto Sans Devanagari",
            "FreeSans",
            "Noto Sans",
            "DejaVu Sans",
        ],
        (FontPlatform::Linux, FallbackScript::Bengali) => {
            &["Noto Sans Bengali", "FreeSans", "Noto Sans", "DejaVu Sans"]
        }
        (FontPlatform::Linux, FallbackScript::Tamil) => {
            &["Noto Sans Tamil", "FreeSans", "Noto Sans", "DejaVu Sans"]
        }
        (FontPlatform::Linux, FallbackScript::Thai) => {
            &["Noto Sans Thai", "FreeSans", "DejaVu Sans", "Noto Sans"]
        }
        (FontPlatform::Linux, FallbackScript::Han) => &[
            "Noto Sans CJK SC",
            "Noto Sans CJK JP",
            "Noto Sans CJK KR",
            "Noto Sans CJK TC",
            "DejaVu Sans",
            "FreeSans",
        ],
        (FontPlatform::Linux, FallbackScript::HiraganaKatakana) => &[
            "Noto Sans CJK JP",
            "Noto Sans CJK SC",
            "Noto Sans CJK KR",
            "DejaVu Sans",
            "FreeSans",
        ],
        (FontPlatform::Linux, FallbackScript::Hangul) => &[
            "Noto Sans CJK KR",
            "Noto Sans CJK SC",
            "Noto Sans CJK JP",
            "DejaVu Sans",
            "FreeSans",
        ],
        (FontPlatform::Linux, FallbackScript::Emoji) => {
            &["Noto Color Emoji", "Noto Emoji", "DejaVu Sans", "FreeSans"]
        }
        (FontPlatform::Linux, FallbackScript::Math) => {
            &["Noto Sans Math", "DejaVu Sans", "FreeSans", "Noto Sans"]
        }

        // Windows
        (
            FontPlatform::Windows,
            FallbackScript::Latin
            | FallbackScript::Greek
            | FallbackScript::Cyrillic
            | FallbackScript::Common,
        ) => &["Segoe UI", "Arial", "Tahoma", "Segoe UI Symbol"],
        (FontPlatform::Windows, FallbackScript::Arabic) => {
            &["Segoe UI", "Tahoma", "Arial", "Segoe UI Symbol"]
        }
        (FontPlatform::Windows, FallbackScript::Hebrew) => {
            &["Segoe UI", "Arial", "Tahoma", "Segoe UI Symbol"]
        }
        (
            FontPlatform::Windows,
            FallbackScript::Devanagari | FallbackScript::Bengali | FallbackScript::Tamil,
        ) => &["Nirmala UI", "Segoe UI", "Arial", "Segoe UI Symbol"],
        (FontPlatform::Windows, FallbackScript::Thai) => {
            &["Leelawadee UI", "Tahoma", "Segoe UI", "Arial"]
        }
        (FontPlatform::Windows, FallbackScript::Han) => &[
            "Microsoft YaHei",
            "Yu Gothic UI",
            "Malgun Gothic",
            "Segoe UI",
            "Arial",
        ],
        (FontPlatform::Windows, FallbackScript::HiraganaKatakana) => &[
            "Yu Gothic UI",
            "Microsoft YaHei",
            "Malgun Gothic",
            "Segoe UI",
            "Arial",
        ],
        (FontPlatform::Windows, FallbackScript::Hangul) => &[
            "Malgun Gothic",
            "Microsoft YaHei",
            "Yu Gothic UI",
            "Segoe UI",
            "Arial",
        ],
        (FontPlatform::Windows, FallbackScript::Emoji) => {
            &["Segoe UI Emoji", "Segoe UI Symbol", "Segoe UI", "Arial"]
        }
        (FontPlatform::Windows, FallbackScript::Math) => {
            &["Cambria Math", "Segoe UI Symbol", "Segoe UI", "Arial"]
        }

        // macOS
        (
            FontPlatform::MacOs,
            FallbackScript::Latin
            | FallbackScript::Greek
            | FallbackScript::Cyrillic
            | FallbackScript::Common,
        ) => &["SF Pro", "Helvetica Neue", "Arial"],
        (FontPlatform::MacOs, FallbackScript::Arabic) => {
            &["Geeza Pro", "Arial", "Helvetica Neue", "SF Pro"]
        }
        (FontPlatform::MacOs, FallbackScript::Hebrew) => {
            &["Arial Hebrew", "SF Pro", "Helvetica Neue", "Arial"]
        }
        (FontPlatform::MacOs, FallbackScript::Devanagari) => {
            &["Kohinoor Devanagari", "SF Pro", "Helvetica Neue", "Arial"]
        }
        (FontPlatform::MacOs, FallbackScript::Bengali) => &[
            "Kohinoor Bangla",
            "Kohinoor Devanagari",
            "SF Pro",
            "Helvetica Neue",
            "Arial",
        ],
        (FontPlatform::MacOs, FallbackScript::Tamil) => &[
            "Tamil Sangam MN",
            "Kohinoor Devanagari",
            "SF Pro",
            "Helvetica Neue",
            "Arial",
        ],
        (FontPlatform::MacOs, FallbackScript::Thai) => {
            &["Thonburi", "SF Pro", "Helvetica Neue", "Arial"]
        }
        (FontPlatform::MacOs, FallbackScript::Han) => &[
            "PingFang SC",
            "Hiragino Sans",
            "Apple SD Gothic Neo",
            "SF Pro",
            "Arial",
        ],
        (FontPlatform::MacOs, FallbackScript::HiraganaKatakana) => &[
            "Hiragino Sans",
            "PingFang SC",
            "Apple SD Gothic Neo",
            "SF Pro",
            "Arial",
        ],
        (FontPlatform::MacOs, FallbackScript::Hangul) => &[
            "Apple SD Gothic Neo",
            "PingFang SC",
            "Hiragino Sans",
            "SF Pro",
            "Arial",
        ],
        (FontPlatform::MacOs, FallbackScript::Emoji) => &[
            "Apple Color Emoji",
            "Apple Symbols",
            "SF Pro",
            "Helvetica Neue",
        ],
        (FontPlatform::MacOs, FallbackScript::Math) => &[
            "STIX Two Math",
            "Apple Symbols",
            "SF Pro",
            "Helvetica Neue",
            "Arial",
        ],
    }
}
