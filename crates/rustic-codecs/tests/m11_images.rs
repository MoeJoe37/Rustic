//! Integration tests for M11 `graphics.images`: APNG decoding, AVIF ISO-BMFF +
//! AV1 OBU parsing, and reviewed HEIF / JPEG XL codec policy (ADR 0113).

use rustic_base::CancellationToken;
use rustic_codecs::apng::{ApngError, ApngLimits, BlendOp, DisposeOp, decode_apng};
use rustic_codecs::avif::{
    AvifError, AvifLimits, CODEC_POLICY_ADR, ChromaSubsampling, CodecFormatDecision,
    DeclinedCodecFormat, ImageCodecFormat, NclxColorInfo, evaluate_image_format, parse_avif,
};

// ---------------------------------------------------------------------------
// Helpers for building valid synthetic APNG files
// ---------------------------------------------------------------------------

fn crc32(kind: &[u8], data: &[u8]) -> u32 {
    let mut c = 0xffff_ffffu32;
    for &b in kind.iter().chain(data) {
        c ^= u32::from(b);
        for _ in 0..8 {
            c = if (c & 1) != 0 {
                0xedb8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
    }
    c ^ 0xffff_ffff
}

fn adler32(data: &[u8]) -> u32 {
    let mut s1 = 1u32;
    let mut s2 = 0u32;
    for &b in data {
        s1 = (s1 + u32::from(b)) % 65_521;
        s2 = (s2 + s1) % 65_521;
    }
    (s2 << 16) | s1
}

/// Wrap raw bytes in a valid zlib stream using uncompressed DEFLATE stored blocks.
fn zlib_store(raw: &[u8]) -> Vec<u8> {
    assert!(raw.len() <= 65_535);
    let mut out = Vec::with_capacity(raw.len() + 11);
    out.push(0x78); // CMF: deflate, 32K window
    out.push(0x01); // FLG: check bits so (0x7801 % 31 == 0)
    out.push(0x01); // BFINAL=1, BTYPE=00 (stored)
    let len = raw.len() as u16;
    let nlen = !len;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&nlen.to_le_bytes());
    out.extend_from_slice(raw);
    out.extend_from_slice(&adler32(raw).to_be_bytes());
    out
}

fn push_chunk(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
    out.extend_from_slice(&crc32(kind, body).to_be_bytes());
}

fn encode_rgba_scanlines(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
    let mut row = Vec::with_capacity(1 + width as usize * 4);
    row.push(0u8); // Filter None
    for _ in 0..width {
        row.extend_from_slice(&rgba);
    }
    let mut raw = Vec::with_capacity(row.len() * height as usize);
    for _ in 0..height {
        raw.extend_from_slice(&row);
    }
    zlib_store(&raw)
}

#[allow(
    clippy::too_many_arguments,
    reason = "test helper mirrors APNG fcTL fields directly"
)]
fn fctl_body(
    seq: u32,
    w: u32,
    h: u32,
    x: u32,
    y: u32,
    delay_num: u16,
    delay_den: u16,
    dispose: u8,
    blend: u8,
) -> Vec<u8> {
    let mut b = Vec::with_capacity(26);
    b.extend_from_slice(&seq.to_be_bytes());
    b.extend_from_slice(&w.to_be_bytes());
    b.extend_from_slice(&h.to_be_bytes());
    b.extend_from_slice(&x.to_be_bytes());
    b.extend_from_slice(&y.to_be_bytes());
    b.extend_from_slice(&delay_num.to_be_bytes());
    b.extend_from_slice(&delay_den.to_be_bytes());
    b.push(dispose);
    b.push(blend);
    b
}

