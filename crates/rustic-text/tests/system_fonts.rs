//! System font discovery, Unicode script classification, per-OS fallback
//! family tables, and glyph-coverage-aware mixed-script shaping tests
//! (`render.system_fonts`).

use std::collections::HashSet;
use std::path::PathBuf;

use rustic_text::shape::{ShapeOptions, shape};
use rustic_text::{
    DiscoveryLimits, Face, FaceDescriptors, FaceQuery, FaceStyle, FallbackScript, FamilyRef,
    FontDatabase, FontLimits, FontPlatform, GlyphId, bundled, classify_script,
    system_fallback_families, system_font_root_templates, system_font_roots,
    system_font_roots_with_env,
};

fn default_shape_options() -> ShapeOptions<'static> {
    ShapeOptions {
        variations: Default::default(),
        features: &[],
        size: 16.0,
        rtl: false,
        letter_spacing: 0.0,
        word_spacing: 0.0,
        vertical: false,
    }
}

fn push_u16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn push_i16(out: &mut Vec<u8>, v: i16) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn push_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_be_bytes());
}

/// Build a minimal, valid TrueType sfnt font with family name `family`,
/// `weight` (100–900), and a `cmap` format 12 subtable mapping `codepoints`
/// (BMP or supplementary plane) to distinct non-zero glyph IDs.
fn build_synthetic_ttf(family: &str, weight: u16, codepoints: &[char]) -> Vec<u8> {
    let mut chars: Vec<u32> = codepoints.iter().map(|&c| u32::from(c)).collect();
    chars.sort_unstable();
    chars.dedup();
    let glyph_count = u16::try_from(1 + chars.len()).expect("test glyph count fits u16");

    // 1. `OS/2` (version 4, 96 bytes)
    let mut os2 = Vec::with_capacity(96);
    push_u16(&mut os2, 4); // version
    push_i16(&mut os2, 600); // xAvgCharWidth
    push_u16(&mut os2, weight); // usWeightClass
    push_u16(&mut os2, 5); // usWidthClass (normal = 100%)
    push_u16(&mut os2, 0); // fsType
    for _ in 0..11 {
        push_i16(&mut os2, 0);
    }
    os2.extend_from_slice(&[0u8; 10]); // panose
    for _ in 0..4 {
        push_u32(&mut os2, 0); // ulUnicodeRange1..4
    }
    os2.extend_from_slice(b"RUST"); // achVendID
    let fs_selection: u16 = if weight >= 700 { 0x0020 } else { 0x0040 };
    push_u16(&mut os2, fs_selection);
    let first_cp = chars.first().copied().unwrap_or(0x20).min(0xFFFF) as u16;
    let last_cp = chars.last().copied().unwrap_or(0x20).min(0xFFFF) as u16;
    push_u16(&mut os2, first_cp);
    push_u16(&mut os2, last_cp);
    push_i16(&mut os2, 800); // sTypoAscender
    push_i16(&mut os2, -200); // sTypoDescender
    push_i16(&mut os2, 0); // sTypoLineGap
    push_u16(&mut os2, 800); // usWinAscent
    push_u16(&mut os2, 200); // usWinDescent
    push_u32(&mut os2, 1); // ulCodePageRange1
    push_u32(&mut os2, 0); // ulCodePageRange2
    push_i16(&mut os2, 500); // sxHeight
    push_i16(&mut os2, 700); // sCapHeight
    push_u16(&mut os2, 0); // usDefaultChar
    push_u16(&mut os2, 32); // usBreakChar
    push_u16(&mut os2, 0); // usMaxContext
    assert_eq!(os2.len(), 96);

    // 2. `cmap` (format 12, platform 3 encoding 10 — covers full Unicode 0..=0x10FFFF)
    let mut cmap = Vec::new();
    push_u16(&mut cmap, 0); // version
    push_u16(&mut cmap, 1); // numTables
    push_u16(&mut cmap, 3); // platformID (Windows)
    push_u16(&mut cmap, 10); // encodingID (Unicode full repertoire)
    push_u32(&mut cmap, 12); // subtable offset
    let subtable_len = 16u32 + 12u32 * (chars.len() as u32);
    push_u16(&mut cmap, 12); // format
    push_u16(&mut cmap, 0); // reserved
    push_u32(&mut cmap, subtable_len); // length
    push_u32(&mut cmap, 0); // language
    push_u32(&mut cmap, chars.len() as u32); // numGroups
    for (idx, &cp) in chars.iter().enumerate() {
        let gid = (idx + 1) as u32;
        push_u32(&mut cmap, cp); // startCharCode
        push_u32(&mut cmap, cp); // endCharCode
        push_u32(&mut cmap, gid); // startGlyphID
    }

    // 3. `glyf` + `loca` (1 simple 3-point triangle outline per glyph, 4-byte aligned)
    // Simple glyph: numberOfContours=1, bbox=(50,0,550,700), endPtsOfContours=[2],
    // instructionLength=0, flags=[0x01, 0x01, 0x01] (3 on-curve, 16-bit deltas),
    // xCoordinates=[50, 500, -250], yCoordinates=[0, 0, 700]. Total = 28 bytes.
    let mut simple_glyph = Vec::with_capacity(28);
    push_i16(&mut simple_glyph, 1); // numberOfContours
    push_i16(&mut simple_glyph, 50); // xMin
    push_i16(&mut simple_glyph, 0); // yMin
    push_i16(&mut simple_glyph, 550); // xMax
    push_i16(&mut simple_glyph, 700); // yMax
    push_u16(&mut simple_glyph, 2); // endPtsOfContours[0]
    push_u16(&mut simple_glyph, 0); // instructionLength
    simple_glyph.extend_from_slice(&[0x01, 0x01, 0x01]); // flags: on-curve, 16-bit dx/dy
    push_i16(&mut simple_glyph, 50); // x0
    push_i16(&mut simple_glyph, 500); // dx1
    push_i16(&mut simple_glyph, -250); // dx2
    push_i16(&mut simple_glyph, 0); // y0
    push_i16(&mut simple_glyph, 0); // dy1
    push_i16(&mut simple_glyph, 700); // dy2
    while simple_glyph.len() % 4 != 0 {
        simple_glyph.push(0);
    }

    let mut glyf = Vec::with_capacity(simple_glyph.len() * usize::from(glyph_count));
    let mut loca = Vec::with_capacity(4 * (usize::from(glyph_count) + 1));
    for _ in 0..glyph_count {
        push_u32(&mut loca, glyf.len() as u32);
        glyf.extend_from_slice(&simple_glyph);
    }
    push_u32(&mut loca, glyf.len() as u32);

    // 4. `head` (54 bytes)
    let mut head = Vec::with_capacity(54);
    push_u16(&mut head, 1); // majorVersion
    push_u16(&mut head, 0); // minorVersion
    push_u32(&mut head, 0x0001_0000); // fontRevision
    push_u32(&mut head, 0); // checkSumAdjustment
    push_u32(&mut head, 0x5F0F_3CF5); // magicNumber
    push_u16(&mut head, 0); // flags
    push_u16(&mut head, 1000); // unitsPerEm
    head.extend_from_slice(&[0u8; 16]); // created, modified
    push_i16(&mut head, 50); // xMin
    push_i16(&mut head, 0); // yMin
    push_i16(&mut head, 550); // xMax
    push_i16(&mut head, 700); // yMax
    push_u16(&mut head, if weight >= 700 { 1 } else { 0 }); // macStyle
    push_u16(&mut head, 8); // lowestRecPPEM
    push_i16(&mut head, 2); // fontDirectionHint
    push_i16(&mut head, 1); // indexToLocFormat (long)
    push_i16(&mut head, 0); // glyphDataFormat
    assert_eq!(head.len(), 54);

    // 5. `hhea` (36 bytes)
    let mut hhea = Vec::with_capacity(36);
    push_u16(&mut hhea, 1); // majorVersion
    push_u16(&mut hhea, 0); // minorVersion
    push_i16(&mut hhea, 800); // ascender
    push_i16(&mut hhea, -200); // descender
    push_i16(&mut hhea, 0); // lineGap
    push_u16(&mut hhea, 600); // advanceWidthMax
    push_i16(&mut hhea, 50); // minLeftSideBearing
    push_i16(&mut hhea, 50); // minRightSideBearing
    push_i16(&mut hhea, 550); // xMaxExtent
    push_i16(&mut hhea, 1); // caretSlopeRise
    push_i16(&mut hhea, 0); // caretSlopeRun
    push_i16(&mut hhea, 0); // caretOffset
    for _ in 0..4 {
        push_i16(&mut hhea, 0); // reserved
    }
    push_i16(&mut hhea, 0); // metricDataFormat
    push_u16(&mut hhea, glyph_count); // numberOfHMetrics
    assert_eq!(hhea.len(), 36);

    // 6. `hmtx`
    let mut hmtx = Vec::with_capacity(4 * usize::from(glyph_count));
    for _ in 0..glyph_count {
        push_u16(&mut hmtx, 600);
        push_i16(&mut hmtx, 50);
    }

    // 7. `maxp` (version 1.0, 32 bytes)
    let mut maxp = Vec::with_capacity(32);
    push_u32(&mut maxp, 0x0001_0000);
    push_u16(&mut maxp, glyph_count);
    push_u16(&mut maxp, 3); // maxPoints
    push_u16(&mut maxp, 1); // maxContours
    maxp.extend_from_slice(&[0u8; 22]);
    assert_eq!(maxp.len(), 32);

    // 8. `name` (Windows Unicode BMP, English US, nameIDs 1, 2, 16)
    let subfamily = if weight >= 700 { "Bold" } else { "Regular" };
    let utf16be = |s: &str| -> Vec<u8> {
        let mut b = Vec::new();
        for u in s.encode_utf16() {
            b.extend_from_slice(&u.to_be_bytes());
        }
        b
    };
    let family_bytes = utf16be(family);
    let sub_bytes = utf16be(subfamily);
    let records: [(u16, &[u8]); 3] = [(1, &family_bytes), (2, &sub_bytes), (16, &family_bytes)];
    let mut name = Vec::new();
    let header_len = 6u16 + 12u16 * (records.len() as u16);
    push_u16(&mut name, 0); // format
    push_u16(&mut name, records.len() as u16); // count
    push_u16(&mut name, header_len); // stringOffset
    let mut storage = Vec::new();
    for (name_id, bytes) in records {
        push_u16(&mut name, 3); // platformID (Windows)
        push_u16(&mut name, 1); // encodingID (Unicode BMP)
        push_u16(&mut name, 0x0409); // languageID (en-US)
        push_u16(&mut name, name_id);
        push_u16(&mut name, bytes.len() as u16);
        push_u16(&mut name, storage.len() as u16);
        storage.extend_from_slice(bytes);
    }
    name.extend_from_slice(&storage);

    // Assemble sfnt with sorted table tags.
    let tables: [([u8; 4], Vec<u8>); 9] = [
        (*b"OS/2", os2),
        (*b"cmap", cmap),
        (*b"glyf", glyf),
        (*b"head", head),
        (*b"hhea", hhea),
        (*b"hmtx", hmtx),
        (*b"loca", loca),
        (*b"maxp", maxp),
        (*b"name", name),
    ];

    let num_tables = tables.len() as u16;
    let mut out = Vec::new();
    push_u32(&mut out, 0x0001_0000); // TrueType sfnt version
    push_u16(&mut out, num_tables);
    push_u16(&mut out, 128); // searchRange (8 * 16)
    push_u16(&mut out, 3); // entrySelector (log2(8))
    push_u16(&mut out, num_tables * 16 - 128); // rangeShift

    let mut offset = 12usize + 16 * tables.len();
    for (tag, data) in &tables {
        out.extend_from_slice(tag);
        push_u32(&mut out, 0); // checksum
        push_u32(&mut out, offset as u32);
        push_u32(&mut out, data.len() as u32);
        offset += (data.len() + 3) & !3;
    }
    for (_, data) in tables {
        out.extend_from_slice(&data);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }
    out
}

