//! Integration tests for M11 `graphics.color` (color management, wide gamut,
//! HDR transfer functions, tone mapping, gamut mapping, and ICC profile parsing).

use rustic_paint::color_management::{
    ColorSpace, DISPLAY_P3_TO_XYZ_D65, GamutMapMethod, IccError, IccProfile, IccRenderingIntent,
    PQ_MAX_NITS, REC2020_TO_XYZ_D65, RgbaF32, SDR_REFERENCE_WHITE_NITS, SRGB_TO_XYZ_D65,
    ToneMapConfig, ToneMapOperator, XYZ_D65_TO_DISPLAY_P3, XYZ_D65_TO_REC2020, XYZ_D65_TO_SRGB,
    clip, convert_color, gamut_map, hlg_eotf, hlg_inverse_oetf, hlg_oetf, mat3_mul, pq_eotf,
    pq_eotf_sdr_normalized, pq_inverse_eotf, pq_inverse_eotf_sdr_normalized, rec2020_eotf,
    rec2020_oetf, soft_clip, srgb_eotf, srgb_oetf, tone_map,
};

fn approx_eq(a: f32, b: f32, eps: f32) -> bool {
    (a - b).abs() <= eps
}

fn approx_eq_f64(a: f64, b: f64, eps: f64) -> bool {
    (a - b).abs() <= eps
}

fn build_synthetic_icc(version_major: u8, use_mluc: bool) -> Vec<u8> {
    let mut tags: Vec<([u8; 4], Vec<u8>)> = Vec::new();

    let make_xyz = |x: f64, y: f64, z: f64| -> Vec<u8> {
        let mut buf = Vec::with_capacity(20);
        buf.extend_from_slice(b"XYZ ");
        buf.extend_from_slice(&[0u8; 4]);
        for v in [x, y, z] {
            let fixed = (v * 65_536.0).round() as i32;
            buf.extend_from_slice(&fixed.to_be_bytes());
        }
        buf
    };

    tags.push((*b"rXYZ", make_xyz(0.436_07, 0.222_49, 0.013_92)));
    tags.push((*b"gXYZ", make_xyz(0.385_06, 0.716_87, 0.097_08)));
    tags.push((*b"bXYZ", make_xyz(0.143_07, 0.060_61, 0.714_10)));
    tags.push((*b"wtpt", make_xyz(0.950_47, 1.000_00, 1.088_83)));

    if use_mluc {
        let text = "Rustic Display P3";
        let utf16: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
        let mut desc = Vec::new();
        desc.extend_from_slice(b"mluc");
        desc.extend_from_slice(&[0u8; 4]);
        desc.extend_from_slice(&1u32.to_be_bytes()); // record_count
        desc.extend_from_slice(&12u32.to_be_bytes()); // record_size
        desc.extend_from_slice(b"enUS");
        desc.extend_from_slice(&(utf16.len() as u32).to_be_bytes());
        desc.extend_from_slice(&28u32.to_be_bytes()); // offset from start of mluc tag
        desc.extend_from_slice(&utf16);
        tags.push((*b"desc", desc));
    } else {
        let text = b"Rustic sRGB v2\0";
        let mut desc = Vec::new();
        desc.extend_from_slice(b"desc");
        desc.extend_from_slice(&[0u8; 4]);
        desc.extend_from_slice(&(text.len() as u32).to_be_bytes());
        desc.extend_from_slice(text);
        tags.push((*b"desc", desc));
    }

    let header_and_table = 128 + 4 + tags.len() * 12;
    let mut data_offset = header_and_table;
    let mut table = Vec::new();
    let mut body = Vec::new();
    for (sig, payload) in &tags {
        table.extend_from_slice(sig);
        table.extend_from_slice(&(data_offset as u32).to_be_bytes());
        table.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        body.extend_from_slice(payload);
        data_offset += payload.len();
    }

    let total_size = data_offset as u32;
    let mut out = vec![0u8; 128];
    out[0..4].copy_from_slice(&total_size.to_be_bytes());
    out[8] = version_major;
    out[9] = 0x40; // minor 4, bugfix 0
    out[12..16].copy_from_slice(b"mntr");
    out[16..20].copy_from_slice(b"RGB ");
    out[20..24].copy_from_slice(b"XYZ ");
    out[36..40].copy_from_slice(b"acsp");
    out[64..68].copy_from_slice(&1u32.to_be_bytes()); // RelativeColorimetric
    out.extend_from_slice(&(tags.len() as u32).to_be_bytes());
    out.extend_from_slice(&table);
    out.extend_from_slice(&body);
    out
}