fn build_multi_frame_apng() -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");

    // IHDR: 2x2 RGBA8
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&2u32.to_be_bytes());
    ihdr.extend_from_slice(&2u32.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    push_chunk(&mut out, b"IHDR", &ihdr);

    // acTL: 3 frames, infinite loop (0)
    let mut actl = Vec::new();
    actl.extend_from_slice(&3u32.to_be_bytes());
    actl.extend_from_slice(&0u32.to_be_bytes());
    push_chunk(&mut out, b"acTL", &actl);

    // Frame 0 (seq 0): full 2x2 opaque red, DisposeOp::None, BlendOp::Source, delay 10/100s
    push_chunk(&mut out, b"fcTL", &fctl_body(0, 2, 2, 0, 0, 10, 0, 0, 0));
    push_chunk(
        &mut out,
        b"IDAT",
        &encode_rgba_scanlines(2, 2, [255, 0, 0, 255]),
    );

    // Frame 1 (seq 1 + fdAT seq 2): 1x1 semi-transparent green at (1, 0),
    // BlendOp::Over (blends over red), DisposeOp::Previous (reverts to frame 0 before frame 2)
    push_chunk(&mut out, b"fcTL", &fctl_body(1, 1, 1, 1, 0, 1, 20, 2, 1));
    let mut fdat1 = 2u32.to_be_bytes().to_vec();
    fdat1.extend_from_slice(&encode_rgba_scanlines(1, 1, [0, 255, 0, 128]));
    push_chunk(&mut out, b"fdAT", &fdat1);

    // Frame 2 (seq 3 + fdAT seq 4): 1x1 opaque blue at (0, 1),
    // BlendOp::Source, DisposeOp::Background
    push_chunk(&mut out, b"fcTL", &fctl_body(3, 1, 1, 0, 1, 25, 100, 1, 0));
    let mut fdat2 = 4u32.to_be_bytes().to_vec();
    fdat2.extend_from_slice(&encode_rgba_scanlines(1, 1, [0, 0, 255, 255]));
    push_chunk(&mut out, b"fdAT", &fdat2);

    push_chunk(&mut out, b"IEND", &[]);
    out
}

#[test]
fn apng_decodes_multi_frame_with_dispose_and_blend() {
    let bytes = build_multi_frame_apng();
    let anim = decode_apng(&bytes, ApngLimits::default(), &CancellationToken::default())
        .expect("valid multi-frame APNG");

    assert_eq!(anim.width, 2);
    assert_eq!(anim.height, 2);
    assert_eq!(anim.num_plays, 0);
    assert_eq!(anim.frames.len(), 3);

    // Frame 0: 10/100s = 100ms, all pixels opaque red.
    assert_eq!(anim.frames[0].delay_ms, 100);
    assert_eq!(anim.frames[0].dispose_op, DisposeOp::None);
    assert_eq!(anim.frames[0].blend_op, BlendOp::Source);
    assert_eq!(&anim.frames[0].image.pixels[0..4], &[255, 0, 0, 255]);
    assert_eq!(&anim.frames[0].image.pixels[4..8], &[255, 0, 0, 255]);

    // Frame 1: 1/20s = 50ms, pixel (1,0) blended green@128 over red@255 -> ~(127, 128, 0, 255).
    assert_eq!(anim.frames[1].delay_ms, 50);
    assert_eq!(anim.frames[1].dispose_op, DisposeOp::Previous);
    assert_eq!(anim.frames[1].blend_op, BlendOp::Over);
    let p10 = &anim.frames[1].image.pixels[4..8];
    assert!(p10[0] >= 126 && p10[0] <= 128, "blended r={}", p10[0]);
    assert!(p10[1] >= 127 && p10[1] <= 129, "blended g={}", p10[1]);
    assert_eq!(p10[2], 0);
    assert_eq!(p10[3], 255);

    // Frame 2: DisposeOp::Previous restored pixel (1,0) back to opaque red, and (0,1) is blue.
    assert_eq!(anim.frames[2].delay_ms, 250);
    assert_eq!(&anim.frames[2].image.pixels[4..8], &[255, 0, 0, 255]);
    assert_eq!(&anim.frames[2].image.pixels[8..12], &[0, 0, 255, 255]);

    let generic = anim.into_animation();
    assert_eq!(generic.frames.len(), 3);
    assert_eq!(generic.loop_count, 0);
}

