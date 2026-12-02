//! Integration, negative, and budget tests for M11 media capabilities:
//! `media.pipeline`, `media.codecs`, `media.mse`, and `media.eme`.

use rustic_codecs::media::{
    AdaptiveStreamSelector, AudioCodec, AvSyncClock, CencSubsample, ClearKeySession, CodecSupport,
    ContainerFormat, DecodedAudio, DecodedVideoFrame, EME_ADR_PATH, KeySystemDecision, MediaCodec,
    MediaError, MediaLimits, MediaPacket, MediaSourceState, PlatformAudioDecoder,
    PlatformDecodeBackend, PlatformVideoDecoder, SourceBuffer, StreamRepresentation, SyncDecision,
    TimeRanges, TrackKind, VideoCodec, aes128_ctr_apply, aes128_encrypt_block,
    decode_flac_streaminfo, decode_flac_subframe, decode_ivf_vp8_keyframe, decode_wav_pcm,
    demux_container, evaluate_key_system, probe_codec_support, sniff_container,
};

// ============================================================================
// Fixture Builders
// ============================================================================

fn build_wav(format_tag: u16, channels: u16, sample_rate: u32, bps: u16, pcm: &[u8]) -> Vec<u8> {
    let block_align = channels * (bps / 8);
    let byte_rate = sample_rate * u32::from(block_align);
    let mut out = Vec::new();
    let riff_size = 4 + (8 + 16) + (8 + pcm.len() + (pcm.len() % 2));
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(riff_size as u32).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&format_tag.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&bps.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
    out.extend_from_slice(pcm);
    if pcm.len() % 2 == 1 {
        out.push(0);
    }
    out
}

fn build_flac_streaminfo(sample_rate: u32, channels: u8, bps: u8, total_samples: u64) -> [u8; 34] {
    let mut si = [0u8; 34];
    // min/max block size = 192
    si[0..2].copy_from_slice(&192u16.to_be_bytes());
    si[2..4].copy_from_slice(&192u16.to_be_bytes());
    // sample_rate (20 bits), channels-1 (3 bits), bps-1 (5 bits), total_samples (36 bits)
    si[10] = ((sample_rate >> 12) & 0xFF) as u8;
    si[11] = ((sample_rate >> 4) & 0xFF) as u8;
    si[12] = (((sample_rate & 0x0F) << 4) as u8)
        | (((channels - 1) & 0x07) << 1)
        | (((bps - 1) >> 4) & 0x01);
    si[13] = (((bps - 1) & 0x0F) << 4) | (((total_samples >> 32) & 0x0F) as u8);
    si[14..18].copy_from_slice(&(total_samples as u32).to_be_bytes());
    si
}

fn build_flac_file(streaminfo: &[u8; 34], frame: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"fLaC");
    // Last metadata block (0x80) | STREAMINFO (0), length = 34
    out.push(0x80);
    out.push(0);
    out.push(0);
    out.push(34);
    out.extend_from_slice(streaminfo);
    out.extend_from_slice(frame);
    out
}