/// Pack standalone sfnt fonts into a valid `ttcf` 1.0 OpenType collection.
fn pack_ttc(fonts: &[&[u8]]) -> Vec<u8> {
    let mut out = b"ttcf".to_vec();
    push_u32(&mut out, 0x0001_0000);
    push_u32(&mut out, fonts.len() as u32);
    let header = 12 + 4 * fonts.len();
    let mut bodies = Vec::new();
    let mut at = header;
    for font in fonts {
        push_u32(&mut out, at as u32);
        let mut rebased = font.to_vec();
        let count = usize::from(u16::from_be_bytes([rebased[4], rebased[5]]));
        for k in 0..count {
            let p = 12 + 16 * k + 8;
            let off =
                u32::from_be_bytes([rebased[p], rebased[p + 1], rebased[p + 2], rebased[p + 3]]);
            rebased[p..p + 4].copy_from_slice(&(off + at as u32).to_be_bytes());
        }
        at += rebased.len();
        bodies.push(rebased);
    }
    for body in bodies {
        out.extend_from_slice(&body);
    }
    out
}

#[test]
fn script_classification_covers_every_major_unicode_script() {
    let cases: &[(FallbackScript, &[char])] = &[
        (
            FallbackScript::Latin,
            &['A', 'z', 'é', 'Ł', 'Ḁ', '\u{FB01}', 'Ａ'],
        ),
        (FallbackScript::Greek, &['α', 'Ω', 'ἀ', 'Ϟ']),
        (FallbackScript::Cyrillic, &['А', 'я', 'Ж', 'Є', 'Ԁ']),
        (
            FallbackScript::Arabic,
            &['ا', 'ب', 'ع', 'م', '\u{0750}', '\u{FB50}', '\u{FECC}'],
        ),
        (FallbackScript::Hebrew, &['א', 'ש', 'ת', '\u{FB1F}']),
        (
            FallbackScript::Devanagari,
            &['अ', 'क', 'न', 'ह', '\u{A8E0}'],
        ),
        (FallbackScript::Bengali, &['অ', 'ক', 'ব', 'হ']),
        (FallbackScript::Tamil, &['அ', 'க', 'த', 'ழ']),
        (FallbackScript::Thai, &['ก', 'ข', 'ไ', '฿']),
        (
            FallbackScript::Han,
            &['中', '文', '水', '㐀', '\u{20000}', '。'],
        ),
        (
            FallbackScript::HiraganaKatakana,
            &['あ', 'ん', 'ア', 'ン', 'ｱ'],
        ),
        (
            FallbackScript::Hangul,
            &['한', '글', '가', 'ㄱ', '\u{1100}'],
        ),
        (
            FallbackScript::Emoji,
            &['😀', '🚀', '☀', '❤', '\u{1F1FA}', '⭐', '\u{1FA70}'],
        ),
        (
            FallbackScript::Math,
            &['∀', '∑', '∫', '√', '∞', '≠', '≤', 'ℝ', '→', '\u{1D400}'],
        ),
        (
            FallbackScript::Common,
            &[' ', '0', '9', '.', '!', '+', '-', '\u{0301}', '\u{FEFF}'],
        ),
    ];

    let mut covered = HashSet::new();
    for &(expected, samples) in cases {
        covered.insert(expected);
        for &c in samples {
            assert_eq!(
                FallbackScript::for_char(c),
                expected,
                "U+{:04X} ({c:?}) expected {expected:?}",
                u32::from(c)
            );
            assert_eq!(classify_script(c), expected);
        }
    }
    assert_eq!(
        covered.len(),
        FallbackScript::ALL.len(),
        "test must exercise every FallbackScript variant"
    );

    // Cluster classification skips invisible controls and leading Common chars.
    assert_eq!(
        FallbackScript::for_cluster(&['\u{FE0F}', '❤']),
        FallbackScript::Emoji
    );
    assert_eq!(
        FallbackScript::for_cluster(&['\u{200D}', 'क', '\u{093F}']),
        FallbackScript::Devanagari
    );
    assert_eq!(
        FallbackScript::for_cluster(&[' ', '\u{200B}']),
        FallbackScript::Common
    );
}