#[test]
fn apng_rejects_bad_sequence_bounds_and_limits() {
    // 1. Out-of-order / gapped sequence number.
    let mut bad_seq = Vec::new();
    bad_seq.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    push_chunk(
        &mut bad_seq,
        b"IHDR",
        &[0, 0, 0, 2, 0, 0, 0, 2, 8, 6, 0, 0, 0],
    );
    push_chunk(&mut bad_seq, b"acTL", &[0, 0, 0, 1, 0, 0, 0, 0]);
    push_chunk(
        &mut bad_seq,
        b"fcTL",
        &fctl_body(1, 2, 2, 0, 0, 1, 10, 0, 0),
    );
    push_chunk(
        &mut bad_seq,
        b"IDAT",
        &encode_rgba_scanlines(2, 2, [0, 0, 0, 255]),
    );
    push_chunk(&mut bad_seq, b"IEND", &[]);
    assert_eq!(
        decode_apng(
            &bad_seq,
            ApngLimits::default(),
            &CancellationToken::default()
        ),
        Err(ApngError::InvalidSequence)
    );

    // 2. Subframe exceeds canvas bounds.
    let mut bad_bounds = Vec::new();
    bad_bounds.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    push_chunk(
        &mut bad_bounds,
        b"IHDR",
        &[0, 0, 0, 2, 0, 0, 0, 2, 8, 6, 0, 0, 0],
    );
    push_chunk(&mut bad_bounds, b"acTL", &[0, 0, 0, 2, 0, 0, 0, 0]);
    push_chunk(
        &mut bad_bounds,
        b"fcTL",
        &fctl_body(0, 2, 2, 0, 0, 1, 10, 0, 0),
    );
    push_chunk(
        &mut bad_bounds,
        b"IDAT",
        &encode_rgba_scanlines(2, 2, [0, 0, 0, 255]),
    );
    // x_offset=2, width=1 exceeds canvas_width=2.
    push_chunk(
        &mut bad_bounds,
        b"fcTL",
        &fctl_body(1, 1, 1, 2, 0, 1, 10, 0, 0),
    );
    let mut fdat = 2u32.to_be_bytes().to_vec();
    fdat.extend_from_slice(&encode_rgba_scanlines(1, 1, [255, 255, 255, 255]));
    push_chunk(&mut bad_bounds, b"fdAT", &fdat);
    push_chunk(&mut bad_bounds, b"IEND", &[]);
    assert_eq!(
        decode_apng(
            &bad_bounds,
            ApngLimits::default(),
            &CancellationToken::default()
        ),
        Err(ApngError::InvalidBounds)
    );

    // 3. Enforce max_frames and max_total_bytes limits.
    let valid = build_multi_frame_apng();
    assert_eq!(
        decode_apng(
            &valid,
            ApngLimits {
                max_frames: 2,
                ..ApngLimits::default()
            },
            &CancellationToken::default()
        ),
        Err(ApngError::Limit)
    );
    assert_eq!(
        decode_apng(
            &valid,
            ApngLimits {
                max_total_bytes: 32,
                ..ApngLimits::default()
            },
            &CancellationToken::default()
        ),
        Err(ApngError::Limit)
    );
}

// ---------------------------------------------------------------------------
// Helpers for building valid synthetic AVIF (ISO-BMFF + AV1 OBU) files
// ---------------------------------------------------------------------------

struct BitWriter {
    bytes: Vec<u8>,
    cur: u8,
    bits_in_cur: u8,
}

impl BitWriter {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            cur: 0,
            bits_in_cur: 0,
        }
    }

    fn write_bits(&mut self, val: u32, n: u8) {
        for i in (0..n).rev() {
            let bit = ((val >> i) & 1) as u8;
            self.cur = (self.cur << 1) | bit;
            self.bits_in_cur += 1;
            if self.bits_in_cur == 8 {
                self.bytes.push(self.cur);
                self.cur = 0;
                self.bits_in_cur = 0;
            }
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bits_in_cur > 0 {
            self.cur <<= 8 - self.bits_in_cur;
            self.bytes.push(self.cur);
        }
        self.bytes
    }
}