#[test]
fn transfer_functions_round_trip_accurately() {
    for &v in &[-0.25f32, 0.0, 0.001, 0.04045, 0.18, 0.5, 0.85, 1.0, 1.5] {
        let lin = srgb_eotf(v);
        let enc = srgb_oetf(lin);
        assert!(
            approx_eq(v, enc, 1e-5),
            "sRGB round-trip failed for {v}: {enc}"
        );

        let rlin = rec2020_eotf(v);
        let renc = rec2020_oetf(rlin);
        assert!(
            approx_eq(v, renc, 1e-5),
            "Rec2020 round-trip failed for {v}: {renc}"
        );
    }

    for &sig in &[0.0f32, 0.05, 0.25, 0.5081, 0.5807, 0.75, 1.0] {
        let lin = pq_eotf(sig);
        let back = pq_inverse_eotf(lin);
        assert!(
            approx_eq(sig, back, 1e-5),
            "PQ round-trip failed for {sig}: {back}"
        );
    }

    // 203 nits SDR reference white corresponds to PQ signal ~0.5807.
    let sdr_white_pq = pq_inverse_eotf_sdr_normalized(1.0);
    assert!(
        approx_eq(sdr_white_pq, 0.5807, 1e-3),
        "sdr_white_pq={sdr_white_pq}"
    );
    assert!(approx_eq(pq_eotf_sdr_normalized(sdr_white_pq), 1.0, 1e-4));
    assert!(approx_eq(pq_eotf(1.0) * PQ_MAX_NITS, PQ_MAX_NITS, 1e-2));
    assert!(approx_eq(
        pq_eotf_sdr_normalized(1.0),
        PQ_MAX_NITS / SDR_REFERENCE_WHITE_NITS,
        1e-2
    ));

    for &e in &[0.0f32, 0.01, 0.0833, 0.25, 0.5, 0.75, 1.0] {
        let sig = hlg_oetf(e);
        let back = hlg_inverse_oetf(sig);
        assert!(
            approx_eq(e, back, 1e-5),
            "HLG round-trip failed for {e}: {back}"
        );
    }

    // HLG EOTF on black and white.
    assert_eq!(hlg_eotf([0.0, 0.0, 0.0], 1.2), [0.0, 0.0, 0.0]);
    let white_hlg = hlg_eotf([1.0, 1.0, 1.0], 1.2);
    assert!(approx_eq(white_hlg[0], 1.0, 1e-4));
}

#[test]
fn chromaticity_matrices_are_exact_inverses() {
    let pairs = [
        (&SRGB_TO_XYZ_D65, &XYZ_D65_TO_SRGB),
        (&DISPLAY_P3_TO_XYZ_D65, &XYZ_D65_TO_DISPLAY_P3),
        (&REC2020_TO_XYZ_D65, &XYZ_D65_TO_REC2020),
    ];
    for (fwd, inv) in pairs {
        for basis in [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]] {
            let xyz = mat3_mul(fwd, basis);
            let back = mat3_mul(inv, xyz);
            for i in 0..3 {
                assert!(approx_eq_f64(back[i], basis[i], 1e-9));
            }
        }
        // D65 white point Y == 1.0.
        let d65 = mat3_mul(fwd, [1.0, 1.0, 1.0]);
        assert!(approx_eq_f64(d65[1], 1.0, 1e-6));
    }
}