#[test]
fn os_fallback_tables_are_complete_for_linux_windows_and_macos() {
    for platform in FontPlatform::ALL {
        for script in FallbackScript::ALL {
            let families = system_fallback_families(platform, script);
            assert!(
                !families.is_empty(),
                "{platform:?}/{script:?} must have at least one fallback family"
            );
            let mut seen = HashSet::new();
            for &family in families {
                assert!(!family.trim().is_empty());
                assert!(
                    seen.insert(family.to_ascii_lowercase()),
                    "duplicate fallback family {family:?} in {platform:?}/{script:?}"
                );
            }
        }
    }

    let has = |p, s, name: &str| {
        system_fallback_families(p, s)
            .iter()
            .any(|f| f.eq_ignore_ascii_case(name))
    };

    // Linux required families
    for f in ["DejaVu Sans", "Liberation Sans", "Noto Sans", "FreeSans"] {
        assert!(has(FontPlatform::Linux, FallbackScript::Latin, f));
    }
    assert!(has(
        FontPlatform::Linux,
        FallbackScript::Han,
        "Noto Sans CJK SC"
    ));
    assert!(has(
        FontPlatform::Linux,
        FallbackScript::HiraganaKatakana,
        "Noto Sans CJK JP"
    ));
    assert!(has(
        FontPlatform::Linux,
        FallbackScript::Hangul,
        "Noto Sans CJK KR"
    ));
    assert!(has(
        FontPlatform::Linux,
        FallbackScript::Arabic,
        "Noto Sans Arabic"
    ));
    assert!(has(
        FontPlatform::Linux,
        FallbackScript::Hebrew,
        "Noto Sans Hebrew"
    ));
    assert!(has(
        FontPlatform::Linux,
        FallbackScript::Devanagari,
        "Noto Sans Devanagari"
    ));
    assert!(has(
        FontPlatform::Linux,
        FallbackScript::Bengali,
        "Noto Sans Bengali"
    ));
    assert!(has(
        FontPlatform::Linux,
        FallbackScript::Tamil,
        "Noto Sans Tamil"
    ));
    assert!(has(
        FontPlatform::Linux,
        FallbackScript::Thai,
        "Noto Sans Thai"
    ));
    assert!(has(
        FontPlatform::Linux,
        FallbackScript::Emoji,
        "Noto Color Emoji"
    ));
    assert!(has(
        FontPlatform::Linux,
        FallbackScript::Emoji,
        "Noto Emoji"
    ));
    assert!(has(
        FontPlatform::Linux,
        FallbackScript::Math,
        "Noto Sans Math"
    ));

    // Windows required families
    for f in ["Segoe UI", "Arial", "Tahoma", "Segoe UI Symbol"] {
        assert!(has(FontPlatform::Windows, FallbackScript::Latin, f));
    }
    assert!(has(
        FontPlatform::Windows,
        FallbackScript::Han,
        "Microsoft YaHei"
    ));
    assert!(has(
        FontPlatform::Windows,
        FallbackScript::HiraganaKatakana,
        "Yu Gothic UI"
    ));
    assert!(has(
        FontPlatform::Windows,
        FallbackScript::Hangul,
        "Malgun Gothic"
    ));
    for s in [
        FallbackScript::Devanagari,
        FallbackScript::Bengali,
        FallbackScript::Tamil,
    ] {
        assert!(has(FontPlatform::Windows, s, "Nirmala UI"));
    }
    assert!(has(
        FontPlatform::Windows,
        FallbackScript::Thai,
        "Leelawadee UI"
    ));
    assert!(has(
        FontPlatform::Windows,
        FallbackScript::Emoji,
        "Segoe UI Emoji"
    ));
    assert!(has(
        FontPlatform::Windows,
        FallbackScript::Math,
        "Cambria Math"
    ));

    // macOS required families
    for f in ["SF Pro", "Helvetica Neue", "Arial"] {
        assert!(has(FontPlatform::MacOs, FallbackScript::Latin, f));
    }
    assert!(has(FontPlatform::MacOs, FallbackScript::Han, "PingFang SC"));
    assert!(has(
        FontPlatform::MacOs,
        FallbackScript::HiraganaKatakana,
        "Hiragino Sans"
    ));
    assert!(has(
        FontPlatform::MacOs,
        FallbackScript::Hangul,
        "Apple SD Gothic Neo"
    ));
    assert!(has(
        FontPlatform::MacOs,
        FallbackScript::Arabic,
        "Geeza Pro"
    ));
    assert!(has(
        FontPlatform::MacOs,
        FallbackScript::Hebrew,
        "Arial Hebrew"
    ));
    assert!(has(
        FontPlatform::MacOs,
        FallbackScript::Devanagari,
        "Kohinoor Devanagari"
    ));
    assert!(has(FontPlatform::MacOs, FallbackScript::Thai, "Thonburi"));
    assert!(has(
        FontPlatform::MacOs,
        FallbackScript::Emoji,
        "Apple Color Emoji"
    ));
    assert!(has(
        FontPlatform::MacOs,
        FallbackScript::Math,
        "STIX Two Math"
    ));
}