fn make_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + body.len());
    out.extend_from_slice(&((8 + body.len()) as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
    out
}

fn make_full_box(kind: &[u8; 4], version: u8, flags: [u8; 3], body: &[u8]) -> Vec<u8> {
    let mut full = Vec::with_capacity(4 + body.len());
    full.push(version);
    full.extend_from_slice(&flags);
    full.extend_from_slice(body);
    make_box(kind, &full)
}

fn build_av1_bitstream(width: u32, height: u32, high_bitdepth: bool) -> Vec<u8> {
    let mut bw = BitWriter::new();
    bw.write_bits(0, 3); // seq_profile = 0 (Main, 4:2:0)
    bw.write_bits(1, 1); // still_picture = 1
    bw.write_bits(1, 1); // reduced_still_picture_header = 1
    bw.write_bits(4, 5); // seq_level_idx_0
    bw.write_bits(11, 4); // frame_width_bits_minus_1 -> 12 bits
    bw.write_bits(11, 4); // frame_height_bits_minus_1 -> 12 bits
    bw.write_bits(width - 1, 12);
    bw.write_bits(height - 1, 12);
    bw.write_bits(0, 1); // use_128x128_superblock
    bw.write_bits(0, 1); // enable_filter_intra
    bw.write_bits(0, 1); // enable_intra_edge_filter
    bw.write_bits(0, 1); // enable_superres
    bw.write_bits(1, 1); // enable_cdef
    bw.write_bits(0, 1); // enable_restoration
    // color_config()
    bw.write_bits(u32::from(high_bitdepth), 1); // high_bitdepth (10-bit if true)
    bw.write_bits(0, 1); // mono_chrome = 0
    bw.write_bits(1, 1); // color_description_present_flag = 1
    bw.write_bits(9, 8); // BT.2020 primaries
    bw.write_bits(16, 8); // PQ transfer (ST 2084)
    bw.write_bits(9, 8); // BT.2020 NCL matrix
    bw.write_bits(1, 1); // full_range = true
    let seq_payload = bw.finish();

    let mut bitstream = Vec::new();
    // OBU_SEQUENCE_HEADER (type=1), has_size_field=1 -> (1 << 3) | 0x02 = 0x0a
    bitstream.push(0x0a);
    bitstream.push(seq_payload.len() as u8);
    bitstream.extend_from_slice(&seq_payload);

    // OBU_FRAME (type=6), has_size_field=1 -> (6 << 3) | 0x02 = 0x32
    let dummy_frame = [0x10u8, 0x20, 0x30, 0x40];
    bitstream.push(0x32);
    bitstream.push(dummy_frame.len() as u8);
    bitstream.extend_from_slice(&dummy_frame);

    bitstream
}

fn build_synthetic_avif(ispe_w: u32, ispe_h: u32, obu_w: u32, obu_h: u32) -> Vec<u8> {
    let mut ftyp_body = Vec::new();
    ftyp_body.extend_from_slice(b"avif");
    ftyp_body.extend_from_slice(&0u32.to_be_bytes());
    ftyp_body.extend_from_slice(b"mif1");
    ftyp_body.extend_from_slice(b"miaf");
    let ftyp = make_box(b"ftyp", &ftyp_body);

    let av1_payload = build_av1_bitstream(obu_w, obu_h, true);

    // Build meta children with placeholder iloc offset, then patch exact mdat offset.
    let mut hdlr_body = vec![0u8; 4]; // pre_defined
    hdlr_body.extend_from_slice(b"pict");
    hdlr_body.extend_from_slice(&[0u8; 12]);
    hdlr_body.push(0); // empty name
    let hdlr = make_full_box(b"hdlr", 0, [0, 0, 0], &hdlr_body);

    let pitm = make_full_box(b"pitm", 0, [0, 0, 0], &1u16.to_be_bytes());

    let mut infe_body = Vec::new();
    infe_body.extend_from_slice(&1u16.to_be_bytes()); // item_id
    infe_body.extend_from_slice(&0u16.to_be_bytes()); // protection
    infe_body.extend_from_slice(b"av01");
    let infe = make_full_box(b"infe", 2, [0, 0, 0], &infe_body);
    let mut iinf_body = 1u16.to_be_bytes().to_vec();
    iinf_body.extend_from_slice(&infe);
    let iinf = make_full_box(b"iinf", 0, [0, 0, 0], &iinf_body);

    // Properties inside ipco: 1=ispe, 2=av1C, 3=colr(nclx), 4=pixi
    let mut ispe_body = Vec::new();
    ispe_body.extend_from_slice(&ispe_w.to_be_bytes());
    ispe_body.extend_from_slice(&ispe_h.to_be_bytes());
    let ispe = make_full_box(b"ispe", 0, [0, 0, 0], &ispe_body);

    // av1C: marker=1, ver=1 (0x81), profile=0 level=4 (0x04), high_bitdepth=1, 4:2:0 (0x4c), 0x00
    let av1c = make_box(b"av1C", &[0x81, 0x04, 0x4c, 0x00]);

    let mut colr_body = b"nclx".to_vec();
    colr_body.extend_from_slice(&9u16.to_be_bytes()); // BT.2020
    colr_body.extend_from_slice(&16u16.to_be_bytes()); // PQ
    colr_body.extend_from_slice(&9u16.to_be_bytes()); // BT.2020 NCL
    colr_body.push(0x80); // full range
    let colr = make_box(b"colr", &colr_body);

    let pixi = make_full_box(b"pixi", 0, [0, 0, 0], &[3, 10, 10, 10]);

    let mut ipco_body = Vec::new();
    ipco_body.extend_from_slice(&ispe);
    ipco_body.extend_from_slice(&av1c);
    ipco_body.extend_from_slice(&colr);
    ipco_body.extend_from_slice(&pixi);
    let ipco = make_box(b"ipco", &ipco_body);

    let mut ipma_body = Vec::new();
    ipma_body.extend_from_slice(&1u32.to_be_bytes()); // 1 item
    ipma_body.extend_from_slice(&1u16.to_be_bytes()); // item_id = 1
    ipma_body.push(4); // 4 properties
    ipma_body.extend_from_slice(&[0x81, 0x82, 0x03, 0x84]); // essential flags + 1-based indices 1..=4
    let ipma = make_full_box(b"ipma", 0, [0, 0, 0], &ipma_body);

    let mut iprp_body = Vec::new();
    iprp_body.extend_from_slice(&ipco);
    iprp_body.extend_from_slice(&ipma);
    let iprp = make_box(b"iprp", &iprp_body);

    let build_iloc = |mdat_payload_offset: u32| -> Vec<u8> {
        let mut b = Vec::new();
        b.push(0x44); // offset_size=4, length_size=4
        b.push(0x00); // base_offset_size=0
        b.extend_from_slice(&1u16.to_be_bytes()); // item_count = 1
        b.extend_from_slice(&1u16.to_be_bytes()); // item_id = 1
        b.extend_from_slice(&0u16.to_be_bytes()); // data_reference_index = 0
        b.extend_from_slice(&1u16.to_be_bytes()); // extent_count = 1
        b.extend_from_slice(&mdat_payload_offset.to_be_bytes());
        b.extend_from_slice(&(av1_payload.len() as u32).to_be_bytes());
        make_full_box(b"iloc", 0, [0, 0, 0], &b)
    };

    // First pass to compute exact byte offset of mdat payload.
    let iloc_placeholder = build_iloc(0);
    let mut meta_inner = Vec::new();
    meta_inner.extend_from_slice(&hdlr);
    meta_inner.extend_from_slice(&pitm);
    meta_inner.extend_from_slice(&iinf);
    meta_inner.extend_from_slice(&iloc_placeholder);
    meta_inner.extend_from_slice(&iprp);
    let meta_len = make_full_box(b"meta", 0, [0, 0, 0], &meta_inner).len();
    let mdat_payload_offset = (ftyp.len() + meta_len + 8) as u32;

    let iloc = build_iloc(mdat_payload_offset);
    let mut meta_inner_final = Vec::new();
    meta_inner_final.extend_from_slice(&hdlr);
    meta_inner_final.extend_from_slice(&pitm);
    meta_inner_final.extend_from_slice(&iinf);
    meta_inner_final.extend_from_slice(&iloc);
    meta_inner_final.extend_from_slice(&iprp);
    let meta = make_full_box(b"meta", 0, [0, 0, 0], &meta_inner_final);
    let mdat = make_box(b"mdat", &av1_payload);

    let mut file = Vec::new();
    file.extend_from_slice(&ftyp);
    file.extend_from_slice(&meta);
    file.extend_from_slice(&mdat);
    file
}

#[test]
fn avif_parses_isobmff_and_av1_obu_headers() {
    let data = build_synthetic_avif(320, 180, 320, 180);
    let img = parse_avif(&data, AvifLimits::default(), &CancellationToken::default())
        .expect("valid synthetic AVIF");

    assert_eq!(img.major_brand, *b"avif");
    assert!(img.compatible_brands.contains(b"mif1"));
    assert_eq!(img.width, 320);
    assert_eq!(img.height, 180);
    assert_eq!(img.primary_item_id, 1);
    assert_eq!(img.bit_depth, 10);
    assert_eq!(img.subsampling, ChromaSubsampling::Yuv420);
    assert_eq!(img.pixel_bits, vec![10, 10, 10]);
    assert_eq!(
        img.nclx,
        Some(NclxColorInfo {
            colour_primaries: 9,
            transfer_characteristics: 16,
            matrix_coefficients: 9,
            full_range: true,
        })
    );
    assert!(img.obu_summary.has_sequence_header);
    assert!(img.obu_summary.has_frame);
    assert_eq!(img.obu_summary.obu_count, 2);
    assert!(!img.payload.is_empty());
}

#[test]
fn avif_rejects_malformed_truncated_mismatched_and_over_limit_inputs() {
    let valid = build_synthetic_avif(320, 180, 320, 180);

    // Truncated file.
    assert_eq!(
        parse_avif(
            &valid[..valid.len() - 4],
            AvifLimits::default(),
            &CancellationToken::default()
        ),
        Err(AvifError::Truncated)
    );

    // Non-AVIF ftyp brand (e.g. HEIC).
    let mut heic = valid.clone();
    heic[8..12].copy_from_slice(b"heic");
    assert_eq!(
        parse_avif(&heic, AvifLimits::default(), &CancellationToken::default()),
        Err(AvifError::Signature)
    );

    // Mismatch between `ispe` and `OBU_SEQUENCE_HEADER` dimensions.
    let mismatch = build_synthetic_avif(320, 180, 640, 360);
    assert_eq!(
        parse_avif(
            &mismatch,
            AvifLimits::default(),
            &CancellationToken::default()
        ),
        Err(AvifError::Invalid)
    );

    // Budget limits: max_width, max_boxes, max_payload_bytes.
    assert_eq!(
        parse_avif(
            &valid,
            AvifLimits {
                max_width: 128,
                ..AvifLimits::default()
            },
            &CancellationToken::default()
        ),
        Err(AvifError::Limit)
    );
    assert_eq!(
        parse_avif(
            &valid,
            AvifLimits {
                max_boxes: 4,
                ..AvifLimits::default()
            },
            &CancellationToken::default()
        ),
        Err(AvifError::Limit)
    );
    assert_eq!(
        parse_avif(
            &valid,
            AvifLimits {
                max_payload_bytes: 4,
                ..AvifLimits::default()
            },
            &CancellationToken::default()
        ),
        Err(AvifError::Limit)
    );
}

#[test]
fn codec_policy_supports_core_formats_and_declines_heif_and_jxl() {
    assert_eq!(
        evaluate_image_format(b"image/png"),
        CodecFormatDecision::Supported {
            format: ImageCodecFormat::Png
        }
    );
    assert_eq!(
        evaluate_image_format(b"image/apng"),
        CodecFormatDecision::Supported {
            format: ImageCodecFormat::Apng
        }
    );
    assert_eq!(
        evaluate_image_format(&build_multi_frame_apng()),
        CodecFormatDecision::Supported {
            format: ImageCodecFormat::Apng
        }
    );
    assert_eq!(
        evaluate_image_format(b"image/jpeg; quality=90"),
        CodecFormatDecision::Supported {
            format: ImageCodecFormat::Jpeg
        }
    );
    assert_eq!(
        evaluate_image_format(b"GIF89a"),
        CodecFormatDecision::Supported {
            format: ImageCodecFormat::Gif
        }
    );
    assert_eq!(
        evaluate_image_format(b"RIFF\0\0\0\0WEBPVP8 "),
        CodecFormatDecision::Supported {
            format: ImageCodecFormat::WebP
        }
    );
    assert_eq!(
        evaluate_image_format(&build_synthetic_avif(64, 64, 64, 64)),
        CodecFormatDecision::Supported {
            format: ImageCodecFormat::Avif
        }
    );

    // HEIF / HEIC declined with ADR 0113 citation (both MIME and ftyp magic).
    for input in [
        b"image/heif".as_slice(),
        b"image/heic".as_slice(),
        b"\x00\x00\x00\x18ftypheic\x00\x00\x00\x00mif1heic".as_slice(),
    ] {
        match evaluate_image_format(input) {
            CodecFormatDecision::Declined {
                format: DeclinedCodecFormat::Heif,
                reason,
                adr,
            } => {
                assert!(reason.contains("HEVC"));
                assert_eq!(adr, CODEC_POLICY_ADR);
            }
            other => panic!("expected HEIF Declined for {input:?}, got {other:?}"),
        }
    }

    // JPEG XL declined with ADR 0113 citation (MIME, naked codestream, ISOBMFF container).
    for input in [
        b"image/jxl".as_slice(),
        b"\xff\x0a\x00\x00".as_slice(),
        b"\x00\x00\x00\x0cJXL \r\n\x87\n".as_slice(),
    ] {
        match evaluate_image_format(input) {
            CodecFormatDecision::Declined {
                format: DeclinedCodecFormat::JpegXl,
                reason,
                adr,
            } => {
                assert!(reason.contains("ADR 0113"));
                assert_eq!(adr, CODEC_POLICY_ADR);
            }
            other => panic!("expected JXL Declined for {input:?}, got {other:?}"),
        }
    }

    assert_eq!(
        evaluate_image_format(b"image/bmp"),
        CodecFormatDecision::Unknown
    );
}