fn build_ogg_page(granule: i64, serial: u32, seq: u32, payload: &[u8]) -> Vec<u8> {
    assert!(payload.len() < 255);
    let mut out = Vec::new();
    out.extend_from_slice(b"OggS");
    out.push(0); // version
    out.push(if seq == 0 { 0x02 } else { 0x00 }); // header_type
    out.extend_from_slice(&granule.to_le_bytes());
    out.extend_from_slice(&serial.to_le_bytes());
    out.extend_from_slice(&seq.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // crc placeholder
    out.push(1); // 1 segment
    out.push(payload.len() as u8);
    out.extend_from_slice(payload);
    out
}

fn build_ivf(fourcc: &[u8; 4], width: u16, height: u16, frames: &[(i64, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"DKIF");
    out.extend_from_slice(&0u16.to_le_bytes()); // version
    out.extend_from_slice(&32u16.to_le_bytes()); // header length
    out.extend_from_slice(fourcc);
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.extend_from_slice(&30u32.to_le_bytes()); // timebase den (30 fps)
    out.extend_from_slice(&1u32.to_le_bytes()); // timebase num
    out.extend_from_slice(&(frames.len() as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // unused
    for &(pts, payload) in frames {
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&pts.to_le_bytes());
        out.extend_from_slice(payload);
    }
    out
}

fn ebml_vint_size(len: usize) -> Vec<u8> {
    if len < 0x7F {
        vec![0x80 | (len as u8)]
    } else if len < 0x3FFF {
        vec![0x40 | ((len >> 8) as u8), (len & 0xFF) as u8]
    } else {
        panic!("test helper only encodes sizes < 16383");
    }
}

fn ebml_elem(id: &[u8], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(id);
    out.extend_from_slice(&ebml_vint_size(payload.len()));
    out.extend_from_slice(payload);
    out
}

fn build_webm(doc_type: &[u8]) -> Vec<u8> {
    let ebml_hdr = ebml_elem(
        &[0x1A, 0x45, 0xDF, 0xA3],
        &ebml_elem(&[0x42, 0x82], doc_type),
    );

    let mut video_cfg = Vec::new();
    video_cfg.extend_from_slice(&ebml_elem(&[0xB0], &640u16.to_be_bytes()));
    video_cfg.extend_from_slice(&ebml_elem(&[0xBA], &360u16.to_be_bytes()));

    let mut track_entry = Vec::new();
    track_entry.extend_from_slice(&ebml_elem(&[0xD7], &[1])); // TrackNumber = 1
    track_entry.extend_from_slice(&ebml_elem(&[0x83], &[1])); // TrackType = video
    track_entry.extend_from_slice(&ebml_elem(&[0x86], b"V_VP9"));
    track_entry.extend_from_slice(&ebml_elem(&[0xE0], &video_cfg));

    let tracks = ebml_elem(&[0x16, 0x54, 0xAE, 0x6B], &ebml_elem(&[0xAE], &track_entry));

    // Cluster with Timestamp=100 and a keyframe SimpleBlock on track 1
    let mut sb_payload = Vec::new();
    sb_payload.push(0x81); // track 1 VINT
    sb_payload.extend_from_slice(&20i16.to_be_bytes()); // rel_ts = +20
    sb_payload.push(0x80); // keyframe flag
    sb_payload.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);

    let mut cluster_body = Vec::new();
    cluster_body.extend_from_slice(&ebml_elem(&[0xE7], &[100]));
    cluster_body.extend_from_slice(&ebml_elem(&[0xA3], &sb_payload));
    let cluster = ebml_elem(&[0x1F, 0x43, 0xB6, 0x75], &cluster_body);

    let mut seg_body = Vec::new();
    seg_body.extend_from_slice(&tracks);
    seg_body.extend_from_slice(&cluster);
    let segment = ebml_elem(&[0x18, 0x53, 0x80, 0x67], &seg_body);

    let mut out = ebml_hdr;
    out.extend_from_slice(&segment);
    out
}

fn bmff_box(box_type: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let size = (8 + payload.len()) as u32;
    let mut out = Vec::with_capacity(size as usize);
    out.extend_from_slice(&size.to_be_bytes());
    out.extend_from_slice(box_type);
    out.extend_from_slice(payload);
    out
}

fn build_fmp4() -> Vec<u8> {
    let ftyp = bmff_box(b"ftyp", b"isom\x00\x00\x02\x00isommp41");

    // mvhd v0: timescale=1000, duration=5000 (5.0s)
    let mut mvhd_pay = vec![0u8; 20];
    mvhd_pay[12..16].copy_from_slice(&1000u32.to_be_bytes());
    mvhd_pay[16..20].copy_from_slice(&5000u32.to_be_bytes());
    let mvhd = bmff_box(b"mvhd", &mvhd_pay);

    // tkhd v0: track_id=1, width=1280, height=720
    let mut tkhd_pay = vec![0u8; 84];
    tkhd_pay[12..16].copy_from_slice(&1u32.to_be_bytes());
    tkhd_pay[76..80].copy_from_slice(&(1280u32 << 16).to_be_bytes());
    tkhd_pay[80..84].copy_from_slice(&(720u32 << 16).to_be_bytes());
    let tkhd = bmff_box(b"tkhd", &tkhd_pay);

    let mut mdhd_pay = vec![0u8; 16];
    mdhd_pay[12..16].copy_from_slice(&90_000u32.to_be_bytes());
    let mdhd = bmff_box(b"mdhd", &mdhd_pay);

    let mut hdlr_pay = vec![0u8; 12];
    hdlr_pay[8..12].copy_from_slice(b"vide");
    let hdlr = bmff_box(b"hdlr", &hdlr_pay);

    let avc1 = bmff_box(b"avc1", &[0u8; 8]);
    let mut stsd_pay = vec![0u8; 8];
    stsd_pay[4..8].copy_from_slice(&1u32.to_be_bytes());
    stsd_pay.extend_from_slice(&avc1);
    let stsd = bmff_box(b"stsd", &stsd_pay);
    let stbl = bmff_box(b"stbl", &stsd);
    let minf = bmff_box(b"minf", &stbl);

    let mut mdia_pay = Vec::new();
    mdia_pay.extend_from_slice(&mdhd);
    mdia_pay.extend_from_slice(&hdlr);
    mdia_pay.extend_from_slice(&minf);
    let mdia = bmff_box(b"mdia", &mdia_pay);

    let mut trak_pay = Vec::new();
    trak_pay.extend_from_slice(&tkhd);
    trak_pay.extend_from_slice(&mdia);
    let trak = bmff_box(b"trak", &trak_pay);

    let mut moov_pay = Vec::new();
    moov_pay.extend_from_slice(&mvhd);
    moov_pay.extend_from_slice(&trak);
    let moov = bmff_box(b"moov", &moov_pay);

    // moof -> traf -> tfhd(track=1) + tfdt(base_dts=9000)
    let mut tfhd_pay = vec![0u8; 8];
    tfhd_pay[4..8].copy_from_slice(&1u32.to_be_bytes());
    let tfhd = bmff_box(b"tfhd", &tfhd_pay);

    let mut tfdt_pay = vec![0u8; 8];
    tfdt_pay[4..8].copy_from_slice(&9000u32.to_be_bytes());
    let tfdt = bmff_box(b"tfdt", &tfdt_pay);

    let mut traf_pay = Vec::new();
    traf_pay.extend_from_slice(&tfhd);
    traf_pay.extend_from_slice(&tfdt);
    let traf = bmff_box(b"traf", &traf_pay);
    let moof = bmff_box(b"moof", &traf);
    let mdat = bmff_box(b"mdat", &[1, 2, 3, 4, 5, 6]);

    let mut out = Vec::new();
    out.extend_from_slice(&ftyp);
    out.extend_from_slice(&moov);
    out.extend_from_slice(&moof);
    out.extend_from_slice(&mdat);
    out
}

// ============================================================================
// Demuxer Tests (Positive, Negative, Budget)
// ============================================================================

#[test]
fn demux_wav_valid_and_decode_pcm_all_bit_depths() {
    let limits = MediaLimits::default();

    // 16-bit signed stereo PCM: [0, 16384, -32768, 32767]
    let mut pcm16 = Vec::new();
    for s in [0i16, 16384, -32768, 32767] {
        pcm16.extend_from_slice(&s.to_le_bytes());
    }
    let wav16 = build_wav(1, 2, 48_000, 16, &pcm16);
    assert_eq!(sniff_container(&wav16), Some(ContainerFormat::Wav));

    let demuxed = demux_container(&wav16, &limits).expect("demux wav");
    assert_eq!(demuxed.format, ContainerFormat::Wav);
    assert_eq!(demuxed.tracks.len(), 1);
    assert_eq!(demuxed.tracks[0].sample_rate, Some(48_000));
    assert_eq!(demuxed.tracks[0].channels, Some(2));
    assert_eq!(demuxed.tracks[0].bits_per_sample, Some(16));
    assert_eq!(demuxed.packets.len(), 1);

    let decoded = decode_wav_pcm(&wav16, &limits).expect("decode wav16");
    assert_eq!(decoded.sample_rate, 48_000);
    assert_eq!(decoded.channels, 2);
    assert_eq!(decoded.samples.len(), 4);
    assert!((decoded.samples[0] - 0.0).abs() < 1e-6);
    assert!((decoded.samples[1] - 0.5).abs() < 1e-6);
    assert!((decoded.samples[2] - (-1.0)).abs() < 1e-6);
    assert!((decoded.samples[3] - (32767.0 / 32768.0)).abs() < 1e-5);

    // 8-bit unsigned PCM
    let wav8 = build_wav(1, 1, 8_000, 8, &[0, 128, 255]);
    let dec8 = decode_wav_pcm(&wav8, &limits).expect("decode wav8");
    assert!((dec8.samples[0] - (-1.0)).abs() < 1e-6);
    assert!((dec8.samples[1] - 0.0).abs() < 1e-6);
    assert!((dec8.samples[2] - (127.0 / 128.0)).abs() < 1e-5);

    // 24-bit signed PCM
    let pcm24 = [0x00u8, 0x00, 0x40, 0x00, 0x00, 0x80]; // +0.5, -1.0
    let wav24 = build_wav(1, 1, 44_100, 24, &pcm24);
    let dec24 = decode_wav_pcm(&wav24, &limits).expect("decode wav24");
    assert!((dec24.samples[0] - 0.5).abs() < 1e-5);
    assert!((dec24.samples[1] - (-1.0)).abs() < 1e-5);

    // 32-bit IEEE float PCM
    let mut pcmf = Vec::new();
    for v in [-0.25f32, 0.75, 2.5, f32::NAN] {
        pcmf.extend_from_slice(&v.to_le_bytes());
    }
    let wavf = build_wav(3, 1, 48_000, 32, &pcmf);
    let decf = decode_wav_pcm(&wavf, &limits).expect("decode wav float32");
    assert!((decf.samples[0] - (-0.25)).abs() < 1e-6);
    assert!((decf.samples[1] - 0.75).abs() < 1e-6);
    assert!((decf.samples[2] - 1.0).abs() < 1e-6); // clamped
    assert_eq!(decf.samples[3], 0.0); // NaN sanitized
}

#[test]
fn demux_and_decode_flac_streaminfo_and_subframes() {
    let limits = MediaLimits::default();
    let si = build_flac_streaminfo(44_100, 1, 16, 192);

    // Build a minimal FLAC frame:
    // sync=0xFFF8, bs_code=1 (192 samples), sr_code=0 (from STREAMINFO),
    // ch_assign=0 (1ch mono), ss_code=0 (from STREAMINFO), frame_num=0, crc=0.
    // Subframe: 0 (pad) | 000000 (CONSTANT) | 0 (no wasted bits) = 0x00, followed by 16-bit sample 16384 (0x4000).
    let const_frame = [0xFFu8, 0xF8, 0x10, 0x00, 0x00, 0x00, 0x00, 0x40, 0x00];
    let flac_bytes = build_flac_file(&si, &const_frame);

    assert_eq!(sniff_container(&flac_bytes), Some(ContainerFormat::Flac));
    let demuxed = demux_container(&flac_bytes, &limits).expect("demux flac");
    assert_eq!(demuxed.tracks[0].codec, MediaCodec::Audio(AudioCodec::Flac));
    assert_eq!(demuxed.tracks[0].sample_rate, Some(44_100));
    assert_eq!(demuxed.tracks[0].channels, Some(1));
    assert_eq!(demuxed.tracks[0].bits_per_sample, Some(16));
    assert_eq!(demuxed.packets.len(), 1);

    let parsed_si = decode_flac_streaminfo(&flac_bytes).expect("decode streaminfo");
    assert_eq!(parsed_si.sample_rate, 44_100);
    assert_eq!(parsed_si.channels, 1);
    assert_eq!(parsed_si.bits_per_sample, 16);
    assert_eq!(parsed_si.total_samples, 192);

    let decoded =
        decode_flac_subframe(&demuxed.packets[0].data, &parsed_si, &limits).expect("decode const");
    assert_eq!(decoded.samples.len(), 192);
    assert!(decoded.samples.iter().all(|&s| (s - 0.5).abs() < 1e-6));

    // VERBATIM subframe with bs_code=6 (8-bit blocksize - 1 => 3 => 4 samples), 8-bit samples
    let si8_raw = build_flac_streaminfo(48_000, 1, 8, 4);
    let si8 = decode_flac_streaminfo(&si8_raw).expect("decode 34-byte streaminfo");
    // subframe header: 0 | 000001 (VERBATIM) | 0 = 0x02
    let verbatim_frame = [
        0xFFu8, 0xF8, 0x60, 0x00, 0x00, // frame_num = 0
        0x03, // block_size = 4
        0x00, // crc
        0x02, // VERBATIM subframe header
        0x00, // 0
        0x40, // +64 -> +0.5
        0x80, // -128 -> -1.0
        0xC0, // -64 -> -0.5
    ];
    let dec_v = decode_flac_subframe(&verbatim_frame, &si8, &limits).expect("decode verbatim");
    assert_eq!(dec_v.samples.len(), 4);
    assert!((dec_v.samples[0] - 0.0).abs() < 1e-6);
    assert!((dec_v.samples[1] - 0.5).abs() < 1e-6);
    assert!((dec_v.samples[2] - (-1.0)).abs() < 1e-6);
    assert!((dec_v.samples[3] - (-0.5)).abs() < 1e-6);

    // Reject trailing garbage without FLAC frame sync
    let bad_flac = build_flac_file(&si, &[0x12, 0x34, 0x56, 0x78]);
    assert!(matches!(
        demux_container(&bad_flac, &limits),
        Err(MediaError::Malformed(_))
    ));
}

#[test]
fn demux_ogg_opus_valid_and_headers() {
    let mut opus_head = Vec::new();
    opus_head.extend_from_slice(b"OpusHead");
    opus_head.push(1); // version
    opus_head.push(2); // channels
    opus_head.extend_from_slice(&312u16.to_le_bytes()); // pre_skip
    opus_head.extend_from_slice(&48_000u32.to_le_bytes()); // input sample rate
    opus_head.extend_from_slice(&(-256i16).to_le_bytes()); // -1.0 dB gain
    opus_head.push(0); // mapping family

    let mut opus_tags = Vec::new();
    opus_tags.extend_from_slice(b"OpusTags");
    opus_tags.extend_from_slice(&6u32.to_le_bytes());
    opus_tags.extend_from_slice(b"Rustic");
    opus_tags.extend_from_slice(&0u32.to_le_bytes());

    let mut ogg = Vec::new();
    ogg.extend_from_slice(&build_ogg_page(0, 42, 0, &opus_head));
    ogg.extend_from_slice(&build_ogg_page(0, 42, 1, &opus_tags));
    ogg.extend_from_slice(&build_ogg_page(960 + 312, 42, 2, &[0xFC, 0x01, 0x02]));

    let demuxed = demux_container(&ogg, &MediaLimits::default()).expect("demux ogg/opus");
    assert_eq!(demuxed.format, ContainerFormat::OggOpus);
    assert_eq!(demuxed.tracks.len(), 1);
    let t = &demuxed.tracks[0];
    assert_eq!(t.codec, MediaCodec::Audio(AudioCodec::Opus));
    assert_eq!(t.channels, Some(2));
    assert_eq!(t.pre_skip, Some(312));
    assert_eq!(t.sample_rate, Some(48_000));
    assert_eq!(t.output_gain_db_q8, Some(-256));
    assert_eq!(demuxed.packets.len(), 1);
    assert_eq!(demuxed.packets[0].pts, 1272);
    assert!((demuxed.duration_secs.unwrap() - 0.02).abs() < 1e-6);
}

#[test]
fn demux_ivf_and_decode_real_vp8_keyframe() {
    // Extract the real VP8 chunk from tests/images/lossy-tiny.webp and wrap it in IVF.
    let webp = std::fs::read("tests/images/lossy-tiny.webp").expect("read lossy-tiny.webp");
    let expected_rgba =
        std::fs::read("tests/images/lossy-tiny.rgba").expect("read lossy-tiny.rgba");

    // RIFF(4) + size(4) + WEBP(4) + "VP8 "(4) + vp8_size(4) + vp8_payload
    assert_eq!(&webp[12..16], b"VP8 ");
    let vp8_len = u32::from_le_bytes([webp[16], webp[17], webp[18], webp[19]]) as usize;
    let vp8_payload = &webp[20..20 + vp8_len];

    let ivf = build_ivf(b"VP80", 16, 16, &[(0, vp8_payload)]);
    let limits = MediaLimits::default();
    let demuxed = demux_container(&ivf, &limits).expect("demux ivf");
    assert_eq!(demuxed.format, ContainerFormat::Ivf);
    assert_eq!(demuxed.tracks[0].codec, MediaCodec::Video(VideoCodec::Vp8));
    assert_eq!(demuxed.packets.len(), 1);
    assert!(demuxed.packets[0].keyframe);

    let frame = decode_ivf_vp8_keyframe(&ivf, &limits).expect("decode real VP8 keyframe");
    assert_eq!(frame.pts, 0);
    assert_eq!(frame.rgba.len(), (frame.width * frame.height * 4) as usize);
    assert_eq!(frame.rgba, expected_rgba);
}

#[test]
fn demux_webm_and_isobmff_valid_and_negative() {
    let limits = MediaLimits::default();

    // Valid WebM
    let webm = build_webm(b"webm");
    let demuxed = demux_container(&webm, &limits).expect("demux webm");
    assert_eq!(demuxed.format, ContainerFormat::WebM);
    assert_eq!(demuxed.tracks.len(), 1);
    assert_eq!(demuxed.tracks[0].codec, MediaCodec::Video(VideoCodec::Vp9));
    assert_eq!(demuxed.tracks[0].width, Some(640));
    assert_eq!(demuxed.tracks[0].height, Some(360));
    assert_eq!(demuxed.packets.len(), 1);
    assert_eq!(demuxed.packets[0].pts, 120);
    assert!(demuxed.packets[0].keyframe);

    // Non-webm EBML DocType rejected
    let mkv = build_webm(b"matroska");
    assert!(matches!(
        demux_container(&mkv, &limits),
        Err(MediaError::Unsupported(_))
    ));

    // Valid ISO-BMFF / fMP4
    let fmp4 = build_fmp4();
    let demuxed_mp4 = demux_container(&fmp4, &limits).expect("demux fmp4");
    assert_eq!(demuxed_mp4.format, ContainerFormat::IsoBmff);
    assert_eq!(demuxed_mp4.tracks.len(), 1);
    assert_eq!(demuxed_mp4.tracks[0].kind, TrackKind::Video);
    assert_eq!(
        demuxed_mp4.tracks[0].codec,
        MediaCodec::Video(VideoCodec::H264)
    );
    assert_eq!(demuxed_mp4.tracks[0].width, Some(1280));
    assert_eq!(demuxed_mp4.tracks[0].height, Some(720));
    assert_eq!(demuxed_mp4.duration_secs, Some(5.0));
    assert_eq!(demuxed_mp4.packets.len(), 1);
    assert_eq!(demuxed_mp4.packets[0].pts, 9000);
    assert_eq!(demuxed_mp4.packets[0].data, vec![1, 2, 3, 4, 5, 6]);
}

#[test]
fn demux_negative_truncated_and_budget_limits() {
    let wav = build_wav(1, 1, 8_000, 16, &[0, 0, 1, 0]);
    // Truncated WAV
    assert_eq!(
        demux_container(&wav[..wav.len() - 3], &MediaLimits::default()),
        Err(MediaError::Truncated)
    );
    // Container byte budget exceeded
    let tiny = MediaLimits {
        max_container_bytes: 16,
        ..MediaLimits::default()
    };
    assert!(matches!(
        demux_container(&wav, &tiny),
        Err(MediaError::LimitExceeded(_))
    ));
    // Decoded frame budget exceeded
    let tiny_frame = MediaLimits {
        max_decoded_frame_bytes: 4,
        ..MediaLimits::default()
    };
    assert!(matches!(
        decode_wav_pcm(&wav, &tiny_frame),
        Err(MediaError::LimitExceeded(_))
    ));
    // Unrecognized magic
    assert!(matches!(
        demux_container(b"NOT_A_MEDIA_FILE_1234", &MediaLimits::default()),
        Err(MediaError::Unsupported(_))
    ));
    // Truncated IVF frame
    let mut ivf = build_ivf(b"VP90", 32, 32, &[(0, &[1, 2, 3, 4])]);
    ivf.truncate(ivf.len() - 2);
    assert_eq!(
        demux_container(&ivf, &MediaLimits::default()),
        Err(MediaError::Truncated)
    );
}

// ============================================================================
// Platform Codec Routing Matrix & Traits
// ============================================================================

struct DummyHwVideo;
impl PlatformVideoDecoder for DummyHwVideo {
    fn backend(&self) -> PlatformDecodeBackend {
        PlatformDecodeBackend::VideoToolbox
    }
    fn supports(&self, codec: VideoCodec) -> bool {
        matches!(codec, VideoCodec::H264 | VideoCodec::Hevc)
    }
    fn decode_packet(
        &mut self,
        codec: VideoCodec,
        packet: &MediaPacket,
        _limits: &MediaLimits,
    ) -> Result<DecodedVideoFrame, MediaError> {
        if !self.supports(codec) {
            return Err(MediaError::Unsupported(
                "codec not supported by dummy backend",
            ));
        }
        Ok(DecodedVideoFrame {
            width: 2,
            height: 2,
            pts: packet.pts,
            rgba: vec![255; 16],
        })
    }
}

struct DummyHwAudio;
impl PlatformAudioDecoder for DummyHwAudio {
    fn backend(&self) -> PlatformDecodeBackend {
        PlatformDecodeBackend::MediaFoundation
    }
    fn supports(&self, codec: AudioCodec) -> bool {
        codec == AudioCodec::Aac
    }
    fn decode_packet(
        &mut self,
        codec: AudioCodec,
        _packet: &MediaPacket,
        _limits: &MediaLimits,
    ) -> Result<DecodedAudio, MediaError> {
        if !self.supports(codec) {
            return Err(MediaError::Unsupported("audio codec unsupported"));
        }
        Ok(DecodedAudio {
            sample_rate: 48_000,
            channels: 2,
            samples: vec![0.0; 4],
        })
    }
}

#[test]
fn platform_codec_routing_matrix_and_traits() {
    // Open codecs always resolve to in-tree Software even with PlatformDecodeBackend::None.
    for open in [
        MediaCodec::Audio(AudioCodec::Pcm),
        MediaCodec::Audio(AudioCodec::Flac),
        MediaCodec::Audio(AudioCodec::Opus),
        MediaCodec::Video(VideoCodec::Vp8),
        MediaCodec::Video(VideoCodec::Vp9),
        MediaCodec::Video(VideoCodec::Av1),
    ] {
        assert_eq!(
            probe_codec_support(open, PlatformDecodeBackend::None),
            CodecSupport::Software
        );
        assert_eq!(
            probe_codec_support(open, PlatformDecodeBackend::VaApi),
            CodecSupport::Software
        );
    }

    // Licensed codecs require a platform backend.
    for licensed in [
        MediaCodec::Audio(AudioCodec::Aac),
        MediaCodec::Video(VideoCodec::H264),
        MediaCodec::Video(VideoCodec::Hevc),
    ] {
        assert_eq!(
            probe_codec_support(licensed, PlatformDecodeBackend::None),
            CodecSupport::Unsupported
        );
        assert_eq!(
            probe_codec_support(licensed, PlatformDecodeBackend::MediaCodec),
            CodecSupport::PlatformHardware(PlatformDecodeBackend::MediaCodec)
        );
    }

    // Verify trait contracts
    let mut vdec = DummyHwVideo;
    let pkt = MediaPacket {
        track_id: 1,
        pts: 42,
        dts: 42,
        duration: 1,
        keyframe: true,
        data: vec![0, 1],
    };
    assert_eq!(vdec.backend(), PlatformDecodeBackend::VideoToolbox);
    assert!(vdec.supports(VideoCodec::H264));
    let vf = vdec
        .decode_packet(VideoCodec::H264, &pkt, &MediaLimits::default())
        .expect("dummy hw video");
    assert_eq!(vf.pts, 42);

    let mut adec = DummyHwAudio;
    assert_eq!(adec.backend(), PlatformDecodeBackend::MediaFoundation);
    assert!(adec.supports(AudioCodec::Aac));
    let af = adec
        .decode_packet(AudioCodec::Aac, &pkt, &MediaLimits::default())
        .expect("dummy hw audio");
    assert_eq!(af.sample_rate, 48_000);
}

// ============================================================================
// TimeRanges & A/V Sync Clock Tests
// ============================================================================

#[test]
fn time_ranges_merge_split_and_negative_bounds() {
    let mut tr = TimeRanges::new();
    tr.add(0.0, 2.0).unwrap();
    tr.add(4.0, 6.0).unwrap();
    tr.add(2.0, 4.5).unwrap(); // merges all three into [0.0, 6.0]
    assert_eq!(tr.len(), 1);
    assert_eq!(tr.ranges()[0].start, 0.0);
    assert_eq!(tr.ranges()[0].end, 6.0);
    assert!(tr.contains(3.0));
    assert!(!tr.contains(6.1));

    // Split [0, 6] by removing [2, 4] -> [0, 2] and [4, 6]
    tr.remove(2.0, 4.0).unwrap();
    assert_eq!(tr.len(), 2);
    assert_eq!(tr.ranges()[0].end, 2.0);
    assert_eq!(tr.ranges()[1].start, 4.0);
    assert!(!tr.contains(3.0));

    // Invalid ranges rejected
    assert!(tr.add(-1.0, 1.0).is_err());
    assert!(tr.add(5.0, 2.0).is_err());
    assert!(tr.add(f64::NAN, 1.0).is_err());
}

#[test]
fn av_sync_clock_hold_present_drop_seek_and_rate() {
    let mut clock = AvSyncClock::new();
    clock.update_audio_pts(10.0).unwrap();

    // Within threshold -> PresentNow
    assert_eq!(clock.evaluate_video_frame(10.010), SyncDecision::PresentNow);
    assert_eq!(clock.evaluate_video_frame(9.970), SyncDecision::PresentNow);

    // Early -> Hold
    match clock.evaluate_video_frame(10.100) {
        SyncDecision::Hold { delay_secs } => assert!((delay_secs - 0.100).abs() < 1e-6),
        other => panic!("expected Hold, got {other:?}"),
    }

    // Extreme early drift is clamped to 0.500s
    match clock.evaluate_video_frame(20.0) {
        SyncDecision::Hold { delay_secs } => assert!((delay_secs - 0.500).abs() < 1e-6),
        other => panic!("expected clamped Hold, got {other:?}"),
    }

    // Late -> DropLate
    match clock.evaluate_video_frame(9.900) {
        SyncDecision::DropLate { late_by_secs } => assert!((late_by_secs - 0.100).abs() < 1e-6),
        other => panic!("expected DropLate, got {other:?}"),
    }

    // Playback rate 2.0x scales advance_audio and Hold wall-clock delay
    clock.set_playback_rate(2.0).unwrap();
    clock.advance_audio(0.5);
    assert!((clock.current_time() - 11.0).abs() < 1e-6);
    match clock.evaluate_video_frame(11.200) {
        SyncDecision::Hold { delay_secs } => assert!((delay_secs - 0.100).abs() < 1e-6),
        other => panic!("expected scaled Hold, got {other:?}"),
    }

    // Pause prevents advance
    clock.pause();
    assert!(clock.is_paused());
    clock.advance_audio(5.0);
    assert!((clock.current_time() - 11.0).abs() < 1e-6);
    clock.play();

    // Seek updates time; negative seek rejected
    clock.seek(2.5).unwrap();
    assert!((clock.current_time() - 2.5).abs() < 1e-6);
    assert!(clock.seek(-0.1).is_err());
    assert!(clock.set_playback_rate(0.0).is_err());
}

// ============================================================================
// MSE SourceBuffer & AdaptiveStreamSelector Tests
// ============================================================================

#[test]
fn mse_source_buffer_append_remove_and_atomic_quota_rollback() {
    let limits = MediaLimits {
        max_source_buffer_bytes: 100,
        ..MediaLimits::default()
    };
    let mut sb = SourceBuffer::new("video/webm; codecs=\"vp9\"", &limits);
    assert_eq!(sb.state(), MediaSourceState::Open);
    assert_eq!(sb.quota_bytes(), 100);

    // Append two 40-byte segments (total 80 / 100 bytes)
    sb.append_segment(&[0u8; 40], 0.0, 2.0).unwrap();
    sb.append_segment(&[1u8; 40], 2.0, 4.0).unwrap();
    assert_eq!(sb.used_bytes(), 80);
    assert_eq!(sb.buffered().len(), 1);
    assert_eq!(sb.buffered().ranges()[0].end, 4.0);

    // Snapshot state before QuotaExceeded
    let ranges_before = sb.buffered().clone();
    let used_before = sb.used_bytes();

    // Attempt to append 30 bytes (80 + 30 = 110 > 100) -> QuotaExceeded, atomic rollback!
    let err = sb.append_segment(&[2u8; 30], 4.0, 6.0).unwrap_err();
    assert_eq!(
        err,
        MediaError::QuotaExceeded {
            current_bytes: 80,
            requested_bytes: 30,
            quota_bytes: 100,
        }
    );
    assert_eq!(sb.used_bytes(), used_before);
    assert_eq!(sb.buffered(), &ranges_before);

    // Remove [0.0, 2.0] reclaims 40 bytes, allowing the 30-byte segment to succeed
    sb.remove(0.0, 2.0).unwrap();
    assert_eq!(sb.used_bytes(), 40);
    assert!(!sb.buffered().contains(1.0));
    assert!(sb.buffered().contains(3.0));

    sb.set_timestamp_offset(10.0).unwrap();
    sb.append_segment(&[3u8; 30], 0.0, 2.0).unwrap();
    assert!(sb.buffered().contains(11.0));
    assert_eq!(sb.used_bytes(), 70);

    // abort + end_of_stream rejects further appends
    sb.abort();
    sb.end_of_stream();
    assert_eq!(sb.state(), MediaSourceState::Ended);
    assert!(matches!(
        sb.append_buffer(&[0u8; 10]),
        Err(MediaError::InvalidState(_))
    ));
}

#[test]
fn mse_adaptive_stream_selector() {
    let reps = vec![
        StreamRepresentation {
            id: "1080p".into(),
            bitrate_bps: 5_000_000,
            width: 1920,
            height: 1080,
        },
        StreamRepresentation {
            id: "360p".into(),
            bitrate_bps: 800_000,
            width: 640,
            height: 360,
        },
        StreamRepresentation {
            id: "720p".into(),
            bitrate_bps: 2_500_000,
            width: 1280,
            height: 720,
        },
    ];
    let selector = AdaptiveStreamSelector::new(reps)
        .unwrap()
        .with_safety_factor(0.85)
        .unwrap();

    // Very low bandwidth falls back to lowest tier (360p)
    assert_eq!(selector.select(200_000).id, "360p");
    // 3 Mbps * 0.85 = 2.55 Mbps -> 720p (2.5 Mbps)
    assert_eq!(selector.select(3_000_000).id, "720p");
    // 10 Mbps * 0.85 = 8.5 Mbps -> 1080p (5.0 Mbps)
    assert_eq!(selector.select(10_000_000).id, "1080p");

    // Empty representation list rejected
    assert!(AdaptiveStreamSelector::new(Vec::new()).is_err());
}

// ============================================================================
// EME: NIST AES-128-CTR Vectors, Clear Key JWK & CENC, CDM Policy
// ============================================================================

#[test]
fn eme_nist_aes128_and_ctr_test_vectors() {
    // FIPS 197 Appendix B: AES-128 single block encryption
    let key: [u8; 16] = [
        0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf, 0x4f,
        0x3c,
    ];
    let pt: [u8; 16] = [
        0x32, 0x43, 0xf6, 0xa8, 0x88, 0x5a, 0x30, 0x8d, 0x31, 0x31, 0x98, 0xa2, 0xe0, 0x37, 0x07,
        0x34,
    ];
    let expected_ct: [u8; 16] = [
        0x39, 0x25, 0x84, 0x1d, 0x02, 0xdc, 0x09, 0xfb, 0xdc, 0x11, 0x85, 0x97, 0x19, 0x6a, 0x0b,
        0x32,
    ];
    assert_eq!(aes128_encrypt_block(&key, &pt), expected_ct);

    // NIST SP 800-38A Section F.5.1 CTR-AES128.Encrypt (first 2 blocks = 32 bytes)
    let iv: [u8; 16] = [
        0xf0, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa, 0xfb, 0xfc, 0xfd, 0xfe,
        0xff,
    ];
    let mut data = [
        0x6b, 0xc1, 0xbe, 0xe2, 0x2e, 0x40, 0x9f, 0x96, 0xe9, 0x3d, 0x7e, 0x11, 0x73, 0x93, 0x17,
        0x2a, 0xae, 0x2d, 0x8a, 0x57, 0x1e, 0x03, 0xac, 0x9c, 0x9e, 0xb7, 0x6f, 0xac, 0x45, 0xaf,
        0x8e, 0x51,
    ];
    let expected = [
        0x87, 0x4d, 0x61, 0x91, 0xb6, 0x20, 0xe3, 0x26, 0x1b, 0xef, 0x68, 0x64, 0x99, 0x0d, 0xb6,
        0xce, 0x98, 0x06, 0xf6, 0x6b, 0x79, 0x70, 0xfd, 0xff, 0x86, 0x17, 0x18, 0x7b, 0xb9, 0xff,
        0xfd, 0xff,
    ];
    aes128_ctr_apply(&key, &iv, &mut data);
    assert_eq!(data, expected);
}

#[test]
fn eme_clearkey_jwk_parse_cenc_subsample_decrypt_and_errors() {
    let mut session = ClearKeySession::new();
    // kid = 000102030405060708090a0b0c0d0e0f -> base64url: AAECAwQFBgcICQoLDA0ODw
    // k   = 2b7e151628aed2a6abf7158809cf4f3c -> base64url: K34VFiiu0qar9xWICc9PPA
    let jwk = br#"{"keys":[{"kty":"oct","kid":"AAECAwQFBgcICQoLDA0ODw","k":"K34VFiiu0qar9xWICc9PPA"}],"type":"temporary"}"#;
    assert_eq!(session.update_jwk_set(jwk).unwrap(), 1);

    let kid: [u8; 16] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
    let key: [u8; 16] = [
        0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf, 0x4f,
        0x3c,
    ];
    assert_eq!(session.get_key(&kid), Some(&key));

    // Build a sample with 2 CENC subsamples:
    // subsample 0: 4 clear + 10 encrypted
    // subsample 1: 3 clear + 14 encrypted
    // Total encrypted = 24 bytes (crosses 16-byte AES block boundary continuously!)
    let plaintext = b"HDR1secret_001HDR2secret_002_xyz";
    assert_eq!(plaintext.len(), 32);
    let subsamples = [
        CencSubsample {
            clear_bytes: 4,
            encrypted_bytes: 10,
        },
        CencSubsample {
            clear_bytes: 3,
            encrypted_bytes: 15,
        },
    ];

    let iv8 = [0x11u8, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88];
    // Encrypt only the encrypted bytes continuously with AES-128-CTR
    let mut enc_concat = Vec::new();
    enc_concat.extend_from_slice(&plaintext[4..14]);
    enc_concat.extend_from_slice(&plaintext[17..32]);
    let mut counter = [0u8; 16];
    counter[0..8].copy_from_slice(&iv8);
    aes128_ctr_apply(&key, &counter, &mut enc_concat);

    let mut ciphertext = plaintext.to_vec();
    ciphertext[4..14].copy_from_slice(&enc_concat[0..10]);
    ciphertext[17..32].copy_from_slice(&enc_concat[10..25]);
    assert_ne!(&ciphertext[4..14], &plaintext[4..14]);
    assert_eq!(&ciphertext[0..4], b"HDR1");
    assert_eq!(&ciphertext[14..17], b"HDR");

    let decrypted = session
        .decrypt_cenc_sample(
            &kid,
            &iv8,
            &ciphertext,
            Some(&subsamples),
            &MediaLimits::default(),
        )
        .expect("decrypt CENC subsample");
    assert_eq!(decrypted, plaintext);

    // Unknown KID rejected
    let unknown_kid = [0xFFu8; 16];
    assert_eq!(
        session.decrypt_cenc_sample(
            &unknown_kid,
            &iv8,
            &ciphertext,
            None,
            &MediaLimits::default()
        ),
        Err(MediaError::UnknownKeyId(unknown_kid))
    );

    // Invalid IV length rejected
    assert!(matches!(
        session.decrypt_cenc_sample(&kid, &[0u8; 12], &ciphertext, None, &MediaLimits::default()),
        Err(MediaError::Malformed(_))
    ));

    // Malformed JWK set does not mutate existing session keys (atomic failure)
    let bad_jwk =
        br#"{"keys":[{"kty":"RSA","kid":"AAECAwQFBgcICQoLDA0ODw","k":"K34VFiiu0qar9xWICc9PPA"}]}"#;
    assert!(session.update_jwk_set(bad_jwk).is_err());
    assert_eq!(session.get_key(&kid), Some(&key));
}

#[test]
fn eme_key_system_policy_clearkey_and_vendor_gated_cdms() {
    assert_eq!(
        evaluate_key_system("org.w3.clearkey"),
        KeySystemDecision::Supported
    );

    for cdm in [
        "com.widevine.alpha",
        "com.microsoft.playready",
        "com.apple.fps",
        "com.apple.fps.2_0",
    ] {
        match evaluate_key_system(cdm) {
            KeySystemDecision::VendorGated {
                key_system,
                reason,
                adr,
            } => {
                assert_eq!(key_system, cdm);
                assert!(!reason.is_empty());
                assert_eq!(adr, EME_ADR_PATH);
                assert_eq!(adr, "docs/adr/0112-eme-clearkey-and-cdm-decision.md");
            }
            other => panic!("expected VendorGated for {cdm}, got {other:?}"),
        }
    }

    assert_eq!(
        evaluate_key_system("com.example.unknown"),
        KeySystemDecision::Unsupported
    );
}