#[test]
fn system_font_directory_templates_and_env_expansion_cover_all_desktop_os() {
    assert_eq!(
        system_font_root_templates(FontPlatform::Linux),
        &[
            "/usr/share/fonts",
            "/usr/local/share/fonts",
            "~/.local/share/fonts",
            "~/.fonts",
        ]
    );
    assert_eq!(
        system_font_root_templates(FontPlatform::Windows),
        &[
            "%WINDIR%\\Fonts",
            "%LOCALAPPDATA%\\Microsoft\\Windows\\Fonts",
        ]
    );
    assert_eq!(
        system_font_root_templates(FontPlatform::MacOs),
        &["/System/Library/Fonts", "/Library/Fonts", "~/Library/Fonts",]
    );

    let linux =
        system_font_roots_with_env(FontPlatform::Linux, Some("/home/alice"), None, None, None);
    assert_eq!(
        linux,
        vec![
            PathBuf::from("/usr/share/fonts"),
            PathBuf::from("/usr/local/share/fonts"),
            PathBuf::from("/home/alice/.local/share/fonts"),
            PathBuf::from("/home/alice/.fonts"),
        ]
    );

    let windows = system_font_roots_with_env(
        FontPlatform::Windows,
        None,
        Some("D:\\Windows"),
        Some("C:\\Users\\Alice\\AppData\\Local"),
        None,
    );
    assert_eq!(
        windows,
        vec![
            PathBuf::from("D:\\Windows\\Fonts"),
            PathBuf::from("C:\\Users\\Alice\\AppData\\Local\\Microsoft\\Windows\\Fonts"),
        ]
    );

    let windows_default = system_font_roots_with_env(FontPlatform::Windows, None, None, None, None);
    assert_eq!(windows_default, vec![PathBuf::from("C:\\Windows\\Fonts")]);

    let macos =
        system_font_roots_with_env(FontPlatform::MacOs, Some("/Users/alice"), None, None, None);
    assert_eq!(
        macos,
        vec![
            PathBuf::from("/System/Library/Fonts"),
            PathBuf::from("/Library/Fonts"),
            PathBuf::from("/Users/alice/Library/Fonts"),
        ]
    );

    assert!(!system_font_roots().is_empty());
}

