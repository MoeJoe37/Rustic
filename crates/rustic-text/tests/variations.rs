//! Variable fonts and feature settings (`text.color`, M9): axes, instance
//! coordinates, varied outlines and advances, and `font-feature-settings`.

use rustic_text::shape::{ShapeOptions, shape};
use rustic_text::{AxisSetting, FeatureSetting, FontDatabase, FontLimits, Variations};

const VARIABLE: &[u8] = include_bytes!("fonts/color/RusticVariableTest.ttf");

fn database() -> FontDatabase {
    let mut db = FontDatabase::new();
    db.load(VARIABLE.to_vec(), &FontLimits::default()).unwrap();
    db
}

fn options<'a>(variations: Variations<'a>, features: &'a [FeatureSetting]) -> ShapeOptions<'a> {
    ShapeOptions {
        size: 1000.0,
        rtl: false,
        letter_spacing: 0.0,
        word_spacing: 0.0,
        vertical: false,
        variations,
        features,
    }
}

/// The advance and ink right edge of `x` at `variations`.
fn x_metrics(variations: Variations<'_>) -> (f64, f64) {
    let db = database();
    let clusters = shape(&db, &[0], &['x'], &options(variations, &[])).unwrap();
    let cluster = &clusters[0];
    let face = db.face(0).unwrap();
    let outline = face
        .outline_at(cluster.glyphs[0].glyph, &cluster.coords)
        .unwrap();
    (cluster.advance, outline.bounds().unwrap().x_max)
}

#[test]
fn a_variable_face_reports_its_axes() {
    let db = database();
    let axes = db.face(0).unwrap().axes();
    assert_eq!(axes.len(), 2);
    assert_eq!(&axes[0].tag, b"wght");
    assert_eq!(
        (axes[0].min, axes[0].default, axes[0].max),
        (100.0, 400.0, 900.0)
    );
    assert_eq!(&axes[1].tag, b"opsz");
    // A static face has none.
    let mut db = FontDatabase::new();
    db.load(
        rustic_text::bundled::TEST_FONTS[0].1.to_vec(),
        &FontLimits::default(),
    )
    .unwrap();
    assert!(db.face(0).unwrap().axes().is_empty());
    assert!(
        db.face(0)
            .unwrap()
            .coords(&Variations {
                weight: Some(900.0),
                ..Variations::default()
            })
            .is_default()
    );
}

#[test]
fn font_weight_varies_outlines_and_advances() {
    let weight = |w| Variations {
        weight: Some(w),
        ..Variations::default()
    };
    assert_eq!(x_metrics(Variations::default()), (500.0, 450.0));
    assert_eq!(x_metrics(weight(400.0)), (500.0, 450.0));
    assert_eq!(x_metrics(weight(100.0)), (400.0, 350.0));
    assert_eq!(x_metrics(weight(900.0)), (700.0, 650.0));
    // Halfway between 400 and 900, and clamped outside the axis range.
    let (advance, ink) = x_metrics(weight(650.0));
    assert!((advance - 600.0).abs() < 1.0, "{advance}");
    assert!((ink - 550.0).abs() < 1.0, "{ink}");
    assert_eq!(x_metrics(weight(1000.0)), (700.0, 650.0));
    // The default instance has default coordinates.
    let db = database();
    assert!(db.face(0).unwrap().coords(&weight(400.0)).is_default());
    assert!(!db.face(0).unwrap().coords(&weight(700.0)).is_default());
}

#[test]
fn explicit_settings_override_automatic_axes() {
    let settings = [AxisSetting {
        tag: *b"wght",
        value: 100.0,
    }];
    let v = Variations {
        weight: Some(900.0),
        settings: &settings,
        ..Variations::default()
    };
    assert_eq!(x_metrics(v), (400.0, 350.0));
    // Unknown axes are ignored.
    let unknown = [AxisSetting {
        tag: *b"ZZZZ",
        value: 3.0,
    }];
    let v = Variations {
        settings: &unknown,
        ..Variations::default()
    };
    assert_eq!(x_metrics(v), (500.0, 450.0));
}

#[test]
fn optical_sizing_sets_the_opsz_axis() {
    let v = Variations {
        optical_size: Some(72.0),
        ..Variations::default()
    };
    assert_eq!(x_metrics(v), (450.0, 400.0));
}

#[test]
fn installed_variable_faces_match_any_weight_in_their_range() {
    let db = database();
    let face = db.face(0).unwrap();
    assert_eq!(face.weight_toward(700.0), 700.0);
    assert_eq!(face.weight_toward(50.0), 100.0);
    assert_eq!(face.weight_toward(950.0), 900.0);
}

#[test]
fn feature_settings_apply_after_the_default_features() {
    let db = database();
    let face = db.face(0).unwrap();
    let a = face.glyph_index('A').unwrap();
    let x = face.glyph_index('x').unwrap();
    let on = [FeatureSetting {
        tag: *b"ss01",
        value: 1,
    }];
    let glyph = |features: &[FeatureSetting]| {
        shape(&db, &[0], &['x'], &options(Variations::default(), features)).unwrap()[0].glyphs[0]
            .glyph
    };
    assert_eq!(glyph(&[]), x);
    assert_eq!(glyph(&on), a);
    let off = [FeatureSetting {
        tag: *b"ss01",
        value: 0,
    }];
    assert_eq!(glyph(&off), x);
}
