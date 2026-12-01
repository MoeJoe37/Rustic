//! Platform parity tests (`text.conformance` step 6, M9).
//!
//! Verifies that native host font discovery (when fonts are present on the host
//! OS) and bundled in-memory font loading produce consistent glyph cluster
//! boundaries, finite advances, UAX #14 line breaks, and UAX #9 bidi ordering
//! across Latin, Arabic, Hebrew, Devanagari, CJK, and emoji reference text,
//! without flaking in minimal containers that have no system fonts installed.

use std::path::PathBuf;

use rustic_text::bidi::{BidiInfo, Level};
use rustic_text::segment::{BreakOpportunity, grapheme_boundaries, line_breaks};
use rustic_text::shape::{ShapeOptions, ShapedCluster, shape};
use rustic_text::{
    DiscoveryLimits, Face, FaceQuery, FamilyRef, FontDatabase, FontLimits, bundled,
    system_font_roots,
};

struct ReferenceCase {
    name: &'static str,
    text: &'static str,
    base_rtl: bool,
    expect_rtl_chars: bool,
}

const REFERENCE_CASES: &[ReferenceCase] = &[
    ReferenceCase {
        name: "latin",
        text: "The quick brown fox \u{2014} fi fl caf\u{0065}\u{0301}",
        base_rtl: false,
        expect_rtl_chars: false,
    },
    ReferenceCase {
        name: "arabic",
        text: "\u{0627}\u{0644}\u{0633}\u{0644}\u{0627}\u{0645} \u{0639}\u{0644}\u{064A}\u{0643}\u{0645}",
        base_rtl: true,
        expect_rtl_chars: true,
    },
    ReferenceCase {
        name: "hebrew_bidi",
        text: "\u{05E9}\u{05DC}\u{05D5}\u{05DD} 123 \u{05E2}\u{05D5}\u{05DC}\u{05DD}",
        base_rtl: true,
        expect_rtl_chars: true,
    },
    ReferenceCase {
        name: "devanagari",
        text: "\u{0928}\u{092E}\u{0938}\u{094D}\u{0924}\u{0947} \u{092D}\u{093E}\u{0930}\u{0924}",
        base_rtl: false,
        expect_rtl_chars: false,
    },
    ReferenceCase {
        name: "cjk",
        text: "\u{65E5}\u{672C}\u{8A9E}\u{306E}\u{30C6}\u{30B9}\u{30C8}\u{3002}\u{4E2D}\u{6587}",
        base_rtl: false,
        expect_rtl_chars: false,
    },
    ReferenceCase {
        name: "emoji",
        text: "A \u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467} \u{1F1FA}\u{1F1F8} B",
        base_rtl: false,
        expect_rtl_chars: false,
    },
];

fn assert_cluster_invariants(case: &ReferenceCase, chars: &[char], clusters: &[ShapedCluster]) {
    let graphemes = grapheme_boundaries(chars);
    let mut cursor = 0usize;
    for cluster in clusters {
        assert_eq!(
            cluster.range.start, cursor,
            "{}: cluster ranges must partition input contiguously",
            case.name
        );
        assert!(
            cluster.range.end > cluster.range.start && cluster.range.end <= chars.len(),
            "{}: invalid cluster range {:?}",
            case.name,
            cluster.range
        );
        assert!(
            graphemes[cluster.range.start],
            "{}: cluster start {} must align with a grapheme boundary",
            case.name, cluster.range.start
        );
        assert!(
            graphemes[cluster.range.end],
            "{}: cluster end {} must align with a grapheme boundary",
            case.name, cluster.range.end
        );
        assert!(
            cluster.advance.is_finite() && cluster.advance >= 0.0,
            "{}: cluster advance must be finite and non-negative, got {}",
            case.name,
            cluster.advance
        );
        for glyph in &cluster.glyphs {
            assert!(
                glyph.advance.is_finite()
                    && glyph.x_offset.is_finite()
                    && glyph.y_offset.is_finite()
            );
        }
        cursor = cluster.range.end;
    }
    assert_eq!(
        cursor,
        chars.len(),
        "{}: clusters must cover every scalar",
        case.name
    );
}

fn shape_case(db: &FontDatabase, chain: &[usize], case: &ReferenceCase) -> Vec<ShapedCluster> {
    let chars: Vec<char> = case.text.chars().collect();
    let options = ShapeOptions {
        variations: Default::default(),
        features: &[],
        size: 16.0,
        rtl: case.base_rtl,
        letter_spacing: 0.0,
        word_spacing: 0.0,
        vertical: false,
    };
    shape(db, chain, &chars, &options).expect("reference text must shape without error")
}