#[test]
fn resolve_fallback_respects_per_os_script_priority_and_weight_query() {
    let mut db = FontDatabase::new();
    let limits = FontLimits::default();

    // Load intentionally in reverse preference order so load order alone would
    // pick the wrong family if per-OS script tables were ignored.
    let free_sans = db
        .load(
            build_synthetic_ttf("FreeSans", 400, &['A', 'ب', '中', 'あ', '한', '😀', '∑']),
            &limits,
        )
        .unwrap();
    let noto_arabic = db
        .load(
            build_synthetic_ttf("Noto Sans Arabic", 400, &['ب']),
            &limits,
        )
        .unwrap();
    let noto_arabic_bold = db
        .load(
            build_synthetic_ttf("Noto Sans Arabic", 700, &['ب']),
            &limits,
        )
        .unwrap();
    let noto_cjk_sc = db
        .load(
            build_synthetic_ttf("Noto Sans CJK SC", 400, &['中', 'あ', '한']),
            &limits,
        )
        .unwrap();
    let noto_cjk_jp = db
        .load(
            build_synthetic_ttf("Noto Sans CJK JP", 400, &['中', 'あ', '한']),
            &limits,
        )
        .unwrap();
    let noto_cjk_kr = db
        .load(
            build_synthetic_ttf("Noto Sans CJK KR", 400, &['中', 'あ', '한']),
            &limits,
        )
        .unwrap();
    let noto_emoji = db
        .load(
            build_synthetic_ttf("Noto Color Emoji", 400, &['😀']),
            &limits,
        )
        .unwrap();
    let noto_math = db
        .load(build_synthetic_ttf("Noto Sans Math", 400, &['∑']), &limits)
        .unwrap();

    // Windows & macOS families loaded alongside Linux families.
    let win_yahei = db
        .load(
            build_synthetic_ttf("Microsoft YaHei", 400, &['中']),
            &limits,
        )
        .unwrap();
    let win_yugothic = db
        .load(build_synthetic_ttf("Yu Gothic UI", 400, &['あ']), &limits)
        .unwrap();
    let win_malgun = db
        .load(build_synthetic_ttf("Malgun Gothic", 400, &['한']), &limits)
        .unwrap();
    let win_emoji = db
        .load(build_synthetic_ttf("Segoe UI Emoji", 400, &['😀']), &limits)
        .unwrap();
    let win_math = db
        .load(build_synthetic_ttf("Cambria Math", 400, &['∑']), &limits)
        .unwrap();

    let mac_pingfang = db
        .load(build_synthetic_ttf("PingFang SC", 400, &['中']), &limits)
        .unwrap();
    let mac_hiragino = db
        .load(build_synthetic_ttf("Hiragino Sans", 400, &['あ']), &limits)
        .unwrap();
    let mac_korean = db
        .load(
            build_synthetic_ttf("Apple SD Gothic Neo", 400, &['한']),
            &limits,
        )
        .unwrap();
    let mac_geeza = db
        .load(build_synthetic_ttf("Geeza Pro", 400, &['ب']), &limits)
        .unwrap();
    let mac_emoji = db
        .load(
            build_synthetic_ttf("Apple Color Emoji", 400, &['😀']),
            &limits,
        )
        .unwrap();
    let mac_math = db
        .load(build_synthetic_ttf("STIX Two Math", 400, &['∑']), &limits)
        .unwrap();

    let regular = FaceQuery::default();
    let bold = FaceQuery {
        weight: 700.0,
        ..FaceQuery::default()
    };

    // Linux prefers Noto script-specific families over earlier-loaded FreeSans.
    assert_eq!(
        db.resolve_fallback_for_char_on('ب', &regular, FontPlatform::Linux),
        Some(noto_arabic)
    );
    assert_eq!(
        db.resolve_fallback_for_char_on('ب', &bold, FontPlatform::Linux),
        Some(noto_arabic_bold)
    );
    assert_eq!(
        db.resolve_fallback_for_char_on('中', &regular, FontPlatform::Linux),
        Some(noto_cjk_sc)
    );
    assert_eq!(
        db.resolve_fallback_for_char_on('あ', &regular, FontPlatform::Linux),
        Some(noto_cjk_jp)
    );
    assert_eq!(
        db.resolve_fallback_for_char_on('한', &regular, FontPlatform::Linux),
        Some(noto_cjk_kr)
    );
    assert_eq!(
        db.resolve_fallback_for_char_on('😀', &regular, FontPlatform::Linux),
        Some(noto_emoji)
    );
    assert_eq!(
        db.resolve_fallback_for_char_on('∑', &regular, FontPlatform::Linux),
        Some(noto_math)
    );
    assert_eq!(
        db.resolve_fallback_for_char_on('A', &regular, FontPlatform::Linux),
        Some(free_sans)
    );

    // Windows prefers Microsoft YaHei / Yu Gothic UI / Malgun Gothic / Segoe UI Emoji / Cambria Math.
    assert_eq!(
        db.resolve_fallback_for_char_on('中', &regular, FontPlatform::Windows),
        Some(win_yahei)
    );
    assert_eq!(
        db.resolve_fallback_for_char_on('あ', &regular, FontPlatform::Windows),
        Some(win_yugothic)
    );
    assert_eq!(
        db.resolve_fallback_for_char_on('한', &regular, FontPlatform::Windows),
        Some(win_malgun)
    );
    assert_eq!(
        db.resolve_fallback_for_char_on('😀', &regular, FontPlatform::Windows),
        Some(win_emoji)
    );
    assert_eq!(
        db.resolve_fallback_for_char_on('∑', &regular, FontPlatform::Windows),
        Some(win_math)
    );

    // macOS prefers PingFang SC / Hiragino Sans / Apple SD Gothic Neo / Geeza Pro / Apple Color Emoji / STIX Two Math.
    assert_eq!(
        db.resolve_fallback_for_char_on('ب', &regular, FontPlatform::MacOs),
        Some(mac_geeza)
    );
    assert_eq!(
        db.resolve_fallback_for_char_on('中', &regular, FontPlatform::MacOs),
        Some(mac_pingfang)
    );
    assert_eq!(
        db.resolve_fallback_for_char_on('あ', &regular, FontPlatform::MacOs),
        Some(mac_hiragino)
    );
    assert_eq!(
        db.resolve_fallback_for_char_on('한', &regular, FontPlatform::MacOs),
        Some(mac_korean)
    );
    assert_eq!(
        db.resolve_fallback_for_char_on('😀', &regular, FontPlatform::MacOs),
        Some(mac_emoji)
    );
    assert_eq!(
        db.resolve_fallback_for_char_on('∑', &regular, FontPlatform::MacOs),
        Some(mac_math)
    );

    // Cluster selection with a Latin-only primary face uses the script table.
    let latin_only = db
        .load(build_synthetic_ttf("PrimaryLatin", 400, &['A']), &limits)
        .unwrap();
    assert_eq!(
        db.select_face_for_cluster_on(&[latin_only], &['ب'], false, &regular, FontPlatform::MacOs),
        Some(mac_geeza)
    );
    assert_eq!(
        db.select_face_for_cluster_on(
            &[latin_only],
            &['😀'],
            false,
            &regular,
            FontPlatform::Windows
        ),
        Some(win_emoji)
    );
    assert_eq!(
        db.select_face_for_cluster_on(&[latin_only], &['A'], false, &regular, FontPlatform::Linux),
        Some(latin_only)
    );

    // `fallback_chain_for_script_on` orders OS script families right after requested CSS families.
    let chain_jp = db.fallback_chain_for_script_on(
        [FamilyRef::Named("PrimaryLatin")],
        FallbackScript::HiraganaKatakana,
        &regular,
        FontPlatform::Linux,
    );
    assert_eq!(chain_jp[0], latin_only);
    assert_eq!(chain_jp[1], noto_cjk_jp);
}