#[test]
fn convert_color_round_trips_all_spaces() {
    let spaces = [
        ColorSpace::Srgb,
        ColorSpace::LinearSrgb,
        ColorSpace::DisplayP3,
        ColorSpace::Rec2020,
        ColorSpace::Rec2020Pq,
        ColorSpace::Rec2020Hlg,
    ];
    let sample = RgbaF32::new(0.65, 0.35, 0.2, 0.8);
    for &dst in &spaces {
        let converted = convert_color(sample, ColorSpace::Srgb, dst);
        assert_eq!(converted.a, sample.a);
        let back = convert_color(converted, dst, ColorSpace::Srgb);
        assert!(
            approx_eq(back.r, sample.r, 1e-3)
                && approx_eq(back.g, sample.g, 1e-3)
                && approx_eq(back.b, sample.b, 1e-3),
            "round-trip Srgb -> {dst:?} -> Srgb drifted: {back:?}"
        );
    }

    // Wide-gamut Display-P3 pure red exceeds sRGB gamut (r > 1.0, g < 0.0).
    let p3_red = RgbaF32::rgb(1.0, 0.0, 0.0);
    let in_srgb = convert_color(p3_red, ColorSpace::DisplayP3, ColorSpace::Srgb);
    assert!(in_srgb.r > 1.05);
    assert!(in_srgb.g < -0.1);
}

#[test]
fn gamut_mapping_clip_and_luminance_preserving_soft_clip() {
    let p3_red_in_linear_srgb = convert_color(
        RgbaF32::rgb(1.0, 0.0, 0.0),
        ColorSpace::DisplayP3,
        ColorSpace::LinearSrgb,
    );

    let clipped = gamut_map(p3_red_in_linear_srgb, GamutMapMethod::Clip);
    assert_eq!(clipped, clip(p3_red_in_linear_srgb));
    assert!(clipped.r >= 0.0 && clipped.r <= 1.0);
    assert!(clipped.g >= 0.0 && clipped.g <= 1.0);
    assert!(clipped.b >= 0.0 && clipped.b <= 1.0);

    let soft = gamut_map(p3_red_in_linear_srgb, GamutMapMethod::SoftClip);
    assert_eq!(soft, soft_clip(p3_red_in_linear_srgb));
    assert!(soft.r >= 0.0 && soft.r <= 1.0);
    assert!(soft.g >= 0.0 && soft.g <= 1.0);
    assert!(soft.b >= 0.0 && soft.b <= 1.0);

    // Luminance must be preserved by soft_clip.
    let luma = |c: RgbaF32| 0.212_639 * c.r + 0.715_168_7 * c.g + 0.072_192_32 * c.b;
    assert!(approx_eq(luma(p3_red_in_linear_srgb), luma(soft), 1e-4));

    // NaN/Inf inputs are sanitized.
    let bad = RgbaF32::new(f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::NAN);
    assert_eq!(clip(bad), RgbaF32::new(0.0, 0.0, 0.0, 0.0));
    assert_eq!(soft_clip(bad), RgbaF32::new(0.0, 0.0, 0.0, 0.0));
}

#[test]
fn hdr_tone_mapping_compresses_extended_range_monotonically() {
    for operator in [
        ToneMapOperator::Reinhard,
        ToneMapOperator::AcesFilmic,
        ToneMapOperator::Hable,
    ] {
        let cfg = ToneMapConfig {
            operator,
            max_content_light_level: 1_000.0,
            target_peak_nits: 203.0,
        };
        let mut prev = -1.0f32;
        for &v in &[0.0f32, 0.18, 0.5, 1.0, 2.0, 4.92, 10.0, 49.0] {
            let mapped = tone_map(RgbaF32::new(v, v, v, 0.5), cfg);
            assert!(
                mapped.r >= 0.0 && mapped.r <= 1.0,
                "{operator:?} out of [0,1]: {mapped:?}"
            );
            assert!(mapped.r >= prev - 1e-6, "{operator:?} not monotonic at {v}");
            assert_eq!(mapped.a, 0.5);
            prev = mapped.r;
        }
        // Extended HDR (> 1.0) compresses cleanly into (0, 1].
        let bright = tone_map(RgbaF32::rgb(5.0, 2.0, 0.5), cfg);
        assert!(bright.r > bright.g && bright.g > bright.b);
        assert!(bright.r <= 1.0);
    }
}