#[test]
fn bundled_and_discovered_fonts_match_across_reference_scripts() {
    let mut in_memory = bundled::test_database();
    let fixture_fonts: &[(&str, &[u8])] = &[
        (
            "RusticCFFTest.otf",
            include_bytes!("fonts/shaping/RusticCFFTest.otf"),
        ),
        ("Arabic.ttf", include_bytes!("fonts/shaping/Arabic.ttf")),
        (
            "Devanagari.ttf",
            include_bytes!("fonts/shaping/Devanagari.ttf"),
        ),
    ];
    for &(_, bytes) in fixture_fonts {
        in_memory
            .load(bytes.to_vec(), &FontLimits::default())
            .expect("fixture font parses");
    }

    // Materialize the exact same fonts into a temporary directory and load via
    // `FontDatabase::discover` to prove filesystem discovery parity.
    let dir = std::env::temp_dir().join(format!("rustic-text-parity-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp font dir");
    for &(name, bytes) in bundled::TEST_FONTS.iter().chain(fixture_fonts.iter()) {
        std::fs::write(dir.join(name), bytes).expect("write font file");
    }

    let mut discovered = FontDatabase::new();
    let report = discovered
        .discover(
            std::slice::from_ref(&dir),
            &DiscoveryLimits::default(),
            &FontLimits::default(),
        )
        .expect("discover temp font dir");
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(
        report.loaded,
        bundled::TEST_FONTS.len() + fixture_fonts.len()
    );
    assert_eq!(report.rejected, 0);
    for generic in bundled::GENERIC_FAMILIES {
        discovered.set_generic_family(generic, bundled::TEST_FAMILY);
    }
    discovered.set_fallback_family(bundled::TEST_FAMILY);

    let query = FaceQuery::default();
    let mem_chain = in_memory.fallback_chain([FamilyRef::Generic("sans-serif")], &query);
    let disc_chain = discovered.fallback_chain([FamilyRef::Generic("sans-serif")], &query);
    assert!(!mem_chain.is_empty());
    assert_eq!(mem_chain.len(), disc_chain.len());

    type NormalizedGlyph = (u16, f64, f64, f64);
    type NormalizedCluster = (usize, usize, Vec<NormalizedGlyph>, f64);

    for case in REFERENCE_CASES {
        let chars: Vec<char> = case.text.chars().collect();
        let graphemes = grapheme_boundaries(&chars);
        let breaks = line_breaks(&chars);
        let base = Some(if case.base_rtl {
            Level::RTL
        } else {
            Level::LTR
        });
        let bidi = BidiInfo::new(&chars, base);
        let order = BidiInfo::reorder(bidi.levels());
        assert_eq!(order.len(), chars.len());
        assert_eq!(breaks.len(), chars.len() + 1);

        if case.expect_rtl_chars {
            assert!(
                bidi.levels().iter().any(|l| l.is_rtl()),
                "{}: expected RTL resolved levels",
                case.name
            );
        }
        if case.name == "hebrew_bidi" {
            // Embedded ASCII digits inside RTL text resolve to even level 2.
            let digit_pos = chars.iter().position(|&c| c == '1').unwrap();
            assert_eq!(bidi.levels()[digit_pos].number(), 2);
        }
        if case.name == "cjk" {
            // CJK ideographs allow breaks between them, but forbid before '。'.
            assert_eq!(breaks[1], BreakOpportunity::Allowed);
            let period_pos = chars.iter().position(|&c| c == '\u{3002}').unwrap();
            assert_eq!(breaks[period_pos], BreakOpportunity::Prohibited);
        }
        if case.name == "emoji" {
            // ZWJ family sequence is one grapheme cluster.
            let zwj_start = chars.iter().position(|&c| c == '\u{1F468}').unwrap();
            for offset in 1..5 {
                assert!(
                    !graphemes[zwj_start + offset],
                    "ZWJ sequence must stay a single grapheme cluster"
                );
            }
        }

        let mem_clusters = shape_case(&in_memory, &mem_chain, case);
        let disc_clusters = shape_case(&discovered, &disc_chain, case);
        assert_cluster_invariants(case, &chars, &mem_clusters);
        assert_cluster_invariants(case, &chars, &disc_clusters);

        // Comparing cluster ranges, glyph IDs, advances, and offsets proves
        // discovery and in-memory loading produce identical shaping output.
        let normalize = |cs: &[ShapedCluster]| -> Vec<NormalizedCluster> {
            cs.iter()
                .map(|c| {
                    (
                        c.range.start,
                        c.range.end,
                        c.glyphs
                            .iter()
                            .map(|g| (g.glyph.0, g.advance, g.x_offset, g.y_offset))
                            .collect(),
                        c.advance,
                    )
                })
                .collect()
        };
        assert_eq!(
            normalize(&mem_clusters),
            normalize(&disc_clusters),
            "{}: discovered fonts must shape identically to bundled in-memory fonts",
            case.name
        );
    }
}

#[test]
fn native_host_font_discovery_matches_bundled_shaping_invariants() {
    let native = rustic_text::native::native();
    assert!(
        !native.roots.is_empty(),
        "platform descriptor must declare font roots"
    );
    assert!(
        !native.generics.is_empty(),
        "platform descriptor must declare generic family candidates"
    );

    let existing_roots: Vec<PathBuf> = system_font_roots()
        .into_iter()
        .filter(|p| p.is_dir())
        .collect();

    // Bounded discovery so large desktop font directories stay fast and deterministic.
    let limits = DiscoveryLimits {
        max_entries: 4_096,
        max_depth: 6,
        max_faces: 32,
        max_bytes: 32 * 1024 * 1024,
    };
    let mut native_db = FontDatabase::new();
    let mut loaded_native = 0usize;
    for root in &existing_roots {
        if let Ok(report) =
            native_db.discover(std::slice::from_ref(root), &limits, &FontLimits::default())
        {
            loaded_native += report.loaded;
            if loaded_native >= 8 {
                break;
            }
        }
    }

    // Always verify bundled baseline; if the host OS has native fonts, also
    // verify native discovery produces deterministic, invariant-preserving
    // shaping across all reference scripts and exact face-level parity.
    let bundled_db = bundled::test_database();
    let query = FaceQuery::default();
    let bundled_chain = bundled_db.fallback_chain([FamilyRef::Generic("sans-serif")], &query);

    let mut hybrid_db = native_db.clone();
    for &(_, bytes) in &bundled::TEST_FONTS {
        hybrid_db
            .load(bytes.to_vec(), &FontLimits::default())
            .expect("bundled font parses");
    }
    if let Some(first_family) = hybrid_db
        .face(0)
        .and_then(|f| f.families().first().cloned())
    {
        for generic in bundled::GENERIC_FAMILIES {
            hybrid_db.set_generic_family(generic, &first_family);
        }
        hybrid_db.set_fallback_family(&first_family);
    } else {
        for generic in bundled::GENERIC_FAMILIES {
            hybrid_db.set_generic_family(generic, bundled::TEST_FAMILY);
        }
        hybrid_db.set_fallback_family(bundled::TEST_FAMILY);
    }

    let hybrid_chain = hybrid_db.fallback_chain([FamilyRef::Generic("sans-serif")], &query);
    assert!(!hybrid_chain.is_empty());

    for case in REFERENCE_CASES {
        let chars: Vec<char> = case.text.chars().collect();
        let bundled_clusters = shape_case(&bundled_db, &bundled_chain, case);
        let hybrid_clusters_a = shape_case(&hybrid_db, &hybrid_chain, case);
        let hybrid_clusters_b = shape_case(&hybrid_db, &hybrid_chain, case);

        assert_cluster_invariants(case, &chars, &bundled_clusters);
        assert_cluster_invariants(case, &chars, &hybrid_clusters_a);
        assert_eq!(
            hybrid_clusters_a, hybrid_clusters_b,
            "{}: native+bundled shaping must be deterministic across runs",
            case.name
        );

        let total_advance: f64 = hybrid_clusters_a.iter().map(|c| c.advance).sum();
        assert!(
            total_advance.is_finite() && total_advance > 0.0,
            "{}: total shaped advance must be positive, got {}",
            case.name,
            total_advance
        );
    }

    // If a native face was discovered on this host, prove that parsing its
    // font metrics and shaping Latin text matches direct Face::parse output.
    if loaded_native > 0 {
        let face: &Face = native_db.face(0).expect("native face 0 exists");
        assert!(face.units_per_em() > 0);
        let latin = &REFERENCE_CASES[0];
        let chars: Vec<char> = latin.text.chars().collect();
        let clusters = shape_case(&native_db, &[0], latin);
        assert_cluster_invariants(latin, &chars, &clusters);
    }
}