#[test]
fn fallback_scans_any_loaded_installed_face_before_notdef_and_isolates_web_faces() {
    let mut db = FontDatabase::new();
    let limits = FontLimits::default();
    let primary = db
        .load(
            build_synthetic_ttf("PrimaryLatin", 400, &['A', ' ']),
            &limits,
        )
        .unwrap();
    let custom = db
        .load(
            build_synthetic_ttf("CustomRareScriptFont", 400, &['ก', '🚀']),
            &limits,
        )
        .unwrap();

    // Add a web face that maps 'Ω'; web faces must not leak into unrequested fallback.
    let web_greek = Face::parse(build_synthetic_ttf("WebGreek", 400, &['Ω']), &limits)
        .unwrap()
        .with_descriptors(&FaceDescriptors {
            family: "WebGreek".to_owned(),
            weight: (400.0, 400.0),
            style: FaceStyle::Normal,
            stretch: (100.0, 100.0),
            unicode_range: vec![(0x0370, 0x03FF)],
        });
    let web_idx = db.add_web_face(web_greek);

    let regular = FaceQuery::default();
    assert_eq!(db.resolve_fallback_for_char('ก', &regular), Some(custom));
    assert_eq!(db.resolve_fallback_for_char('🚀', &regular), Some(custom));
    assert_eq!(db.resolve_fallback_for_char('Ω', &regular), None);

    // Even when `chain` contains ONLY `[primary]`, shaping falls back to `custom`
    // for Thai and Emoji instead of emitting `.notdef`.
    let text: Vec<char> = "A ก 🚀".chars().collect();
    let clusters = shape(&db, &[primary], &text, &default_shape_options()).unwrap();
    assert_eq!(clusters.len(), 5);
    assert_eq!(clusters[0].face, primary);
    assert_eq!(clusters[2].face, custom);
    assert_eq!(clusters[4].face, custom);
    for cluster in &clusters {
        assert!(!cluster.glyphs.is_empty());
        for glyph in &cluster.glyphs {
            assert_ne!(
                glyph.glyph,
                GlyphId(0),
                "cluster {:?} must not fall back to .notdef",
                cluster.range
            );
        }
    }

    // When `web_idx` IS in the explicit chain, it is used for Greek.
    let web_clusters = shape(
        &db,
        &[primary, web_idx],
        &['A', 'Ω'],
        &default_shape_options(),
    )
    .unwrap();
    assert_eq!(web_clusters[0].face, primary);
    assert_eq!(web_clusters[1].face, web_idx);
    assert_ne!(web_clusters[1].glyphs[0].glyph, GlyphId(0));
}