#[test]
fn icc_profile_parses_v2_and_v4_profiles() {
    let v2 = build_synthetic_icc(2, false);
    let parsed_v2 = IccProfile::parse(&v2, 64 * 1024).expect("valid v2 ICC");
    assert_eq!(parsed_v2.version_major, 2);
    assert_eq!(parsed_v2.version_minor, 4);
    assert_eq!(parsed_v2.color_space, *b"RGB ");
    assert_eq!(parsed_v2.pcs, *b"XYZ ");
    assert_eq!(
        parsed_v2.rendering_intent,
        IccRenderingIntent::RelativeColorimetric
    );
    assert_eq!(parsed_v2.description.as_deref(), Some("Rustic sRGB v2"));
    let mat = parsed_v2.to_xyz_matrix().expect("rXYZ/gXYZ/bXYZ present");
    assert!(approx_eq_f64(mat[0][0], 0.436_07, 1e-4));
    assert!(approx_eq_f64(parsed_v2.white_point.unwrap().y, 1.0, 1e-4));

    let v4 = build_synthetic_icc(4, true);
    let parsed_v4 = IccProfile::parse(&v4, 64 * 1024).expect("valid v4 ICC");
    assert_eq!(parsed_v4.version_major, 4);
    assert_eq!(parsed_v4.description.as_deref(), Some("Rustic Display P3"));
}

#[test]
fn icc_profile_rejects_malformed_and_oversized_inputs() {
    let valid = build_synthetic_icc(4, true);

    // Exceeds caller max_bytes budget.
    assert_eq!(
        IccProfile::parse(&valid, valid.len() - 1),
        Err(IccError::ExceedsLimit)
    );

    // Truncated header.
    assert_eq!(
        IccProfile::parse(&valid[..64], 1024),
        Err(IccError::Truncated)
    );

    // Bad "acsp" magic signature.
    let mut bad_sig = valid.clone();
    bad_sig[36..40].copy_from_slice(b"NOPE");
    assert_eq!(
        IccProfile::parse(&bad_sig, 64 * 1024),
        Err(IccError::InvalidHeader)
    );

    // Unsupported ICC major version (e.g. version 9).
    let mut bad_ver = valid.clone();
    bad_ver[8] = 9;
    assert_eq!(
        IccProfile::parse(&bad_ver, 64 * 1024),
        Err(IccError::InvalidHeader)
    );

    // Invalid rendering intent (> 3).
    let mut bad_intent = valid.clone();
    bad_intent[64..68].copy_from_slice(&99u32.to_be_bytes());
    assert_eq!(
        IccProfile::parse(&bad_intent, 64 * 1024),
        Err(IccError::InvalidHeader)
    );

    // Excessive tag count (> MAX_ICC_TAGS).
    let mut too_many_tags = valid.clone();
    too_many_tags[128..132].copy_from_slice(&500u32.to_be_bytes());
    assert_eq!(
        IccProfile::parse(&too_many_tags, 64 * 1024),
        Err(IccError::ExceedsLimit)
    );

    // Tag offset overflowing / out of bounds.
    let mut bad_tag_off = valid.clone();
    bad_tag_off[136..140].copy_from_slice(&u32::MAX.to_be_bytes());
    assert_eq!(
        IccProfile::parse(&bad_tag_off, 64 * 1024),
        Err(IccError::InvalidTag)
    );

    // Tag offset pointing inside the 128-byte header.
    let mut header_overlap = valid.clone();
    header_overlap[136..140].copy_from_slice(&16u32.to_be_bytes());
    assert_eq!(
        IccProfile::parse(&header_overlap, 64 * 1024),
        Err(IccError::InvalidTag)
    );
}