#[test]
fn mixed_script_single_line_shapes_every_major_script_without_notdef() {
    let mut db = FontDatabase::new();
    let limits = FontLimits::default();

    let script_faces: &[(&str, &[char])] = &[
        ("PrimaryLatin", &['A', ' ']),
        ("GreekFace", &['α']),
        ("CyrillicFace", &['Ж']),
        ("ArabicFace", &['ب']),
        ("HebrewFace", &['ש']),
        ("DevanagariFace", &['क']),
        ("BengaliFace", &['অ']),
        ("TamilFace", &['அ']),
        ("ThaiFace", &['ก']),
        ("HanFace", &['中']),
        ("KanaFace", &['あ']),
        ("HangulFace", &['한']),
        ("EmojiFace", &['😀']),
        ("MathFace", &['∑']),
    ];

    let mut face_indices = Vec::new();
    for &(name, chars) in script_faces {
        let idx = db
            .load(build_synthetic_ttf(name, 400, chars), &limits)
            .unwrap();
        face_indices.push(idx);
    }
    db.set_generic_family("sans-serif", "PrimaryLatin");
    db.set_fallback_family("PrimaryLatin");

    let line = "A α Ж ب ש क অ அ ก 中 あ 한 😀 ∑";
    let chars: Vec<char> = line.chars().collect();
    let chain = db.fallback_chain([FamilyRef::Generic("sans-serif")], &FaceQuery::default());
    let clusters = shape(&db, &chain, &chars, &default_shape_options()).unwrap();

    // Every single cluster must have non-zero glyph IDs and positive advance,
    // and every script character must resolve to its dedicated face.
    let mut expected_non_space = 0usize;
    for cluster in &clusters {
        assert!(!cluster.glyphs.is_empty());
        assert!(cluster.advance > 0.0 && cluster.advance.is_finite());
        for g in &cluster.glyphs {
            assert_ne!(
                g.glyph,
                GlyphId(0),
                "character {:?} at {:?} rendered as .notdef",
                &chars[cluster.range.clone()],
                cluster.range
            );
        }
        let c = chars[cluster.range.start];
        if c != ' ' {
            assert_eq!(
                cluster.face, face_indices[expected_non_space],
                "character {c:?} should select face {}",
                script_faces[expected_non_space].0
            );
            expected_non_space += 1;
        }
    }
    assert_eq!(expected_non_space, script_faces.len());
}

#[test]
fn bundled_and_fixture_fonts_fallback_across_latin_arabic_and_devanagari() {
    let mut db = bundled::test_database();
    let limits = FontLimits::default();
    let arabic_idx = db
        .load(include_bytes!("fonts/shaping/Arabic.ttf").to_vec(), &limits)
        .unwrap();
    let devanagari_idx = db
        .load(
            include_bytes!("fonts/shaping/Devanagari.ttf").to_vec(),
            &limits,
        )
        .unwrap();

    // Pass ONLY the bundled Latin Regular face `[0]` as the requested chain;
    // glyph-coverage fallback must still pick Arabic and Devanagari faces.
    let text: Vec<char> = "x ب कि".chars().collect();
    let clusters = shape(&db, &[0], &text, &default_shape_options()).unwrap();
    assert!(clusters.iter().any(|c| c.face == 0));
    assert!(clusters.iter().any(|c| c.face == arabic_idx));
    assert!(clusters.iter().any(|c| c.face == devanagari_idx));
    for cluster in &clusters {
        assert!(!cluster.glyphs.is_empty());
        for glyph in &cluster.glyphs {
            assert_ne!(
                glyph.glyph,
                GlyphId(0),
                "cluster {:?} must not render as .notdef",
                cluster.range
            );
        }
    }
}

#[test]
fn discover_available_respects_bounds_missing_dirs_symlinks_and_collections() {
    let base = std::env::temp_dir().join(format!("rustic-sysfonts-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let shallow = base.join("shallow");
    let deep = base.join("shallow/lvl1/lvl2/lvl3");
    std::fs::create_dir_all(&deep).unwrap();

    let latin_ttf = build_synthetic_ttf("DiscLatin", 400, &['A', ' ']);
    let greek_ttf = build_synthetic_ttf("DiscGreek", 400, &['α']);
    let cyrillic_ttf = build_synthetic_ttf("DiscCyrillic", 400, &['Ж']);
    let deep_ttf = build_synthetic_ttf("DiscDeep", 400, &['∑']);
    let collection_ttc = pack_ttc(&[&greek_ttf, &cyrillic_ttf]);

    std::fs::write(shallow.join("01-latin.ttf"), &latin_ttf).unwrap();
    std::fs::write(shallow.join("02-combo.ttc"), &collection_ttc).unwrap();
    std::fs::write(shallow.join("03-invalid.ttf"), b"not a font").unwrap();
    std::fs::write(deep.join("04-deep.ttf"), &deep_ttf).unwrap();

    #[cfg(unix)]
    {
        let _ = std::os::unix::fs::symlink(
            shallow.join("01-latin.ttf"),
            shallow.join("00-symlink.ttf"),
        );
    }

    let missing = base.join("does-not-exist");

    // 1. Missing roots are ignored, depth limit skips deep dir, `.ttc` extracts both faces.
    let mut db = FontDatabase::new();
    let depth_limited = DiscoveryLimits {
        max_entries: 128,
        max_depth: 2,
        max_faces: 32,
        max_bytes: 8 * 1024 * 1024,
    };
    let report = db.discover_available(
        &[missing.clone(), shallow.clone()],
        &depth_limited,
        &FontLimits::default(),
    );
    assert_eq!(report.loaded, 3, "latin + 2 ttc collection members");
    assert_eq!(report.rejected, 1, "invalid font counted as rejected");
    assert!(db.faces().iter().all(|f| f.family() != "DiscDeep"));

    // Shape across the discovered Latin + TTC Greek + TTC Cyrillic faces without `.notdef`.
    let clusters = shape(&db, &[0], &['A', 'α', 'Ж'], &default_shape_options()).unwrap();
    assert_eq!(clusters.len(), 3);
    for c in &clusters {
        assert_ne!(c.glyphs[0].glyph, GlyphId(0));
    }

    // 2. `max_faces` cap stops cleanly and publishes collected faces.
    let mut capped = FontDatabase::new();
    let face_capped = DiscoveryLimits {
        max_faces: 2,
        ..DiscoveryLimits::default()
    };
    let cap_report = capped.discover_available(
        std::slice::from_ref(&shallow),
        &face_capped,
        &FontLimits::default(),
    );
    assert_eq!(cap_report.loaded, 2);
    assert_eq!(capped.faces().len(), 2);

    // 3. `max_entries` cap stops cleanly.
    let mut entry_capped_db = FontDatabase::new();
    let entry_report = entry_capped_db.discover_available(
        std::slice::from_ref(&shallow),
        &DiscoveryLimits {
            max_entries: 1,
            ..DiscoveryLimits::default()
        },
        &FontLimits::default(),
    );
    assert!(entry_report.entries <= 1);
    assert_eq!(entry_report.loaded, 0);

    // 4. Only missing roots returns an empty report without error.
    let mut empty_db = FontDatabase::new();
    let missing_report = empty_db.discover_available(
        &[missing],
        &DiscoveryLimits::default(),
        &FontLimits::default(),
    );
    assert_eq!(missing_report.loaded, 0);
    assert!(empty_db.faces().is_empty());

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn discover_system_fonts_loads_host_fonts_bounded_and_shapes_scripts() {
    let limits = DiscoveryLimits {
        max_entries: 4_096,
        max_depth: 6,
        max_faces: 48,
        max_bytes: 48 * 1024 * 1024,
    };
    let mut db = FontDatabase::new();
    let report = db.discover_system_fonts(&limits, &FontLimits::default());
    assert!(report.entries <= limits.max_entries);
    assert!(report.loaded <= limits.max_faces);
    assert!(report.bytes <= limits.max_bytes);
    assert_eq!(report.loaded, db.faces().len());

    if !db.faces().is_empty() {
        let query = FaceQuery::default();
        // Verify that any script covered by at least one discovered host font
        // resolves to a non-`.notdef` glyph during mixed-script shaping.
        let probe = "Hello Ω Ж مرحبا ש नमस्ते ก 中 あ 한 ∑";
        let chars: Vec<char> = probe.chars().collect();
        let clusters = shape(&db, &[0], &chars, &default_shape_options()).unwrap();
        assert!(!clusters.is_empty());
        for cluster in &clusters {
            let c = chars[cluster.range.start];
            if db.resolve_fallback_for_char(c, &query).is_some() {
                assert!(
                    cluster.glyphs.iter().any(|g| g.glyph != GlyphId(0)),
                    "host-covered character {c:?} (U+{:04X}) must not draw .notdef",
                    u32::from(c)
                );
            }
        }
    }
}
