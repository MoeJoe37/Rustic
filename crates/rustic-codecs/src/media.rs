//! Bounded media demuxing, codec routing, software decoding, A/V sync,
//! Media Source Extensions (MSE), and Encrypted Media Extensions (EME).
//!
//! All parsers, decoders, buffers, and cryptographic primitives in this module
//! are written in safe Rust with checked arithmetic, explicit resource limits,
//! and atomic failure semantics.

use crate::image::ImageError;
use rustic_base::CancellationToken;
use std::collections::BTreeMap;
use std::fmt;

/// Path to the ADR documenting the EME Clear Key and proprietary CDM decision.
pub const EME_ADR_PATH: &str = "docs/adr/0112-eme-clearkey-and-cdm-decision.md";

/// Maximum container nesting depth for EBML and ISO-BMFF parsers.
const MAX_CONTAINER_DEPTH: usize = 16;

/// Maximum element/box iterations per container parse.
const MAX_CONTAINER_ELEMENTS: usize = 65_536;

/// Maximum keys stored in a single Clear Key session.
const MAX_CLEARKEY_KEYS: usize = 256;

/// Resource limits applied to media demuxing, decoding, and MSE buffering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MediaLimits {
    /// Maximum accepted container input size in bytes.
    pub max_container_bytes: usize,
    /// Maximum number of tracks per container.
    pub max_tracks: usize,
    /// Maximum number of packets demuxed from a container.
    pub max_packets: usize,
    /// Maximum decoded audio or video frame output size in bytes.
    pub max_decoded_frame_bytes: usize,
    /// Maximum bytes buffered in a single MSE [`SourceBuffer`].
    pub max_source_buffer_bytes: usize,
}

impl Default for MediaLimits {
    fn default() -> Self {
        Self {
            max_container_bytes: 64 * 1024 * 1024,
            max_tracks: 64,
            max_packets: 100_000,
            max_decoded_frame_bytes: 64 * 1024 * 1024,
            max_source_buffer_bytes: 32 * 1024 * 1024,
        }
    }
}

/// Typed errors returned by media pipeline, codec, MSE, and EME operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaError {
    /// The input ended unexpectedly before a required header or payload.
    Truncated,
    /// The input violated the container, codec, or protocol syntax.
    Malformed(&'static str),
    /// A valid feature or format variant is not supported by this decoder.
    Unsupported(&'static str),
    /// A caller-configured [`MediaLimits`] budget was exceeded.
    LimitExceeded(&'static str),
    /// An MSE [`SourceBuffer`] append would exceed its byte quota.
    QuotaExceeded {
        /// Bytes already stored in the buffer before the rejected append.
        current_bytes: usize,
        /// Bytes requested by the rejected append.
        requested_bytes: usize,
        /// Configured quota ceiling in bytes.
        quota_bytes: usize,
    },
    /// An operation was invoked in an invalid lifecycle state.
    InvalidState(&'static str),
    /// No Clear Key entry matched the requested 16-byte key identifier.
    UnknownKeyId([u8; 16]),
    /// Decoding was cancelled via a [`CancellationToken`].
    Cancelled,
    /// An underlying codec decoder reported an error.
    DecodeFailed(&'static str),
}

impl fmt::Display for MediaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => write!(f, "truncated media input"),
            Self::Malformed(msg) => write!(f, "malformed media input: {msg}"),
            Self::Unsupported(msg) => write!(f, "unsupported media feature: {msg}"),
            Self::LimitExceeded(msg) => write!(f, "media limit exceeded: {msg}"),
            Self::QuotaExceeded {
                current_bytes,
                requested_bytes,
                quota_bytes,
            } => write!(
                f,
                "source buffer quota exceeded: current={current_bytes}, requested={requested_bytes}, quota={quota_bytes}"
            ),
            Self::InvalidState(msg) => write!(f, "invalid media state: {msg}"),
            Self::UnknownKeyId(_) => write!(f, "unknown Clear Key identifier"),
            Self::Cancelled => write!(f, "media operation cancelled"),
            Self::DecodeFailed(msg) => write!(f, "media decode failed: {msg}"),
        }
    }
}

impl std::error::Error for MediaError {}

// ============================================================================
// Media Pipeline: Container Demuxers, TimeRanges, and A/V Sync Clock
// ============================================================================

/// Supported media container formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ContainerFormat {
    /// RIFF/WAVE uncompressed PCM or IEEE float container.
    Wav,
    /// Free Lossless Audio Codec native container.
    Flac,
    /// Ogg bitstream carrying Opus audio.
    OggOpus,
    /// Duck IVF simple video container (VP8/VP9/AV1).
    Ivf,
    /// WebM / EBML container.
    WebM,
    /// ISO Base Media File Format / fragmented MP4.
    IsoBmff,
}

/// High-level media track kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrackKind {
    /// Audio track.
    Audio,
    /// Video track.
    Video,
}

/// Audio codec identifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AudioCodec {
    /// Uncompressed linear PCM or IEEE float PCM.
    Pcm,
    /// Free Lossless Audio Codec.
    Flac,
    /// Opus interactive audio codec (RFC 6716).
    Opus,
    /// Advanced Audio Coding (licensed; routed to platform decoder).
    Aac,
}

/// Video codec identifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VideoCodec {
    /// VP8 (RFC 6386).
    Vp8,
    /// VP9.
    Vp9,
    /// AOMedia Video 1.
    Av1,
    /// H.264 / AVC (licensed; routed to platform decoder).
    H264,
    /// H.265 / HEVC (licensed; routed to platform decoder).
    Hevc,
}

/// Unified audio or video codec identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MediaCodec {
    /// Audio codec.
    Audio(AudioCodec),
    /// Video codec.
    Video(VideoCodec),
}

/// Metadata for a single demuxed elementary stream track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DemuxedTrack {
    /// Container-assigned track identifier.
    pub id: u32,
    /// Whether this track carries audio or video.
    pub kind: TrackKind,
    /// Codec used by packets on this track.
    pub codec: MediaCodec,
    /// Timestamp clock ticks per second.
    pub timescale: u32,
    /// Audio sample rate in Hz, if known.
    pub sample_rate: Option<u32>,
    /// Audio channel count, if known.
    pub channels: Option<u16>,
    /// Bits per audio sample, if known.
    pub bits_per_sample: Option<u16>,
    /// Video pixel width, if known.
    pub width: Option<u32>,
    /// Video pixel height, if known.
    pub height: Option<u32>,
    /// Opus pre-skip sample count, if present.
    pub pre_skip: Option<u16>,
    /// Opus output gain in Q7.8 dB, if present.
    pub output_gain_db_q8: Option<i16>,
    /// Raw codec-private initialization bytes (e.g. FLAC STREAMINFO or OpusHead).
    pub codec_private: Vec<u8>,
}

/// A single demuxed elementary stream packet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaPacket {
    /// Identifier of the owning [`DemuxedTrack`].
    pub track_id: u32,
    /// Presentation timestamp in track timescale units.
    pub pts: i64,
    /// Decoding timestamp in track timescale units.
    pub dts: i64,
    /// Packet duration in track timescale units.
    pub duration: u64,
    /// Whether this packet is a random-access keyframe.
    pub keyframe: bool,
    /// Raw compressed or PCM packet payload bytes.
    pub data: Vec<u8>,
}

/// Output of [`demux_container`].
#[derive(Debug, Clone, PartialEq)]
pub struct DemuxedContainer {
    /// Detected container format.
    pub format: ContainerFormat,
    /// Elementary stream tracks discovered in the container.
    pub tracks: Vec<DemuxedTrack>,
    /// Demuxed packets in container order.
    pub packets: Vec<MediaPacket>,
    /// Container-declared or derived duration in seconds, if known.
    pub duration_secs: Option<f64>,
}

/// Sniffs the [`ContainerFormat`] from leading magic bytes.
#[must_use]
pub fn sniff_container(data: &[u8]) -> Option<ContainerFormat> {
    if data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WAVE" {
        return Some(ContainerFormat::Wav);
    }
    if data.len() >= 4 && &data[0..4] == b"fLaC" {
        return Some(ContainerFormat::Flac);
    }
    if data.len() >= 4 && &data[0..4] == b"OggS" {
        return Some(ContainerFormat::OggOpus);
    }
    if data.len() >= 4 && &data[0..4] == b"DKIF" {
        return Some(ContainerFormat::Ivf);
    }
    if data.len() >= 4 && data[0..4] == [0x1A, 0x45, 0xDF, 0xA3] {
        return Some(ContainerFormat::WebM);
    }
    if data.len() >= 8 && &data[4..8] == b"ftyp" {
        return Some(ContainerFormat::IsoBmff);
    }
    None
}

/// Demuxes a supported media container into tracks and packets within `limits`.
pub fn demux_container(data: &[u8], limits: &MediaLimits) -> Result<DemuxedContainer, MediaError> {
    if data.len() > limits.max_container_bytes {
        return Err(MediaError::LimitExceeded(
            "container exceeds max_container_bytes",
        ));
    }
    let format = sniff_container(data).ok_or(MediaError::Unsupported("unrecognized container"))?;
    match format {
        ContainerFormat::Wav => demux_wav(data, limits),
        ContainerFormat::Flac => demux_flac(data, limits),
        ContainerFormat::OggOpus => demux_ogg_opus(data, limits),
        ContainerFormat::Ivf => demux_ivf(data, limits),
        ContainerFormat::WebM => demux_webm(data, limits),
        ContainerFormat::IsoBmff => demux_isobmff(data, limits),
    }
}

/// Parsed WAV format header parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WavFmt {
    is_float: bool,
    channels: u16,
    sample_rate: u32,
    block_align: u16,
    bits_per_sample: u16,
}

fn parse_wav_chunks<'a>(data: &'a [u8]) -> Result<(WavFmt, &'a [u8]), MediaError> {
    if data.len() < 12 {
        return Err(MediaError::Truncated);
    }
    if &data[0..4] != b"RIFF" || &data[8..12] != b"WAVE" {
        return Err(MediaError::Malformed("invalid RIFF/WAVE header"));
    }
    let riff_size = u32::from_le_bytes([data[4], data[5], data[6], data[7]]) as usize;
    let riff_end = riff_size
        .checked_add(8)
        .ok_or(MediaError::Malformed("RIFF size overflow"))?;
    if riff_end > data.len() {
        return Err(MediaError::Truncated);
    }

    let mut pos = 12usize;
    let mut fmt: Option<WavFmt> = None;
    let mut pcm_data: Option<&'a [u8]> = None;
    let mut chunks_seen = 0usize;

    while pos < riff_end {
        chunks_seen += 1;
        if chunks_seen > MAX_CONTAINER_ELEMENTS {
            return Err(MediaError::LimitExceeded("too many WAV chunks"));
        }
        let header_end = pos.checked_add(8).ok_or(MediaError::Truncated)?;
        if header_end > riff_end {
            return Err(MediaError::Truncated);
        }
        let chunk_id = &data[pos..pos + 4];
        let chunk_size =
            u32::from_le_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]])
                as usize;
        let payload_end = header_end
            .checked_add(chunk_size)
            .ok_or(MediaError::Malformed("WAV chunk size overflow"))?;
        if payload_end > riff_end {
            return Err(MediaError::Truncated);
        }
        let payload = &data[header_end..payload_end];

        if chunk_id == b"fmt " {
            if payload.len() < 16 {
                return Err(MediaError::Malformed("WAV fmt chunk too short"));
            }
            let format_tag = u16::from_le_bytes([payload[0], payload[1]]);
            let channels = u16::from_le_bytes([payload[2], payload[3]]);
            let sample_rate = u32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]);
            let block_align = u16::from_le_bytes([payload[12], payload[13]]);
            let bits_per_sample = u16::from_le_bytes([payload[14], payload[15]]);
            if channels == 0 || sample_rate == 0 {
                return Err(MediaError::Malformed("invalid WAV channels or sample rate"));
            }
            let is_float = match format_tag {
                1 => {
                    if !matches!(bits_per_sample, 8 | 16 | 24 | 32) {
                        return Err(MediaError::Unsupported("unsupported WAV PCM bit depth"));
                    }
                    false
                }
                3 => {
                    if bits_per_sample != 32 {
                        return Err(MediaError::Unsupported(
                            "only 32-bit IEEE float WAV is supported",
                        ));
                    }
                    true
                }
                _ => return Err(MediaError::Unsupported("unsupported WAV format tag")),
            };
            let expected_block_align = usize::from(channels)
                .checked_mul(usize::from(bits_per_sample / 8))
                .ok_or(MediaError::Malformed("WAV block_align overflow"))?;
            if usize::from(block_align) != expected_block_align {
                return Err(MediaError::Malformed("WAV block_align mismatch"));
            }
            fmt = Some(WavFmt {
                is_float,
                channels,
                sample_rate,
                block_align,
                bits_per_sample,
            });
        } else if chunk_id == b"data" {
            pcm_data = Some(payload);
        }

        // RIFF chunks are word-aligned (padded to even byte count).
        let padded = if chunk_size % 2 == 1 {
            payload_end.checked_add(1).unwrap_or(riff_end)
        } else {
            payload_end
        };
        pos = padded.min(riff_end);
    }

    let fmt = fmt.ok_or(MediaError::Malformed("WAV missing fmt chunk"))?;
    let pcm_data = pcm_data.ok_or(MediaError::Malformed("WAV missing data chunk"))?;
    if pcm_data.len() % usize::from(fmt.block_align) != 0 {
        return Err(MediaError::Malformed(
            "WAV data length not aligned to frame size",
        ));
    }
    Ok((fmt, pcm_data))
}

fn demux_wav(data: &[u8], limits: &MediaLimits) -> Result<DemuxedContainer, MediaError> {
    if limits.max_tracks < 1 {
        return Err(MediaError::LimitExceeded("max_tracks exceeded"));
    }
    if limits.max_packets < 1 {
        return Err(MediaError::LimitExceeded("max_packets exceeded"));
    }
    let (fmt, pcm_data) = parse_wav_chunks(data)?;
    let frame_count = (pcm_data.len() / usize::from(fmt.block_align)) as u64;
    let duration_secs = frame_count as f64 / f64::from(fmt.sample_rate);
    let codec_private = vec![u8::from(fmt.is_float)];

    let track = DemuxedTrack {
        id: 1,
        kind: TrackKind::Audio,
        codec: MediaCodec::Audio(AudioCodec::Pcm),
        timescale: fmt.sample_rate,
        sample_rate: Some(fmt.sample_rate),
        channels: Some(fmt.channels),
        bits_per_sample: Some(fmt.bits_per_sample),
        width: None,
        height: None,
        pre_skip: None,
        output_gain_db_q8: None,
        codec_private,
    };

    let packet = MediaPacket {
        track_id: 1,
        pts: 0,
        dts: 0,
        duration: frame_count,
        keyframe: true,
        data: pcm_data.to_vec(),
    };

    Ok(DemuxedContainer {
        format: ContainerFormat::Wav,
        tracks: vec![track],
        packets: vec![packet],
        duration_secs: Some(duration_secs),
    })
}

/// Parsed FLAC `STREAMINFO` metadata block (34 bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlacStreamInfo {
    /// Minimum block size (in samples) used in the stream.
    pub min_block_size: u16,
    /// Maximum block size (in samples) used in the stream.
    pub max_block_size: u16,
    /// Minimum frame size in bytes (0 if unknown).
    pub min_frame_size: u32,
    /// Maximum frame size in bytes (0 if unknown).
    pub max_frame_size: u32,
    /// Sample rate in Hz.
    pub sample_rate: u32,
    /// Number of channels (1..=8).
    pub channels: u8,
    /// Bits per sample (4..=32).
    pub bits_per_sample: u8,
    /// Total interchannel samples in stream (0 if unknown).
    pub total_samples: u64,
}

fn parse_flac_streaminfo_block(block: &[u8]) -> Result<FlacStreamInfo, MediaError> {
    if block.len() != 34 {
        return Err(MediaError::Malformed("FLAC STREAMINFO must be 34 bytes"));
    }
    let min_block_size = u16::from_be_bytes([block[0], block[1]]);
    let max_block_size = u16::from_be_bytes([block[2], block[3]]);
    if min_block_size < 16 || max_block_size < min_block_size {
        return Err(MediaError::Malformed("invalid FLAC block size bounds"));
    }
    let min_frame_size =
        (u32::from(block[4]) << 16) | (u32::from(block[5]) << 8) | u32::from(block[6]);
    let max_frame_size =
        (u32::from(block[7]) << 16) | (u32::from(block[8]) << 8) | u32::from(block[9]);
    let sample_rate =
        (u32::from(block[10]) << 12) | (u32::from(block[11]) << 4) | (u32::from(block[12]) >> 4);
    let channels = ((block[12] >> 1) & 0x07) + 1;
    let bits_per_sample = (((block[12] & 0x01) << 4) | (block[13] >> 4)) + 1;
    let total_samples = (u64::from(block[13] & 0x0F) << 32)
        | (u64::from(block[14]) << 24)
        | (u64::from(block[15]) << 16)
        | (u64::from(block[16]) << 8)
        | u64::from(block[17]);

    if sample_rate == 0 {
        return Err(MediaError::Malformed("FLAC sample rate must be non-zero"));
    }
    if !(4..=32).contains(&bits_per_sample) {
        return Err(MediaError::Malformed("FLAC bits_per_sample out of range"));
    }

    Ok(FlacStreamInfo {
        min_block_size,
        max_block_size,
        min_frame_size,
        max_frame_size,
        sample_rate,
        channels,
        bits_per_sample,
        total_samples,
    })
}

/// Decodes a FLAC `STREAMINFO` block from either a raw 34-byte block or a full
/// `fLaC` bitstream.
pub fn decode_flac_streaminfo(data: &[u8]) -> Result<FlacStreamInfo, MediaError> {
    if data.len() == 34 && &data[0..4] != b"fLaC" {
        return parse_flac_streaminfo_block(data);
    }
    if data.len() < 42 || &data[0..4] != b"fLaC" {
        return Err(MediaError::Truncated);
    }
    let block_type = data[4] & 0x7F;
    let block_len =
        (usize::from(data[5]) << 16) | (usize::from(data[6]) << 8) | usize::from(data[7]);
    if block_type != 0 || block_len != 34 {
        return Err(MediaError::Malformed(
            "FLAC must start with 34-byte STREAMINFO",
        ));
    }
    parse_flac_streaminfo_block(&data[8..42])
}

fn demux_flac(data: &[u8], limits: &MediaLimits) -> Result<DemuxedContainer, MediaError> {
    if limits.max_tracks < 1 {
        return Err(MediaError::LimitExceeded("max_tracks exceeded"));
    }
    if data.len() < 8 || &data[0..4] != b"fLaC" {
        return Err(MediaError::Truncated);
    }

    let mut pos = 4usize;
    let mut stream_info: Option<(FlacStreamInfo, Vec<u8>)> = None;
    let mut blocks_seen = 0usize;

    loop {
        blocks_seen += 1;
        if blocks_seen > MAX_CONTAINER_ELEMENTS {
            return Err(MediaError::LimitExceeded("too many FLAC metadata blocks"));
        }
        let header_end = pos.checked_add(4).ok_or(MediaError::Truncated)?;
        if header_end > data.len() {
            return Err(MediaError::Truncated);
        }
        let is_last = (data[pos] & 0x80) != 0;
        let block_type = data[pos] & 0x7F;
        if block_type == 127 {
            return Err(MediaError::Malformed(
                "invalid FLAC metadata block type 127",
            ));
        }
        let block_len = (usize::from(data[pos + 1]) << 16)
            | (usize::from(data[pos + 2]) << 8)
            | usize::from(data[pos + 3]);
        let block_end = header_end
            .checked_add(block_len)
            .ok_or(MediaError::Malformed("FLAC metadata block overflow"))?;
        if block_end > data.len() {
            return Err(MediaError::Truncated);
        }
        if block_type == 0 {
            if stream_info.is_some() {
                return Err(MediaError::Malformed("duplicate FLAC STREAMINFO"));
            }
            let parsed = parse_flac_streaminfo_block(&data[header_end..block_end])?;
            stream_info = Some((parsed, data[header_end..block_end].to_vec()));
        }
        pos = block_end;
        if is_last {
            break;
        }
    }

    let (info, raw_info) =
        stream_info.ok_or(MediaError::Malformed("FLAC missing STREAMINFO block"))?;

    let mut packets = Vec::new();
    if pos < data.len() {
        let remaining = &data[pos..];
        if remaining.len() < 2 || remaining[0] != 0xFF || (remaining[1] & 0xFE) != 0xF8 {
            return Err(MediaError::Malformed("FLAC missing valid frame sync code"));
        }
        if limits.max_packets < 1 {
            return Err(MediaError::LimitExceeded("max_packets exceeded"));
        }
        packets.push(MediaPacket {
            track_id: 1,
            pts: 0,
            dts: 0,
            duration: info.total_samples,
            keyframe: true,
            data: remaining.to_vec(),
        });
    }

    let duration_secs = if info.total_samples > 0 {
        Some(info.total_samples as f64 / f64::from(info.sample_rate))
    } else {
        None
    };

    let track = DemuxedTrack {
        id: 1,
        kind: TrackKind::Audio,
        codec: MediaCodec::Audio(AudioCodec::Flac),
        timescale: info.sample_rate,
        sample_rate: Some(info.sample_rate),
        channels: Some(u16::from(info.channels)),
        bits_per_sample: Some(u16::from(info.bits_per_sample)),
        width: None,
        height: None,
        pre_skip: None,
        output_gain_db_q8: None,
        codec_private: raw_info,
    };

    Ok(DemuxedContainer {
        format: ContainerFormat::Flac,
        tracks: vec![track],
        packets,
        duration_secs,
    })
}

fn demux_ogg_opus(data: &[u8], limits: &MediaLimits) -> Result<DemuxedContainer, MediaError> {
    if limits.max_tracks < 1 {
        return Err(MediaError::LimitExceeded("max_tracks exceeded"));
    }

    let mut pos = 0usize;
    let mut track: Option<DemuxedTrack> = None;
    let mut packets = Vec::new();
    let mut last_granule: i64 = 0;
    let mut pages_seen = 0usize;

    while pos < data.len() {
        pages_seen += 1;
        if pages_seen > MAX_CONTAINER_ELEMENTS {
            return Err(MediaError::LimitExceeded("too many Ogg pages"));
        }
        let hdr_end = pos.checked_add(27).ok_or(MediaError::Truncated)?;
        if hdr_end > data.len() {
            return Err(MediaError::Truncated);
        }
        if &data[pos..pos + 4] != b"OggS" {
            return Err(MediaError::Malformed("invalid OggS capture pattern"));
        }
        if data[pos + 4] != 0 {
            return Err(MediaError::Unsupported(
                "unsupported Ogg stream structure version",
            ));
        }
        let granule_position = i64::from_le_bytes([
            data[pos + 6],
            data[pos + 7],
            data[pos + 8],
            data[pos + 9],
            data[pos + 10],
            data[pos + 11],
            data[pos + 12],
            data[pos + 13],
        ]);
        let serial = u32::from_le_bytes([
            data[pos + 14],
            data[pos + 15],
            data[pos + 16],
            data[pos + 17],
        ]);
        let page_segments = usize::from(data[pos + 26]);
        let seg_table_end = hdr_end
            .checked_add(page_segments)
            .ok_or(MediaError::Truncated)?;
        if seg_table_end > data.len() {
            return Err(MediaError::Truncated);
        }
        let mut payload_len = 0usize;
        for &lacing in &data[hdr_end..seg_table_end] {
            payload_len = payload_len
                .checked_add(usize::from(lacing))
                .ok_or(MediaError::Malformed("Ogg segment length overflow"))?;
        }
        let payload_end = seg_table_end
            .checked_add(payload_len)
            .ok_or(MediaError::Truncated)?;
        if payload_end > data.len() {
            return Err(MediaError::Truncated);
        }
        let payload = &data[seg_table_end..payload_end];

        if track.is_none() {
            if payload.len() < 19 || &payload[0..8] != b"OpusHead" {
                return Err(MediaError::Malformed("Ogg stream missing OpusHead header"));
            }
            let version = payload[8];
            if version != 1 {
                return Err(MediaError::Unsupported("unsupported OpusHead version"));
            }
            let channels = payload[9];
            if channels == 0 {
                return Err(MediaError::Malformed("OpusHead channels must be non-zero"));
            }
            let pre_skip = u16::from_le_bytes([payload[10], payload[11]]);
            let input_sample_rate =
                u32::from_le_bytes([payload[12], payload[13], payload[14], payload[15]]);
            let output_gain = i16::from_le_bytes([payload[16], payload[17]]);

            track = Some(DemuxedTrack {
                id: serial,
                kind: TrackKind::Audio,
                codec: MediaCodec::Audio(AudioCodec::Opus),
                timescale: 48_000,
                sample_rate: Some(if input_sample_rate == 0 {
                    48_000
                } else {
                    input_sample_rate
                }),
                channels: Some(u16::from(channels)),
                bits_per_sample: None,
                width: None,
                height: None,
                pre_skip: Some(pre_skip),
                output_gain_db_q8: Some(output_gain),
                codec_private: payload.to_vec(),
            });
        } else if payload.len() >= 8 && &payload[0..8] == b"OpusTags" {
            // Comment header page; skip emitting as an audio packet.
        } else if !payload.is_empty() {
            if packets.len() >= limits.max_packets {
                return Err(MediaError::LimitExceeded("max_packets exceeded"));
            }
            let duration = if granule_position > last_granule && last_granule >= 0 {
                (granule_position - last_granule) as u64
            } else {
                0
            };
            if granule_position > last_granule {
                last_granule = granule_position;
            }
            packets.push(MediaPacket {
                track_id: track.as_ref().map_or(serial, |t| t.id),
                pts: granule_position,
                dts: granule_position,
                duration,
                keyframe: true,
                data: payload.to_vec(),
            });
        }

        pos = payload_end;
    }

    let track = track.ok_or(MediaError::Malformed("Ogg container has no OpusHead"))?;
    let pre_skip = i64::from(track.pre_skip.unwrap_or(0));
    let duration_secs = if last_granule > pre_skip {
        Some((last_granule - pre_skip) as f64 / 48_000.0)
    } else {
        None
    };

    Ok(DemuxedContainer {
        format: ContainerFormat::OggOpus,
        tracks: vec![track],
        packets,
        duration_secs,
    })
}

fn demux_ivf(data: &[u8], limits: &MediaLimits) -> Result<DemuxedContainer, MediaError> {
    if limits.max_tracks < 1 {
        return Err(MediaError::LimitExceeded("max_tracks exceeded"));
    }
    if data.len() < 32 {
        return Err(MediaError::Truncated);
    }
    if &data[0..4] != b"DKIF" {
        return Err(MediaError::Malformed("invalid IVF signature"));
    }
    let version = u16::from_le_bytes([data[4], data[5]]);
    if version != 0 {
        return Err(MediaError::Unsupported("unsupported IVF version"));
    }
    let header_len = usize::from(u16::from_le_bytes([data[6], data[7]]));
    if header_len < 32 || header_len > data.len() {
        return Err(MediaError::Malformed("invalid IVF header length"));
    }
    let codec = match &data[8..12] {
        b"VP80" => VideoCodec::Vp8,
        b"VP90" => VideoCodec::Vp9,
        b"AV01" => VideoCodec::Av1,
        _ => return Err(MediaError::Unsupported("unsupported IVF video FourCC")),
    };
    let width = u32::from(u16::from_le_bytes([data[12], data[13]]));
    let height = u32::from(u16::from_le_bytes([data[14], data[15]]));
    if width == 0 || height == 0 {
        return Err(MediaError::Malformed("IVF dimensions must be non-zero"));
    }
    let timebase_den = u32::from_le_bytes([data[16], data[17], data[18], data[19]]);
    let timebase_num = u32::from_le_bytes([data[20], data[21], data[22], data[23]]);
    let timescale = if timebase_den == 0 { 1 } else { timebase_den };
    let tick_step = if timebase_num == 0 { 1 } else { timebase_num };

    let mut pos = header_len;
    let mut packets = Vec::new();
    let mut max_pts = 0i64;

    while pos < data.len() {
        let frame_hdr_end = pos.checked_add(12).ok_or(MediaError::Truncated)?;
        if frame_hdr_end > data.len() {
            return Err(MediaError::Truncated);
        }
        let frame_size =
            u32::from_le_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]) as usize;
        let pts = i64::from_le_bytes([
            data[pos + 4],
            data[pos + 5],
            data[pos + 6],
            data[pos + 7],
            data[pos + 8],
            data[pos + 9],
            data[pos + 10],
            data[pos + 11],
        ]);
        let frame_end = frame_hdr_end
            .checked_add(frame_size)
            .ok_or(MediaError::Malformed("IVF frame size overflow"))?;
        if frame_end > data.len() {
            return Err(MediaError::Truncated);
        }
        if packets.len() >= limits.max_packets {
            return Err(MediaError::LimitExceeded("max_packets exceeded"));
        }
        let payload = &data[frame_hdr_end..frame_end];
        let keyframe = match codec {
            VideoCodec::Vp8 => !payload.is_empty() && (payload[0] & 1) == 0,
            _ => packets.is_empty(),
        };
        if pts > max_pts {
            max_pts = pts;
        }
        packets.push(MediaPacket {
            track_id: 1,
            pts,
            dts: pts,
            duration: u64::from(tick_step),
            keyframe,
            data: payload.to_vec(),
        });
        pos = frame_end;
    }

    let duration_secs = if packets.is_empty() {
        None
    } else {
        Some((max_pts.saturating_add(i64::from(tick_step))) as f64 / f64::from(timescale))
    };

    let track = DemuxedTrack {
        id: 1,
        kind: TrackKind::Video,
        codec: MediaCodec::Video(codec),
        timescale,
        sample_rate: None,
        channels: None,
        bits_per_sample: None,
        width: Some(width),
        height: Some(height),
        pre_skip: None,
        output_gain_db_q8: None,
        codec_private: Vec::new(),
    };

    Ok(DemuxedContainer {
        format: ContainerFormat::Ivf,
        tracks: vec![track],
        packets,
        duration_secs,
    })
}

/// Reads an EBML element ID (preserving the leading length marker bit).
fn read_ebml_id(data: &[u8], pos: usize) -> Result<(u32, usize), MediaError> {
    let first = *data.get(pos).ok_or(MediaError::Truncated)?;
    let len = first.leading_zeros() as usize + 1;
    if len == 0 || len > 4 {
        return Err(MediaError::Malformed("invalid EBML element ID length"));
    }
    let end = pos.checked_add(len).ok_or(MediaError::Truncated)?;
    if end > data.len() {
        return Err(MediaError::Truncated);
    }
    let mut id = 0u32;
    for &b in &data[pos..end] {
        id = (id << 8) | u32::from(b);
    }
    Ok((id, end))
}

/// Reads an EBML variable-size integer data size (stripping the marker bit).
/// Returns `(Option<usize>, next_pos)` where `None` means unknown/unbounded size.
fn read_ebml_size(data: &[u8], pos: usize) -> Result<(Option<usize>, usize), MediaError> {
    let first = *data.get(pos).ok_or(MediaError::Truncated)?;
    let len = first.leading_zeros() as usize + 1;
    if len == 0 || len > 8 {
        return Err(MediaError::Malformed("invalid EBML VINT size length"));
    }
    let end = pos.checked_add(len).ok_or(MediaError::Truncated)?;
    if end > data.len() {
        return Err(MediaError::Truncated);
    }
    let mask = if len == 8 {
        0u8
    } else {
        (1u8 << (8 - len)) - 1
    };
    let mut value = u64::from(first & mask);
    let mut all_ones = u64::from(mask);
    for &b in &data[pos + 1..end] {
        value = (value << 8) | u64::from(b);
        all_ones = (all_ones << 8) | 0xFF;
    }
    if value == all_ones {
        return Ok((None, end));
    }
    let size =
        usize::try_from(value).map_err(|_| MediaError::LimitExceeded("EBML size too large"))?;
    Ok((Some(size), end))
}

fn read_ebml_uint(payload: &[u8]) -> Result<u64, MediaError> {
    if payload.len() > 8 {
        return Err(MediaError::Malformed(
            "EBML unsigned int wider than 8 bytes",
        ));
    }
    let mut v = 0u64;
    for &b in payload {
        v = (v << 8) | u64::from(b);
    }
    Ok(v)
}

fn read_ebml_float(payload: &[u8]) -> Result<f64, MediaError> {
    match payload.len() {
        4 => Ok(f64::from(f32::from_be_bytes([
            payload[0], payload[1], payload[2], payload[3],
        ]))),
        8 => Ok(f64::from_be_bytes([
            payload[0], payload[1], payload[2], payload[3], payload[4], payload[5], payload[6],
            payload[7],
        ])),
        _ => Err(MediaError::Malformed("EBML float must be 4 or 8 bytes")),
    }
}

fn demux_webm(data: &[u8], limits: &MediaLimits) -> Result<DemuxedContainer, MediaError> {
    let mut pos = 0usize;
    let mut elements = 0usize;

    let (ebml_id, next) = read_ebml_id(data, pos)?;
    if ebml_id != 0x1A45_DFA3 {
        return Err(MediaError::Malformed("missing EBML header"));
    }
    let (ebml_size, header_start) = read_ebml_size(data, next)?;
    let ebml_size = ebml_size.ok_or(MediaError::Malformed("EBML header must have known size"))?;
    let header_end = header_start
        .checked_add(ebml_size)
        .ok_or(MediaError::Malformed("EBML header size overflow"))?;
    if header_end > data.len() {
        return Err(MediaError::Truncated);
    }

    // Parse EBML header children to verify DocType == "webm".
    let mut doc_type: Option<&[u8]> = None;
    let mut hpos = header_start;
    while hpos < header_end {
        elements += 1;
        if elements > MAX_CONTAINER_ELEMENTS {
            return Err(MediaError::LimitExceeded("too many EBML elements"));
        }
        let (id, p1) = read_ebml_id(data, hpos)?;
        let (sz, p2) = read_ebml_size(data, p1)?;
        let sz = sz.ok_or(MediaError::Malformed("unknown size in EBML header"))?;
        let end = p2.checked_add(sz).ok_or(MediaError::Truncated)?;
        if end > header_end {
            return Err(MediaError::Truncated);
        }
        if id == 0x4282 {
            doc_type = Some(&data[p2..end]);
        }
        hpos = end;
    }
    if doc_type != Some(b"webm".as_slice()) {
        return Err(MediaError::Unsupported("EBML DocType is not webm"));
    }

    pos = header_end;
    let mut tracks = Vec::new();
    let mut packets = Vec::new();

    while pos < data.len() {
        elements += 1;
        if elements > MAX_CONTAINER_ELEMENTS {
            return Err(MediaError::LimitExceeded("too many WebM elements"));
        }
        let (id, p1) = read_ebml_id(data, pos)?;
        let (sz, p2) = read_ebml_size(data, p1)?;
        let seg_end = match sz {
            Some(s) => {
                let e = p2
                    .checked_add(s)
                    .ok_or(MediaError::Malformed("WebM element overflow"))?;
                if e > data.len() {
                    return Err(MediaError::Truncated);
                }
                e
            }
            None => data.len(),
        };

        if id == 0x1853_8067 {
            // Segment
            let mut spos = p2;
            while spos < seg_end {
                elements += 1;
                if elements > MAX_CONTAINER_ELEMENTS {
                    return Err(MediaError::LimitExceeded("too many WebM segment elements"));
                }
                let (cid, c1) = read_ebml_id(data, spos)?;
                let (csz, c2) = read_ebml_size(data, c1)?;
                let cend = match csz {
                    Some(s) => {
                        let e = c2
                            .checked_add(s)
                            .ok_or(MediaError::Malformed("WebM child overflow"))?;
                        if e > seg_end {
                            return Err(MediaError::Truncated);
                        }
                        e
                    }
                    None => seg_end,
                };

                if cid == 0x1654_AE6B {
                    // Tracks
                    parse_webm_tracks(&data[c2..cend], limits, &mut tracks, &mut elements)?;
                } else if cid == 0x1F43_B675 {
                    // Cluster
                    parse_webm_cluster(&data[c2..cend], limits, &mut packets, &mut elements)?;
                }
                spos = cend;
            }
        }
        pos = seg_end;
    }

    if tracks.is_empty() {
        return Err(MediaError::Malformed("WebM container contains no tracks"));
    }

    Ok(DemuxedContainer {
        format: ContainerFormat::WebM,
        tracks,
        packets,
        duration_secs: None,
    })
}

fn parse_webm_tracks(
    buf: &[u8],
    limits: &MediaLimits,
    tracks: &mut Vec<DemuxedTrack>,
    elements: &mut usize,
) -> Result<(), MediaError> {
    let mut pos = 0usize;
    while pos < buf.len() {
        *elements += 1;
        if *elements > MAX_CONTAINER_ELEMENTS {
            return Err(MediaError::LimitExceeded("too many WebM track elements"));
        }
        let (id, p1) = read_ebml_id(buf, pos)?;
        let (sz, p2) = read_ebml_size(buf, p1)?;
        let sz = sz.ok_or(MediaError::Malformed("unknown size in WebM Tracks"))?;
        let end = p2.checked_add(sz).ok_or(MediaError::Truncated)?;
        if end > buf.len() {
            return Err(MediaError::Truncated);
        }
        if id == 0xAE {
            if tracks.len() >= limits.max_tracks {
                return Err(MediaError::LimitExceeded("max_tracks exceeded"));
            }
            let track = parse_webm_track_entry(&buf[p2..end], elements)?;
            tracks.push(track);
        }
        pos = end;
    }
    Ok(())
}

fn parse_webm_track_entry(buf: &[u8], elements: &mut usize) -> Result<DemuxedTrack, MediaError> {
    let mut pos = 0usize;
    let mut track_number: Option<u32> = None;
    let mut track_type: Option<u64> = None;
    let mut codec_id: Option<&[u8]> = None;
    let mut width: Option<u32> = None;
    let mut height: Option<u32> = None;
    let mut sample_rate: Option<u32> = None;
    let mut channels: Option<u16> = None;

    while pos < buf.len() {
        *elements += 1;
        if *elements > MAX_CONTAINER_ELEMENTS {
            return Err(MediaError::LimitExceeded(
                "too many WebM TrackEntry elements",
            ));
        }
        let (id, p1) = read_ebml_id(buf, pos)?;
        let (sz, p2) = read_ebml_size(buf, p1)?;
        let sz = sz.ok_or(MediaError::Malformed("unknown size in TrackEntry"))?;
        let end = p2.checked_add(sz).ok_or(MediaError::Truncated)?;
        if end > buf.len() {
            return Err(MediaError::Truncated);
        }
        let payload = &buf[p2..end];
        match id {
            0xD7 => {
                track_number = Some(
                    u32::try_from(read_ebml_uint(payload)?)
                        .map_err(|_| MediaError::Malformed("WebM TrackNumber overflow"))?,
                );
            }
            0x83 => track_type = Some(read_ebml_uint(payload)?),
            0x86 => codec_id = Some(payload),
            0xE0 => {
                // Video settings
                let mut vpos = 0usize;
                while vpos < payload.len() {
                    *elements += 1;
                    let (vid, vp1) = read_ebml_id(payload, vpos)?;
                    let (vsz, vp2) = read_ebml_size(payload, vp1)?;
                    let vsz = vsz.ok_or(MediaError::Malformed("unknown size in Video"))?;
                    let vend = vp2.checked_add(vsz).ok_or(MediaError::Truncated)?;
                    if vend > payload.len() {
                        return Err(MediaError::Truncated);
                    }
                    if vid == 0xB0 {
                        width = Some(
                            u32::try_from(read_ebml_uint(&payload[vp2..vend])?)
                                .map_err(|_| MediaError::Malformed("WebM PixelWidth overflow"))?,
                        );
                    } else if vid == 0xBA {
                        height = Some(
                            u32::try_from(read_ebml_uint(&payload[vp2..vend])?)
                                .map_err(|_| MediaError::Malformed("WebM PixelHeight overflow"))?,
                        );
                    }
                    vpos = vend;
                }
            }
            0xE1 => {
                // Audio settings
                let mut apos = 0usize;
                while apos < payload.len() {
                    *elements += 1;
                    let (aid, ap1) = read_ebml_id(payload, apos)?;
                    let (asz, ap2) = read_ebml_size(payload, ap1)?;
                    let asz = asz.ok_or(MediaError::Malformed("unknown size in Audio"))?;
                    let aend = ap2.checked_add(asz).ok_or(MediaError::Truncated)?;
                    if aend > payload.len() {
                        return Err(MediaError::Truncated);
                    }
                    if aid == 0xB5 {
                        let sr = read_ebml_float(&payload[ap2..aend])?;
                        if sr.is_finite() && sr > 0.0 && sr <= f64::from(u32::MAX) {
                            sample_rate = Some(sr as u32);
                        }
                    } else if aid == 0x9F {
                        channels = Some(
                            u16::try_from(read_ebml_uint(&payload[ap2..aend])?)
                                .map_err(|_| MediaError::Malformed("WebM Channels overflow"))?,
                        );
                    }
                    apos = aend;
                }
            }
            _ => {}
        }
        pos = end;
    }

    let id = track_number.ok_or(MediaError::Malformed("WebM TrackEntry missing TrackNumber"))?;
    let kind = match track_type {
        Some(1) => TrackKind::Video,
        Some(2) => TrackKind::Audio,
        _ => return Err(MediaError::Unsupported("unsupported WebM TrackType")),
    };
    let codec = match codec_id {
        Some(b"V_VP8") => MediaCodec::Video(VideoCodec::Vp8),
        Some(b"V_VP9") => MediaCodec::Video(VideoCodec::Vp9),
        Some(b"V_AV1") => MediaCodec::Video(VideoCodec::Av1),
        Some(b"A_OPUS") => MediaCodec::Audio(AudioCodec::Opus),
        Some(b"A_FLAC") => MediaCodec::Audio(AudioCodec::Flac),
        Some(b"A_AAC") => MediaCodec::Audio(AudioCodec::Aac),
        _ => return Err(MediaError::Unsupported("unsupported WebM CodecID")),
    };

    Ok(DemuxedTrack {
        id,
        kind,
        codec,
        timescale: 1_000,
        sample_rate,
        channels,
        bits_per_sample: None,
        width,
        height,
        pre_skip: None,
        output_gain_db_q8: None,
        codec_private: Vec::new(),
    })
}

fn parse_webm_cluster(
    buf: &[u8],
    limits: &MediaLimits,
    packets: &mut Vec<MediaPacket>,
    elements: &mut usize,
) -> Result<(), MediaError> {
    let mut pos = 0usize;
    let mut cluster_ts: i64 = 0;

    while pos < buf.len() {
        *elements += 1;
        if *elements > MAX_CONTAINER_ELEMENTS {
            return Err(MediaError::LimitExceeded("too many WebM cluster elements"));
        }
        let (id, p1) = read_ebml_id(buf, pos)?;
        let (sz, p2) = read_ebml_size(buf, p1)?;
        let sz = sz.ok_or(MediaError::Malformed("unknown size in WebM Cluster"))?;
        let end = p2.checked_add(sz).ok_or(MediaError::Truncated)?;
        if end > buf.len() {
            return Err(MediaError::Truncated);
        }
        let payload = &buf[p2..end];
        if id == 0xE7 {
            cluster_ts = i64::try_from(read_ebml_uint(payload)?)
                .map_err(|_| MediaError::Malformed("WebM Cluster Timestamp overflow"))?;
        } else if id == 0xA3 {
            // SimpleBlock: VINT track_number, i16 BE rel_ts, u8 flags, frame data
            let (track_num, after_tn) = read_ebml_size(payload, 0)?;
            let track_num =
                track_num.ok_or(MediaError::Malformed("invalid SimpleBlock track number"))?;
            let hdr_end = after_tn.checked_add(3).ok_or(MediaError::Truncated)?;
            if hdr_end > payload.len() {
                return Err(MediaError::Truncated);
            }
            let rel_ts = i16::from_be_bytes([payload[after_tn], payload[after_tn + 1]]);
            let flags = payload[after_tn + 2];
            let keyframe = (flags & 0x80) != 0;
            if packets.len() >= limits.max_packets {
                return Err(MediaError::LimitExceeded("max_packets exceeded"));
            }
            let pts = cluster_ts.saturating_add(i64::from(rel_ts));
            packets.push(MediaPacket {
                track_id: u32::try_from(track_num)
                    .map_err(|_| MediaError::Malformed("SimpleBlock track ID overflow"))?,
                pts,
                dts: pts,
                duration: 0,
                keyframe,
                data: payload[hdr_end..].to_vec(),
            });
        }
        pos = end;
    }
    Ok(())
}

/// Parses a single ISO-BMFF box header at `pos` within `buf`.
/// Returns `(box_type, payload_start, box_end)`.
fn read_bmff_box(buf: &[u8], pos: usize) -> Result<([u8; 4], usize, usize), MediaError> {
    let hdr_end = pos.checked_add(8).ok_or(MediaError::Truncated)?;
    if hdr_end > buf.len() {
        return Err(MediaError::Truncated);
    }
    let size32 = u32::from_be_bytes([buf[pos], buf[pos + 1], buf[pos + 2], buf[pos + 3]]);
    let box_type = [buf[pos + 4], buf[pos + 5], buf[pos + 6], buf[pos + 7]];
    let (payload_start, box_end) = if size32 == 0 {
        (hdr_end, buf.len())
    } else if size32 == 1 {
        let ext_end = pos.checked_add(16).ok_or(MediaError::Truncated)?;
        if ext_end > buf.len() {
            return Err(MediaError::Truncated);
        }
        let size64 = u64::from_be_bytes([
            buf[pos + 8],
            buf[pos + 9],
            buf[pos + 10],
            buf[pos + 11],
            buf[pos + 12],
            buf[pos + 13],
            buf[pos + 14],
            buf[pos + 15],
        ]);
        if size64 < 16 {
            return Err(MediaError::Malformed("ISO-BMFF largesize < 16"));
        }
        let sz = usize::try_from(size64)
            .map_err(|_| MediaError::LimitExceeded("ISO-BMFF box too large"))?;
        let end = pos
            .checked_add(sz)
            .ok_or(MediaError::Malformed("ISO-BMFF box overflow"))?;
        (ext_end, end)
    } else {
        if size32 < 8 {
            return Err(MediaError::Malformed("ISO-BMFF box size < 8"));
        }
        let end = pos
            .checked_add(size32 as usize)
            .ok_or(MediaError::Malformed("ISO-BMFF box overflow"))?;
        (hdr_end, end)
    };
    if box_end > buf.len() {
        return Err(MediaError::Truncated);
    }
    Ok((box_type, payload_start, box_end))
}

fn demux_isobmff(data: &[u8], limits: &MediaLimits) -> Result<DemuxedContainer, MediaError> {
    let mut pos = 0usize;
    let mut saw_ftyp = false;
    let mut duration_secs: Option<f64> = None;
    let mut tracks = Vec::new();
    let mut packets = Vec::new();
    let mut last_moof_track_id: u32 = 1;
    let mut last_moof_base_dts: i64 = 0;
    let mut boxes_seen = 0usize;

    while pos < data.len() {
        boxes_seen += 1;
        if boxes_seen > MAX_CONTAINER_ELEMENTS {
            return Err(MediaError::LimitExceeded("too many ISO-BMFF boxes"));
        }
        let (box_type, payload_start, box_end) = read_bmff_box(data, pos)?;
        let payload = &data[payload_start..box_end];

        match &box_type {
            b"ftyp" => {
                if payload.len() < 8 {
                    return Err(MediaError::Malformed("ISO-BMFF ftyp box too short"));
                }
                saw_ftyp = true;
            }
            b"moov" => {
                parse_moov(
                    payload,
                    limits,
                    &mut duration_secs,
                    &mut tracks,
                    &mut boxes_seen,
                    1,
                )?;
            }
            b"moof" => {
                let (tid, base_dts) = parse_moof(payload, &mut boxes_seen, 1)?;
                last_moof_track_id = tid;
                last_moof_base_dts = base_dts;
            }
            b"mdat" if !payload.is_empty() => {
                if packets.len() >= limits.max_packets {
                    return Err(MediaError::LimitExceeded("max_packets exceeded"));
                }
                packets.push(MediaPacket {
                    track_id: last_moof_track_id,
                    pts: last_moof_base_dts,
                    dts: last_moof_base_dts,
                    duration: 0,
                    keyframe: packets.is_empty(),
                    data: payload.to_vec(),
                });
            }
            _ => {}
        }
        pos = box_end;
    }

    if !saw_ftyp {
        return Err(MediaError::Malformed("ISO-BMFF missing ftyp box"));
    }

    Ok(DemuxedContainer {
        format: ContainerFormat::IsoBmff,
        tracks,
        packets,
        duration_secs,
    })
}

fn parse_moov(
    buf: &[u8],
    limits: &MediaLimits,
    duration_secs: &mut Option<f64>,
    tracks: &mut Vec<DemuxedTrack>,
    boxes_seen: &mut usize,
    depth: usize,
) -> Result<(), MediaError> {
    if depth > MAX_CONTAINER_DEPTH {
        return Err(MediaError::LimitExceeded("ISO-BMFF nesting depth exceeded"));
    }
    let mut pos = 0usize;
    while pos < buf.len() {
        *boxes_seen += 1;
        if *boxes_seen > MAX_CONTAINER_ELEMENTS {
            return Err(MediaError::LimitExceeded("too many ISO-BMFF boxes"));
        }
        let (box_type, payload_start, box_end) = read_bmff_box(buf, pos)?;
        let payload = &buf[payload_start..box_end];
        if &box_type == b"mvhd" {
            if payload.len() < 20 {
                return Err(MediaError::Malformed("mvhd box too short"));
            }
            let version = payload[0];
            let (timescale, duration) = if version == 0 {
                let ts = u32::from_be_bytes([payload[12], payload[13], payload[14], payload[15]]);
                let dur = u32::from_be_bytes([payload[16], payload[17], payload[18], payload[19]]);
                (ts, u64::from(dur))
            } else if version == 1 {
                if payload.len() < 32 {
                    return Err(MediaError::Malformed("mvhd v1 box too short"));
                }
                let ts = u32::from_be_bytes([payload[20], payload[21], payload[22], payload[23]]);
                let dur = u64::from_be_bytes([
                    payload[24],
                    payload[25],
                    payload[26],
                    payload[27],
                    payload[28],
                    payload[29],
                    payload[30],
                    payload[31],
                ]);
                (ts, dur)
            } else {
                return Err(MediaError::Unsupported("unsupported mvhd version"));
            };
            if timescale > 0 && duration > 0 {
                *duration_secs = Some(duration as f64 / f64::from(timescale));
            }
        } else if &box_type == b"trak" {
            if tracks.len() >= limits.max_tracks {
                return Err(MediaError::LimitExceeded("max_tracks exceeded"));
            }
            if let Some(track) = parse_trak(payload, boxes_seen, depth + 1)? {
                tracks.push(track);
            }
        }
        pos = box_end;
    }
    Ok(())
}

fn parse_trak(
    buf: &[u8],
    boxes_seen: &mut usize,
    depth: usize,
) -> Result<Option<DemuxedTrack>, MediaError> {
    if depth > MAX_CONTAINER_DEPTH {
        return Err(MediaError::LimitExceeded("ISO-BMFF nesting depth exceeded"));
    }
    let mut pos = 0usize;
    let mut track_id: u32 = 1;
    let mut width: Option<u32> = None;
    let mut height: Option<u32> = None;
    let mut timescale: u32 = 1_000;
    let mut kind: Option<TrackKind> = None;
    let mut codec: Option<MediaCodec> = None;

    while pos < buf.len() {
        *boxes_seen += 1;
        if *boxes_seen > MAX_CONTAINER_ELEMENTS {
            return Err(MediaError::LimitExceeded("too many ISO-BMFF boxes"));
        }
        let (box_type, payload_start, box_end) = read_bmff_box(buf, pos)?;
        let payload = &buf[payload_start..box_end];
        if &box_type == b"tkhd" && payload.len() >= 84 {
            let version = payload[0];
            if version == 0 {
                track_id = u32::from_be_bytes([payload[12], payload[13], payload[14], payload[15]]);
                let w_fixed =
                    u32::from_be_bytes([payload[76], payload[77], payload[78], payload[79]]);
                let h_fixed =
                    u32::from_be_bytes([payload[80], payload[81], payload[82], payload[83]]);
                if w_fixed > 0 && h_fixed > 0 {
                    width = Some(w_fixed >> 16);
                    height = Some(h_fixed >> 16);
                }
            }
        } else if &box_type == b"mdia" {
            parse_mdia(
                payload,
                &mut timescale,
                &mut kind,
                &mut codec,
                boxes_seen,
                depth + 1,
            )?;
        }
        pos = box_end;
    }

    let kind = match kind {
        Some(k) => k,
        None => return Ok(None),
    };
    let codec = codec.unwrap_or(match kind {
        TrackKind::Video => MediaCodec::Video(VideoCodec::H264),
        TrackKind::Audio => MediaCodec::Audio(AudioCodec::Aac),
    });

    Ok(Some(DemuxedTrack {
        id: track_id,
        kind,
        codec,
        timescale,
        sample_rate: None,
        channels: None,
        bits_per_sample: None,
        width,
        height,
        pre_skip: None,
        output_gain_db_q8: None,
        codec_private: Vec::new(),
    }))
}

fn parse_mdia(
    buf: &[u8],
    timescale: &mut u32,
    kind: &mut Option<TrackKind>,
    codec: &mut Option<MediaCodec>,
    boxes_seen: &mut usize,
    depth: usize,
) -> Result<(), MediaError> {
    if depth > MAX_CONTAINER_DEPTH {
        return Err(MediaError::LimitExceeded("ISO-BMFF nesting depth exceeded"));
    }
    let mut pos = 0usize;
    while pos < buf.len() {
        *boxes_seen += 1;
        if *boxes_seen > MAX_CONTAINER_ELEMENTS {
            return Err(MediaError::LimitExceeded("too many ISO-BMFF boxes"));
        }
        let (box_type, payload_start, box_end) = read_bmff_box(buf, pos)?;
        let payload = &buf[payload_start..box_end];
        match &box_type {
            b"mdhd" if payload.len() >= 16 => {
                if payload[0] == 0 {
                    let ts =
                        u32::from_be_bytes([payload[12], payload[13], payload[14], payload[15]]);
                    if ts > 0 {
                        *timescale = ts;
                    }
                }
            }
            b"hdlr" if payload.len() >= 12 => match &payload[8..12] {
                b"vide" => *kind = Some(TrackKind::Video),
                b"soun" => *kind = Some(TrackKind::Audio),
                _ => {}
            },
            b"minf" | b"stbl" => {
                parse_mdia(payload, timescale, kind, codec, boxes_seen, depth + 1)?;
            }
            b"stsd" if payload.len() >= 16 => {
                // FullBox (4 bytes) + entry_count (4 bytes) + first sample entry box
                let (entry_type, _, _) = read_bmff_box(payload, 8)?;
                *codec = match &entry_type {
                    b"avc1" | b"avc3" => Some(MediaCodec::Video(VideoCodec::H264)),
                    b"hvc1" | b"hev1" => Some(MediaCodec::Video(VideoCodec::Hevc)),
                    b"av01" => Some(MediaCodec::Video(VideoCodec::Av1)),
                    b"vp09" => Some(MediaCodec::Video(VideoCodec::Vp9)),
                    b"vp08" => Some(MediaCodec::Video(VideoCodec::Vp8)),
                    b"mp4a" => Some(MediaCodec::Audio(AudioCodec::Aac)),
                    b"Opus" => Some(MediaCodec::Audio(AudioCodec::Opus)),
                    b"fLaC" => Some(MediaCodec::Audio(AudioCodec::Flac)),
                    _ => *codec,
                };
            }
            _ => {}
        }
        pos = box_end;
    }
    Ok(())
}

fn parse_moof(buf: &[u8], boxes_seen: &mut usize, depth: usize) -> Result<(u32, i64), MediaError> {
    if depth > MAX_CONTAINER_DEPTH {
        return Err(MediaError::LimitExceeded("ISO-BMFF nesting depth exceeded"));
    }
    let mut track_id = 1u32;
    let mut base_dts = 0i64;
    let mut pos = 0usize;
    while pos < buf.len() {
        *boxes_seen += 1;
        if *boxes_seen > MAX_CONTAINER_ELEMENTS {
            return Err(MediaError::LimitExceeded("too many ISO-BMFF boxes"));
        }
        let (box_type, payload_start, box_end) = read_bmff_box(buf, pos)?;
        let payload = &buf[payload_start..box_end];
        if &box_type == b"traf" {
            let mut tpos = 0usize;
            while tpos < payload.len() {
                *boxes_seen += 1;
                let (t_type, tp_start, t_end) = read_bmff_box(payload, tpos)?;
                let tpay = &payload[tp_start..t_end];
                if &t_type == b"tfhd" && tpay.len() >= 8 {
                    track_id = u32::from_be_bytes([tpay[4], tpay[5], tpay[6], tpay[7]]);
                } else if &t_type == b"tfdt" && tpay.len() >= 8 {
                    if tpay[0] == 0 {
                        base_dts =
                            i64::from(u32::from_be_bytes([tpay[4], tpay[5], tpay[6], tpay[7]]));
                    } else if tpay[0] == 1 && tpay.len() >= 12 {
                        let v = u64::from_be_bytes([
                            tpay[4], tpay[5], tpay[6], tpay[7], tpay[8], tpay[9], tpay[10],
                            tpay[11],
                        ]);
                        base_dts = i64::try_from(v).unwrap_or(i64::MAX);
                    }
                }
                tpos = t_end;
            }
        }
        pos = box_end;
    }
    Ok((track_id, base_dts))
}

/// A single closed time interval `[start, end]` in seconds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TimeRange {
    /// Interval start time in seconds.
    pub start: f64,
    /// Interval end time in seconds.
    pub end: f64,
}

/// Normalized, sorted, non-overlapping list of [`TimeRange`] intervals.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TimeRanges {
    ranges: Vec<TimeRange>,
}

impl TimeRanges {
    /// Creates an empty `TimeRanges` collection.
    #[must_use]
    pub fn new() -> Self {
        Self { ranges: Vec::new() }
    }

    /// Returns the number of disjoint time ranges.
    #[must_use]
    pub fn len(&self) -> usize {
        self.ranges.len()
    }

    /// Returns `true` if no ranges are present.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    /// Returns the normalized slice of disjoint ranges.
    #[must_use]
    pub fn ranges(&self) -> &[TimeRange] {
        &self.ranges
    }

    /// Clears all ranges.
    pub fn clear(&mut self) {
        self.ranges.clear();
    }

    /// Inserts `[start, end]` and merges any overlapping or adjacent ranges.
    pub fn add(&mut self, start: f64, end: f64) -> Result<(), MediaError> {
        if !start.is_finite() || !end.is_finite() || start < 0.0 || end < start {
            return Err(MediaError::Malformed("invalid TimeRange bounds"));
        }
        self.ranges.push(TimeRange { start, end });
        self.ranges
            .sort_by(|a, b| a.start.total_cmp(&b.start).then(a.end.total_cmp(&b.end)));

        let mut merged: Vec<TimeRange> = Vec::with_capacity(self.ranges.len());
        for range in self.ranges.drain(..) {
            if let Some(last) = merged.last_mut() {
                if range.start <= last.end {
                    if range.end > last.end {
                        last.end = range.end;
                    }
                    continue;
                }
            }
            merged.push(range);
        }
        self.ranges = merged;
        Ok(())
    }

    /// Removes the interval `[start, end]`, trimming or splitting overlapping ranges.
    pub fn remove(&mut self, start: f64, end: f64) -> Result<(), MediaError> {
        if !start.is_finite() || !end.is_finite() || start < 0.0 || end < start {
            return Err(MediaError::Malformed("invalid TimeRange removal bounds"));
        }
        if start == end {
            return Ok(());
        }
        let mut updated = Vec::with_capacity(self.ranges.len());
        for range in self.ranges.drain(..) {
            if range.end <= start || range.start >= end {
                updated.push(range);
            } else {
                if range.start < start {
                    updated.push(TimeRange {
                        start: range.start,
                        end: start,
                    });
                }
                if range.end > end {
                    updated.push(TimeRange {
                        start: end,
                        end: range.end,
                    });
                }
            }
        }
        self.ranges = updated;
        Ok(())
    }

    /// Returns `true` if `time_secs` falls within any buffered range.
    #[must_use]
    pub fn contains(&self, time_secs: f64) -> bool {
        if !time_secs.is_finite() {
            return false;
        }
        self.ranges
            .iter()
            .any(|r| time_secs >= r.start && time_secs <= r.end)
    }
}

/// Video frame presentation decision relative to the audio-master clock.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SyncDecision {
    /// Present the video frame immediately.
    PresentNow,
    /// Video frame is ahead of audio; wait `delay_secs` before presenting.
    Hold {
        /// Clamped wall-clock delay in seconds.
        delay_secs: f64,
    },
    /// Video frame is behind audio past the drop threshold; drop it.
    DropLate {
        /// Clamped lateness in media seconds.
        late_by_secs: f64,
    },
}

/// Audio-master A/V synchronization clock with drift clamping, pause, seek,
/// and playback rate control.
#[derive(Debug, Clone, PartialEq)]
pub struct AvSyncClock {
    audio_pts_secs: f64,
    playback_rate: f64,
    paused: bool,
    early_threshold_secs: f64,
    late_drop_threshold_secs: f64,
    max_drift_clamp_secs: f64,
}

impl Default for AvSyncClock {
    fn default() -> Self {
        Self::new()
    }
}

impl AvSyncClock {
    /// Creates a new playing audio-master clock at `0.0s` with `1.0x` rate.
    #[must_use]
    pub fn new() -> Self {
        Self {
            audio_pts_secs: 0.0,
            playback_rate: 1.0,
            paused: false,
            early_threshold_secs: 0.015,
            late_drop_threshold_secs: 0.045,
            max_drift_clamp_secs: 0.500,
        }
    }

    /// Creates a clock with custom early-hold, late-drop, and drift-clamp thresholds.
    pub fn with_thresholds(
        early_threshold_secs: f64,
        late_drop_threshold_secs: f64,
        max_drift_clamp_secs: f64,
    ) -> Result<Self, MediaError> {
        if !early_threshold_secs.is_finite()
            || !late_drop_threshold_secs.is_finite()
            || !max_drift_clamp_secs.is_finite()
            || early_threshold_secs < 0.0
            || late_drop_threshold_secs < 0.0
            || max_drift_clamp_secs <= 0.0
        {
            return Err(MediaError::Malformed("invalid A/V sync thresholds"));
        }
        Ok(Self {
            early_threshold_secs,
            late_drop_threshold_secs,
            max_drift_clamp_secs,
            ..Self::new()
        })
    }

    /// Returns the current audio-master presentation time in seconds.
    #[must_use]
    pub fn current_time(&self) -> f64 {
        self.audio_pts_secs
    }

    /// Returns the current playback rate multiplier.
    #[must_use]
    pub fn playback_rate(&self) -> f64 {
        self.playback_rate
    }

    /// Returns `true` when the clock is paused.
    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// Pauses clock progression.
    pub fn pause(&mut self) {
        self.paused = true;
    }

    /// Resumes clock progression.
    pub fn play(&mut self) {
        self.paused = false;
    }

    /// Sets the playback rate (must be finite and strictly positive).
    pub fn set_playback_rate(&mut self, rate: f64) -> Result<(), MediaError> {
        if !rate.is_finite() || rate <= 0.0 || rate > 16.0 {
            return Err(MediaError::Malformed("invalid playback rate"));
        }
        self.playback_rate = rate;
        Ok(())
    }

    /// Seeks the audio-master clock to `target_secs`.
    pub fn seek(&mut self, target_secs: f64) -> Result<(), MediaError> {
        if !target_secs.is_finite() || target_secs < 0.0 {
            return Err(MediaError::Malformed("invalid seek target"));
        }
        self.audio_pts_secs = target_secs;
        Ok(())
    }

    /// Updates the master clock directly from a played audio sample timestamp.
    pub fn update_audio_pts(&mut self, pts_secs: f64) -> Result<(), MediaError> {
        if !pts_secs.is_finite() || pts_secs < 0.0 {
            return Err(MediaError::Malformed("invalid audio PTS"));
        }
        self.audio_pts_secs = pts_secs;
        Ok(())
    }

    /// Advances the clock by `delta_wall_secs * playback_rate` when not paused.
    pub fn advance_audio(&mut self, delta_wall_secs: f64) {
        if !self.paused && delta_wall_secs.is_finite() && delta_wall_secs > 0.0 {
            self.audio_pts_secs += delta_wall_secs * self.playback_rate;
        }
    }

    /// Evaluates whether a video frame at `video_pts_secs` should be presented,
    /// held, or dropped relative to the audio-master clock.
    #[must_use]
    pub fn evaluate_video_frame(&self, video_pts_secs: f64) -> SyncDecision {
        if !video_pts_secs.is_finite() {
            return SyncDecision::DropLate {
                late_by_secs: self.max_drift_clamp_secs,
            };
        }
        let raw_drift = video_pts_secs - self.audio_pts_secs;
        let clamped_drift = raw_drift.clamp(-self.max_drift_clamp_secs, self.max_drift_clamp_secs);

        if raw_drift > self.early_threshold_secs {
            SyncDecision::Hold {
                delay_secs: clamped_drift / self.playback_rate,
            }
        } else if raw_drift < -self.late_drop_threshold_secs {
            SyncDecision::DropLate {
                late_by_secs: -clamped_drift,
            }
        } else {
            SyncDecision::PresentNow
        }
    }
}

// ============================================================================
// Reviewed Codecs & Platform Hardware Decode Routing
// ============================================================================

/// Platform hardware media decode backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PlatformDecodeBackend {
    /// Windows Media Foundation.
    MediaFoundation,
    /// macOS / iOS VideoToolbox / AudioToolbox.
    VideoToolbox,
    /// Linux VA-API.
    VaApi,
    /// Linux V4L2 stateless/stateful video decode.
    V4l2,
    /// Android MediaCodec.
    MediaCodec,
    /// No platform hardware decode backend available.
    None,
}

/// Codec execution route returned by [`probe_codec_support`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CodecSupport {
    /// Decoded by Rustic's in-tree open software implementation.
    Software,
    /// Routed to the host platform's licensed/hardware decoder backend.
    PlatformHardware(PlatformDecodeBackend),
    /// Codec cannot be decoded on the current platform configuration.
    Unsupported,
}

/// Probes whether `codec` is decoded in-tree in software or routed through a
/// platform hardware decoder backend.
///
/// Open codecs (PCM, FLAC, Opus, VP8, VP9, AV1) are supported via Rustic's
/// in-tree software path; patent-licensed codecs (H.264, HEVC, AAC) are routed
/// to the host OS platform backend and reported as [`CodecSupport::Unsupported`]
/// when `platform == PlatformDecodeBackend::None`.
#[must_use]
pub fn probe_codec_support(codec: MediaCodec, platform: PlatformDecodeBackend) -> CodecSupport {
    match codec {
        MediaCodec::Audio(AudioCodec::Pcm | AudioCodec::Flac | AudioCodec::Opus)
        | MediaCodec::Video(VideoCodec::Vp8 | VideoCodec::Vp9 | VideoCodec::Av1) => {
            CodecSupport::Software
        }
        MediaCodec::Audio(AudioCodec::Aac)
        | MediaCodec::Video(VideoCodec::H264 | VideoCodec::Hevc) => match platform {
            PlatformDecodeBackend::None => CodecSupport::Unsupported,
            backend => CodecSupport::PlatformHardware(backend),
        },
    }
}

/// Decoded interleaved floating-point PCM audio buffer normalized to `[-1.0, 1.0]`.
#[derive(Debug, Clone, PartialEq)]
pub struct DecodedAudio {
    /// Sample rate in Hz.
    pub sample_rate: u32,
    /// Number of interleaved audio channels.
    pub channels: u16,
    /// Interleaved samples normalized to `[-1.0, 1.0]`.
    pub samples: Vec<f32>,
}

/// Decoded RGBA8888 video frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedVideoFrame {
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// Presentation timestamp from the source packet.
    pub pts: i64,
    /// Packed RGBA8888 pixel data (`width * height * 4` bytes).
    pub rgba: Vec<u8>,
}

/// Platform-provided hardware/licensed video decoder interface.
pub trait PlatformVideoDecoder {
    /// Returns the host platform backend kind.
    fn backend(&self) -> PlatformDecodeBackend;
    /// Returns `true` if this backend supports decoding `codec`.
    fn supports(&self, codec: VideoCodec) -> bool;
    /// Decodes a single compressed video packet within `limits`.
    fn decode_packet(
        &mut self,
        codec: VideoCodec,
        packet: &MediaPacket,
        limits: &MediaLimits,
    ) -> Result<DecodedVideoFrame, MediaError>;
}

/// Platform-provided hardware/licensed audio decoder interface.
pub trait PlatformAudioDecoder {
    /// Returns the host platform backend kind.
    fn backend(&self) -> PlatformDecodeBackend;
    /// Returns `true` if this backend supports decoding `codec`.
    fn supports(&self, codec: AudioCodec) -> bool;
    /// Decodes a single compressed audio packet within `limits`.
    fn decode_packet(
        &mut self,
        codec: AudioCodec,
        packet: &MediaPacket,
        limits: &MediaLimits,
    ) -> Result<DecodedAudio, MediaError>;
}

/// Decodes a WAV container into interleaved `f32` PCM samples normalized to `[-1.0, 1.0]`.
pub fn decode_wav_pcm(data: &[u8], limits: &MediaLimits) -> Result<DecodedAudio, MediaError> {
    if data.len() > limits.max_container_bytes {
        return Err(MediaError::LimitExceeded("WAV exceeds max_container_bytes"));
    }
    let (fmt, pcm_data) = parse_wav_chunks(data)?;
    let bytes_per_sample = usize::from(fmt.bits_per_sample / 8);
    let total_samples = pcm_data.len() / bytes_per_sample;
    let out_bytes = total_samples
        .checked_mul(4)
        .ok_or(MediaError::LimitExceeded("WAV decoded buffer overflow"))?;
    if out_bytes > limits.max_decoded_frame_bytes {
        return Err(MediaError::LimitExceeded(
            "WAV output exceeds max_decoded_frame_bytes",
        ));
    }

    let mut samples = Vec::with_capacity(total_samples);
    if fmt.is_float {
        for chunk in pcm_data.chunks_exact(4) {
            let v = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            let normalized = if v.is_finite() {
                v.clamp(-1.0, 1.0)
            } else {
                0.0
            };
            samples.push(normalized);
        }
    } else {
        match fmt.bits_per_sample {
            8 => {
                for &b in pcm_data {
                    samples.push((f32::from(b) - 128.0) / 128.0);
                }
            }
            16 => {
                for chunk in pcm_data.chunks_exact(2) {
                    let s = i16::from_le_bytes([chunk[0], chunk[1]]);
                    samples.push((f32::from(s) / 32_768.0).clamp(-1.0, 1.0));
                }
            }
            24 => {
                for chunk in pcm_data.chunks_exact(3) {
                    let raw = (i32::from(chunk[0]))
                        | (i32::from(chunk[1]) << 8)
                        | (i32::from(chunk[2]) << 16);
                    // Sign-extend 24-bit two's complement to i32.
                    let signed = (raw << 8) >> 8;
                    samples.push((signed as f32 / 8_388_608.0).clamp(-1.0, 1.0));
                }
            }
            32 => {
                for chunk in pcm_data.chunks_exact(4) {
                    let s = i32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                    samples.push((f64::from(s) / 2_147_483_648.0).clamp(-1.0, 1.0) as f32);
                }
            }
            _ => return Err(MediaError::Unsupported("unsupported WAV PCM bit depth")),
        }
    }

    Ok(DecodedAudio {
        sample_rate: fmt.sample_rate,
        channels: fmt.channels,
        samples,
    })
}

/// MSB-first bit reader for FLAC subframe decoding.
struct BitReader<'a> {
    data: &'a [u8],
    bit_pos: usize,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, bit_pos: 0 }
    }

    fn read_bits(&mut self, count: u8) -> Result<u64, MediaError> {
        let n = usize::from(count);
        if n > 64 {
            return Err(MediaError::Malformed("bit read exceeds 64 bits"));
        }
        let total_bits = self.data.len().saturating_mul(8);
        if self
            .bit_pos
            .checked_add(n)
            .is_none_or(|end| end > total_bits)
        {
            return Err(MediaError::Truncated);
        }
        let mut out = 0u64;
        for _ in 0..n {
            let byte = self.data[self.bit_pos / 8];
            let shift = 7 - (self.bit_pos % 8);
            out = (out << 1) | u64::from((byte >> shift) & 1);
            self.bit_pos += 1;
        }
        Ok(out)
    }

    fn read_signed_bits(&mut self, count: u8) -> Result<i64, MediaError> {
        if count == 0 || count > 64 {
            return Err(MediaError::Malformed("invalid signed bit width"));
        }
        let raw = self.read_bits(count)?;
        let shift = 64 - u32::from(count);
        Ok(((raw << shift) as i64) >> shift)
    }
}

/// Decodes a FLAC frame containing CONSTANT or VERBATIM subframes into
/// interleaved `f32` audio samples normalized to `[-1.0, 1.0]`.
pub fn decode_flac_subframe(
    frame_data: &[u8],
    stream_info: &FlacStreamInfo,
    limits: &MediaLimits,
) -> Result<DecodedAudio, MediaError> {
    if frame_data.len() < 6 {
        return Err(MediaError::Truncated);
    }
    if frame_data[0] != 0xFF || (frame_data[1] & 0xFE) != 0xF8 {
        return Err(MediaError::Malformed("invalid FLAC frame sync code"));
    }

    let bs_code = frame_data[2] >> 4;
    let sr_code = frame_data[2] & 0x0F;
    let ch_assign = frame_data[3] >> 4;
    let ss_code = (frame_data[3] >> 1) & 0x07;

    let channels: u8 = match ch_assign {
        0..=7 => ch_assign + 1,
        8..=10 => 2,
        _ => return Err(MediaError::Malformed("reserved FLAC channel assignment")),
    };

    let bps: u8 = match ss_code {
        0 => stream_info.bits_per_sample,
        1 => 8,
        2 => 12,
        4 => 16,
        5 => 20,
        6 => 24,
        _ => return Err(MediaError::Malformed("reserved FLAC sample size code")),
    };

    // Advance past UTF-8 coded frame/sample number starting at byte 4.
    let mut pos = 4usize;
    let first = *frame_data.get(pos).ok_or(MediaError::Truncated)?;
    let utf8_len = if first < 0x80 {
        1
    } else if first < 0xE0 {
        2
    } else if first < 0xF0 {
        3
    } else if first < 0xF8 {
        4
    } else if first < 0xFC {
        5
    } else if first < 0xFE {
        6
    } else if first == 0xFE {
        7
    } else {
        return Err(MediaError::Malformed("invalid FLAC UTF-8 frame number"));
    };
    pos = pos.checked_add(utf8_len).ok_or(MediaError::Truncated)?;
    if pos > frame_data.len() {
        return Err(MediaError::Truncated);
    }

    let block_size: usize = match bs_code {
        1 => 192,
        2..=5 => 576usize << (bs_code - 2),
        6 => {
            let b = *frame_data.get(pos).ok_or(MediaError::Truncated)?;
            pos += 1;
            usize::from(b) + 1
        }
        7 => {
            let end = pos.checked_add(2).ok_or(MediaError::Truncated)?;
            if end > frame_data.len() {
                return Err(MediaError::Truncated);
            }
            let v = u16::from_be_bytes([frame_data[pos], frame_data[pos + 1]]);
            pos = end;
            usize::from(v) + 1
        }
        8..=15 => 256usize << (bs_code - 8),
        _ => return Err(MediaError::Malformed("reserved FLAC block size code")),
    };

    let sample_rate: u32 = match sr_code {
        0 => stream_info.sample_rate,
        1 => 88_200,
        2 => 176_400,
        3 => 192_000,
        4 => 8_000,
        5 => 16_000,
        6 => 22_050,
        7 => 24_000,
        8 => 32_000,
        9 => 44_100,
        10 => 48_000,
        11 => 96_000,
        12 => {
            let b = *frame_data.get(pos).ok_or(MediaError::Truncated)?;
            pos += 1;
            u32::from(b) * 1_000
        }
        13 => {
            let end = pos.checked_add(2).ok_or(MediaError::Truncated)?;
            if end > frame_data.len() {
                return Err(MediaError::Truncated);
            }
            let v = u16::from_be_bytes([frame_data[pos], frame_data[pos + 1]]);
            pos = end;
            u32::from(v)
        }
        14 => {
            let end = pos.checked_add(2).ok_or(MediaError::Truncated)?;
            if end > frame_data.len() {
                return Err(MediaError::Truncated);
            }
            let v = u16::from_be_bytes([frame_data[pos], frame_data[pos + 1]]);
            pos = end;
            u32::from(v) * 10
        }
        _ => return Err(MediaError::Malformed("invalid FLAC sample rate code")),
    };

    // Skip 8-bit frame header CRC.
    if pos >= frame_data.len() {
        return Err(MediaError::Truncated);
    }
    pos += 1;

    let total_samples = block_size
        .checked_mul(usize::from(channels))
        .ok_or(MediaError::LimitExceeded("FLAC sample count overflow"))?;
    let out_bytes = total_samples
        .checked_mul(4)
        .ok_or(MediaError::LimitExceeded("FLAC output byte overflow"))?;
    if out_bytes > limits.max_decoded_frame_bytes {
        return Err(MediaError::LimitExceeded(
            "FLAC output exceeds max_decoded_frame_bytes",
        ));
    }

    let mut br = BitReader::new(&frame_data[pos..]);
    let mut channel_samples: Vec<Vec<i64>> = Vec::with_capacity(usize::from(channels));

    for ch in 0..channels {
        let mut sub_bps = bps;
        if (ch_assign == 8 && ch == 1)
            || (ch_assign == 9 && ch == 0)
            || (ch_assign == 10 && ch == 1)
        {
            sub_bps = sub_bps
                .checked_add(1)
                .ok_or(MediaError::Malformed("FLAC subframe bps overflow"))?;
        }

        let zero_pad = br.read_bits(1)?;
        if zero_pad != 0 {
            return Err(MediaError::Malformed(
                "FLAC subframe header pad bit must be 0",
            ));
        }
        let sub_type = br.read_bits(6)?;
        let has_wasted = br.read_bits(1)?;
        let mut wasted_bits = 0u8;
        if has_wasted == 1 {
            loop {
                wasted_bits = wasted_bits
                    .checked_add(1)
                    .ok_or(MediaError::Malformed("FLAC wasted bits overflow"))?;
                if wasted_bits >= sub_bps {
                    return Err(MediaError::Malformed(
                        "FLAC wasted bits exceed sample width",
                    ));
                }
                if br.read_bits(1)? == 1 {
                    break;
                }
            }
        }
        let eff_bps = sub_bps - wasted_bits;
        let mut decoded = Vec::with_capacity(block_size);
        match sub_type {
            0 => {
                // CONSTANT
                let sample = br.read_signed_bits(eff_bps)? << wasted_bits;
                decoded.resize(block_size, sample);
            }
            1 => {
                // VERBATIM
                for _ in 0..block_size {
                    let sample = br.read_signed_bits(eff_bps)? << wasted_bits;
                    decoded.push(sample);
                }
            }
            _ => {
                return Err(MediaError::Unsupported(
                    "only CONSTANT and VERBATIM FLAC subframes are supported",
                ));
            }
        }
        channel_samples.push(decoded);
    }

    // Apply stereo decorrelation for side-channel assignments.
    if channels == 2 {
        let (first, rest) = channel_samples.split_at_mut(1);
        let ch0 = &mut first[0];
        let ch1 = &mut rest[0];
        match ch_assign {
            8 => {
                // Left-Side: right = left - side
                for (&left, side) in ch0.iter().zip(ch1.iter_mut()) {
                    *side = left.wrapping_sub(*side);
                }
            }
            9 => {
                // Side-Right: left = side + right
                for (side, &right) in ch0.iter_mut().zip(ch1.iter()) {
                    *side = side.wrapping_add(right);
                }
            }
            10 => {
                // Mid-Side
                for (m, s) in ch0.iter_mut().zip(ch1.iter_mut()) {
                    let mut mid = *m << 1;
                    let side = *s;
                    mid += side & 1;
                    *m = (mid + side) >> 1;
                    *s = (mid - side) >> 1;
                }
            }
            _ => {}
        }
    }

    let scale = (1u64 << (bps - 1)) as f64;
    let mut samples = Vec::with_capacity(total_samples);
    for i in 0..block_size {
        for ch in &channel_samples {
            let norm = (ch[i] as f64 / scale).clamp(-1.0, 1.0) as f32;
            samples.push(norm);
        }
    }

    Ok(DecodedAudio {
        sample_rate,
        channels: u16::from(channels),
        samples,
    })
}

/// Decodes the first VP8 keyframe from an IVF container by delegating to
/// the internal `vp8` keyframe decoder.
pub fn decode_ivf_vp8_keyframe(
    ivf_data: &[u8],
    limits: &MediaLimits,
) -> Result<DecodedVideoFrame, MediaError> {
    let demuxed = demux_container(ivf_data, limits)?;
    if demuxed.format != ContainerFormat::Ivf {
        return Err(MediaError::Malformed("expected IVF container"));
    }
    let is_vp8 = demuxed
        .tracks
        .first()
        .is_some_and(|t| t.codec == MediaCodec::Video(VideoCodec::Vp8));
    if !is_vp8 {
        return Err(MediaError::Unsupported("IVF track is not VP8"));
    }
    let keyframe = demuxed
        .packets
        .iter()
        .find(|p| p.keyframe)
        .ok_or(MediaError::Malformed("IVF container has no VP8 keyframe"))?;

    let token = CancellationToken::default();
    let yuv = crate::vp8::decode(&keyframe.data, limits.max_decoded_frame_bytes, &token).map_err(
        |err| match err {
            ImageError::Truncated => MediaError::Truncated,
            ImageError::Limit => {
                MediaError::LimitExceeded("VP8 frame exceeds max_decoded_frame_bytes")
            }
            ImageError::Cancelled => MediaError::Cancelled,
            _ => MediaError::DecodeFailed("VP8 keyframe decode failed"),
        },
    )?;

    let rgba_bytes = yuv
        .width
        .checked_mul(yuv.height)
        .and_then(|px| px.checked_mul(4))
        .ok_or(MediaError::LimitExceeded("VP8 RGBA size overflow"))?;
    if rgba_bytes > limits.max_decoded_frame_bytes {
        return Err(MediaError::LimitExceeded(
            "VP8 RGBA output exceeds max_decoded_frame_bytes",
        ));
    }

    let rgba = yuv.to_rgba();
    let width =
        u32::try_from(yuv.width).map_err(|_| MediaError::LimitExceeded("VP8 width exceeds u32"))?;
    let height = u32::try_from(yuv.height)
        .map_err(|_| MediaError::LimitExceeded("VP8 height exceeds u32"))?;

    Ok(DecodedVideoFrame {
        width,
        height,
        pts: keyframe.pts,
        rgba,
    })
}

// ============================================================================
// Media Source Extensions (MSE)
// ============================================================================

/// Lifecycle state of an MSE `MediaSource` / [`SourceBuffer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MediaSourceState {
    /// Source is closed and not accepting appends.
    Closed,
    /// Source is open and accepting appends/removals.
    Open,
    /// End of stream has been signalled.
    Ended,
}

#[derive(Debug, Clone)]
struct BufferedSegment {
    start: f64,
    end: f64,
    byte_len: usize,
}

/// Bounded Media Source Extensions `SourceBuffer` with atomic quota enforcement.
#[derive(Debug, Clone)]
pub struct SourceBuffer {
    mime_type: String,
    quota_bytes: usize,
    used_bytes: usize,
    timestamp_offset: f64,
    next_implicit_start: f64,
    buffered: TimeRanges,
    segments: Vec<BufferedSegment>,
    state: MediaSourceState,
}

impl SourceBuffer {
    /// Creates an open `SourceBuffer` bounded by `limits.max_source_buffer_bytes`.
    #[must_use]
    pub fn new(mime_type: impl Into<String>, limits: &MediaLimits) -> Self {
        Self {
            mime_type: mime_type.into(),
            quota_bytes: limits.max_source_buffer_bytes,
            used_bytes: 0,
            timestamp_offset: 0.0,
            next_implicit_start: 0.0,
            buffered: TimeRanges::new(),
            segments: Vec::new(),
            state: MediaSourceState::Open,
        }
    }

    /// Returns the MIME type string configured for this buffer.
    #[must_use]
    pub fn mime_type(&self) -> &str {
        &self.mime_type
    }

    /// Returns the current [`MediaSourceState`].
    #[must_use]
    pub fn state(&self) -> MediaSourceState {
        self.state
    }

    /// Transitions the buffer state to [`MediaSourceState::Open`].
    pub fn open(&mut self) {
        self.state = MediaSourceState::Open;
    }

    /// Transitions the buffer state to [`MediaSourceState::Ended`].
    pub fn end_of_stream(&mut self) {
        self.state = MediaSourceState::Ended;
    }

    /// Transitions the buffer state to [`MediaSourceState::Closed`].
    pub fn close(&mut self) {
        self.state = MediaSourceState::Closed;
    }

    /// Returns the number of bytes currently charged to the buffer quota.
    #[must_use]
    pub fn used_bytes(&self) -> usize {
        self.used_bytes
    }

    /// Returns the maximum byte quota of this buffer.
    #[must_use]
    pub fn quota_bytes(&self) -> usize {
        self.quota_bytes
    }

    /// Returns the current timestamp offset in seconds.
    #[must_use]
    pub fn timestamp_offset(&self) -> f64 {
        self.timestamp_offset
    }

    /// Sets the timestamp offset (in seconds) applied to subsequent appends.
    pub fn set_timestamp_offset(&mut self, offset_secs: f64) -> Result<(), MediaError> {
        if !offset_secs.is_finite() || offset_secs < 0.0 {
            return Err(MediaError::Malformed(
                "timestamp_offset must be finite and >= 0",
            ));
        }
        self.timestamp_offset = offset_secs;
        Ok(())
    }

    /// Returns the normalized buffered [`TimeRanges`].
    #[must_use]
    pub fn buffered(&self) -> &TimeRanges {
        &self.buffered
    }

    /// Appends a media segment with explicit `[start_secs, end_secs]` timing
    /// (shifted by `timestamp_offset`).
    ///
    /// Fails atomically with [`MediaError::QuotaExceeded`] without modifying
    /// buffered ranges or `used_bytes` if the quota would be exceeded.
    pub fn append_segment(
        &mut self,
        data: &[u8],
        start_secs: f64,
        end_secs: f64,
    ) -> Result<(), MediaError> {
        if self.state != MediaSourceState::Open {
            return Err(MediaError::InvalidState("SourceBuffer is not Open"));
        }
        if !start_secs.is_finite()
            || !end_secs.is_finite()
            || start_secs < 0.0
            || end_secs < start_secs
        {
            return Err(MediaError::Malformed("invalid segment time bounds"));
        }
        let new_used = self
            .used_bytes
            .checked_add(data.len())
            .filter(|&total| total <= self.quota_bytes)
            .ok_or(MediaError::QuotaExceeded {
                current_bytes: self.used_bytes,
                requested_bytes: data.len(),
                quota_bytes: self.quota_bytes,
            })?;

        let shifted_start = start_secs + self.timestamp_offset;
        let shifted_end = end_secs + self.timestamp_offset;
        self.buffered.add(shifted_start, shifted_end)?;
        self.used_bytes = new_used;
        self.next_implicit_start = shifted_end;
        self.segments.push(BufferedSegment {
            start: shifted_start,
            end: shifted_end,
            byte_len: data.len(),
        });
        Ok(())
    }

    /// Appends raw container or media segment bytes.
    ///
    /// If `data` is a recognizable container with a known duration, that
    /// duration is used; otherwise a default 1.0-second segment window is
    /// appended starting at the current timeline cursor. Fails atomically on
    /// [`MediaError::QuotaExceeded`].
    pub fn append_buffer(&mut self, data: &[u8]) -> Result<(), MediaError> {
        if self.state != MediaSourceState::Open {
            return Err(MediaError::InvalidState("SourceBuffer is not Open"));
        }
        let duration = if let Ok(demuxed) = demux_container(
            data,
            &MediaLimits {
                max_container_bytes: self.quota_bytes,
                ..MediaLimits::default()
            },
        ) {
            demuxed
                .duration_secs
                .filter(|d| d.is_finite() && *d > 0.0)
                .unwrap_or(1.0)
        } else {
            1.0
        };
        let start = self.next_implicit_start;
        let end = start + duration;
        self.append_segment(data, start, end)
    }

    /// Removes buffered media in `[start_secs, end_secs]`, reclaiming bytes for
    /// segments wholly contained within the removed interval.
    pub fn remove(&mut self, start_secs: f64, end_secs: f64) -> Result<(), MediaError> {
        if self.state != MediaSourceState::Open {
            return Err(MediaError::InvalidState("SourceBuffer is not Open"));
        }
        self.buffered.remove(start_secs, end_secs)?;
        let mut reclaimed = 0usize;
        self.segments.retain(|seg| {
            if seg.start >= start_secs && seg.end <= end_secs {
                reclaimed = reclaimed.saturating_add(seg.byte_len);
                false
            } else {
                true
            }
        });
        self.used_bytes = self.used_bytes.saturating_sub(reclaimed);
        Ok(())
    }

    /// Aborts any pending append state and resets the implicit timeline cursor
    /// to the end of the last buffered range (or `0.0`).
    pub fn abort(&mut self) {
        self.next_implicit_start = self.buffered.ranges().last().map_or(0.0, |last| last.end);
    }
}

/// A single adaptive-bitrate (ABR) representation tier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamRepresentation {
    /// Representation identifier (e.g. `"1080p"`, `"480p"`).
    pub id: String,
    /// Required bitrate in bits per second.
    pub bitrate_bps: u64,
    /// Video width in pixels.
    pub width: u32,
    /// Video height in pixels.
    pub height: u32,
}

/// Adaptive bitrate stream selector choosing the highest sustainable
/// [`StreamRepresentation`] for a measured bandwidth estimate.
#[derive(Debug, Clone)]
pub struct AdaptiveStreamSelector {
    representations: Vec<StreamRepresentation>,
    safety_factor: f64,
}

impl AdaptiveStreamSelector {
    /// Creates a selector from a non-empty list of representations.
    pub fn new(mut representations: Vec<StreamRepresentation>) -> Result<Self, MediaError> {
        if representations.is_empty() {
            return Err(MediaError::Malformed(
                "ABR representations must not be empty",
            ));
        }
        representations.sort_by_key(|r| r.bitrate_bps);
        Ok(Self {
            representations,
            safety_factor: 0.85,
        })
    }

    /// Configures the bandwidth safety margin in `(0.0, 1.0]`.
    pub fn with_safety_factor(mut self, factor: f64) -> Result<Self, MediaError> {
        if !factor.is_finite() || factor <= 0.0 || factor > 1.0 {
            return Err(MediaError::Malformed(
                "ABR safety_factor must be in (0.0, 1.0]",
            ));
        }
        self.safety_factor = factor;
        Ok(self)
    }

    /// Selects the highest-bitrate representation that fits within
    /// `estimated_bandwidth_bps * safety_factor`, falling back to the lowest
    /// representation when bandwidth is below all tiers.
    #[must_use]
    pub fn select(&self, estimated_bandwidth_bps: u64) -> &StreamRepresentation {
        let effective_bps = (estimated_bandwidth_bps as f64 * self.safety_factor) as u64;
        self.representations
            .iter()
            .rfind(|rep| rep.bitrate_bps <= effective_bps)
            .unwrap_or(&self.representations[0])
    }
}

// ============================================================================
// Encrypted Media Extensions (EME): Clear Key & AES-128-CTR (CENC)
// ============================================================================

/// Policy decision for an EME `requestMediaKeySystemAccess` key system string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeySystemDecision {
    /// Key system is supported directly by Rustic (W3C Clear Key).
    Supported,
    /// Key system requires a proprietary vendor CDM and is explicitly gated.
    VendorGated {
        /// Requested key system identifier.
        key_system: String,
        /// Human-readable rationale.
        reason: &'static str,
        /// ADR documenting the policy decision.
        adr: &'static str,
    },
    /// Key system is unknown or unsupported.
    Unsupported,
}

/// Evaluates whether an EME key system is supported, vendor-gated, or unsupported.
#[must_use]
pub fn evaluate_key_system(key_system: &str) -> KeySystemDecision {
    match key_system {
        "org.w3.clearkey" => KeySystemDecision::Supported,
        "com.widevine.alpha" => KeySystemDecision::VendorGated {
            key_system: key_system.to_owned(),
            reason: "Widevine CDM requires proprietary vendor licensing and binary integration",
            adr: EME_ADR_PATH,
        },
        "com.microsoft.playready" => KeySystemDecision::VendorGated {
            key_system: key_system.to_owned(),
            reason: "PlayReady CDM requires proprietary vendor licensing and OS integration",
            adr: EME_ADR_PATH,
        },
        s if s == "com.apple.fps" || s.starts_with("com.apple.fps.") => {
            KeySystemDecision::VendorGated {
                key_system: key_system.to_owned(),
                reason: "FairPlay Streaming CDM requires Apple proprietary vendor integration",
                adr: EME_ADR_PATH,
            }
        }
        _ => KeySystemDecision::Unsupported,
    }
}

/// CENC (`cenc`) subsample encryption map entry (clear prefix + encrypted suffix).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CencSubsample {
    /// Leading unencrypted byte count.
    pub clear_bytes: usize,
    /// Trailing AES-128-CTR encrypted byte count.
    pub encrypted_bytes: usize,
}

/// W3C Clear Key session storing 128-bit keys indexed by 16-byte key ID (KID).
#[derive(Debug, Clone, Default)]
pub struct ClearKeySession {
    keys: BTreeMap<[u8; 16], [u8; 16]>,
}

impl ClearKeySession {
    /// Creates an empty Clear Key session.
    #[must_use]
    pub fn new() -> Self {
        Self {
            keys: BTreeMap::new(),
        }
    }

    /// Inserts a 16-byte key for `kid`, enforcing the session key count bound.
    pub fn add_key(&mut self, kid: [u8; 16], key: [u8; 16]) -> Result<(), MediaError> {
        if !self.keys.contains_key(&kid) && self.keys.len() >= MAX_CLEARKEY_KEYS {
            return Err(MediaError::LimitExceeded(
                "ClearKeySession key limit exceeded",
            ));
        }
        self.keys.insert(kid, key);
        Ok(())
    }

    /// Looks up the 16-byte AES-128 key for `kid`.
    #[must_use]
    pub fn get_key(&self, kid: &[u8; 16]) -> Option<&[u8; 16]> {
        self.keys.get(kid)
    }

    /// Parses a W3C Clear Key JWK Set JSON payload (`{"keys":[{"kty":"oct","kid":"...","k":"..."}]}`)
    /// and atomically loads all keys into the session.
    ///
    /// Returns the number of keys loaded. On any syntax, base64url, or limit
    /// error, the session remains unchanged.
    pub fn update_jwk_set(&mut self, jwk_json: &[u8]) -> Result<usize, MediaError> {
        let text = std::str::from_utf8(jwk_json)
            .map_err(|_| MediaError::Malformed("Clear Key JWK set is not valid UTF-8"))?;
        let parsed = parse_clearkey_jwk_set(text)?;
        let new_count = parsed
            .iter()
            .filter(|(kid, _)| !self.keys.contains_key(kid))
            .count();
        if self.keys.len().saturating_add(new_count) > MAX_CLEARKEY_KEYS {
            return Err(MediaError::LimitExceeded(
                "ClearKeySession key limit exceeded",
            ));
        }
        let loaded = parsed.len();
        for (kid, key) in parsed {
            self.keys.insert(kid, key);
        }
        Ok(loaded)
    }

    /// Decrypts a CENC (`cenc`) AES-128-CTR encrypted media sample using the
    /// key identified by `kid`.
    ///
    /// `iv` must be either 8 bytes (zero-extended to 16 bytes with a 64-bit
    /// block counter per ISO/IEC 23001-7) or 16 bytes. When `subsamples` is
    /// `Some`, clear bytes are copied verbatim and encrypted bytes share a
    /// continuous AES-128-CTR keystream across subsamples.
    pub fn decrypt_cenc_sample(
        &self,
        kid: &[u8; 16],
        iv: &[u8],
        data: &[u8],
        subsamples: Option<&[CencSubsample]>,
        limits: &MediaLimits,
    ) -> Result<Vec<u8>, MediaError> {
        if data.len() > limits.max_decoded_frame_bytes {
            return Err(MediaError::LimitExceeded(
                "encrypted sample exceeds max_decoded_frame_bytes",
            ));
        }
        let key = self.keys.get(kid).ok_or(MediaError::UnknownKeyId(*kid))?;
        let mut counter = [0u8; 16];
        match iv.len() {
            8 => counter[0..8].copy_from_slice(iv),
            16 => counter.copy_from_slice(iv),
            _ => return Err(MediaError::Malformed("CENC IV must be 8 or 16 bytes")),
        }

        let mut output = data.to_vec();
        match subsamples {
            None => {
                aes128_ctr_apply(key, &counter, &mut output);
            }
            Some(subs) => {
                let mut total = 0usize;
                for sub in subs {
                    total = total
                        .checked_add(sub.clear_bytes)
                        .and_then(|v| v.checked_add(sub.encrypted_bytes))
                        .ok_or(MediaError::Malformed("CENC subsample length overflow"))?;
                }
                if total != output.len() {
                    return Err(MediaError::Malformed(
                        "CENC subsample lengths do not match sample size",
                    ));
                }

                let mut ctr = Aes128CtrStream::new(key, &counter);
                let mut offset = 0usize;
                for sub in subs {
                    offset += sub.clear_bytes;
                    let enc_end = offset + sub.encrypted_bytes;
                    ctr.apply(&mut output[offset..enc_end]);
                    offset = enc_end;
                }
            }
        }
        Ok(output)
    }
}

type ClearKeyEntry = ([u8; 16], [u8; 16]);

/// Minimal, strict, bounded parser for W3C Clear Key JWK Set JSON.
fn parse_clearkey_jwk_set(input: &str) -> Result<Vec<ClearKeyEntry>, MediaError> {
    let bytes = input.as_bytes();
    let mut pos = 0usize;

    skip_ws(bytes, &mut pos);
    expect_byte(bytes, &mut pos, b'{')?;
    let mut result: Option<Vec<ClearKeyEntry>> = None;

    loop {
        skip_ws(bytes, &mut pos);
        if peek_byte(bytes, pos) == Some(b'}') {
            pos += 1;
            break;
        }
        let key_name = read_json_string(bytes, &mut pos)?;
        skip_ws(bytes, &mut pos);
        expect_byte(bytes, &mut pos, b':')?;
        skip_ws(bytes, &mut pos);

        if key_name == "keys" {
            expect_byte(bytes, &mut pos, b'[')?;
            let mut entries = Vec::new();
            loop {
                skip_ws(bytes, &mut pos);
                if peek_byte(bytes, pos) == Some(b']') {
                    pos += 1;
                    break;
                }
                if entries.len() >= MAX_CLEARKEY_KEYS {
                    return Err(MediaError::LimitExceeded("JWK set exceeds key limit"));
                }
                entries.push(parse_jwk_entry(bytes, &mut pos)?);
                skip_ws(bytes, &mut pos);
                match peek_byte(bytes, pos) {
                    Some(b',') => pos += 1,
                    Some(b']') => {
                        pos += 1;
                        break;
                    }
                    _ => {
                        return Err(MediaError::Malformed(
                            "expected ',' or ']' in JWK keys array",
                        ));
                    }
                }
            }
            result = Some(entries);
        } else {
            // Skip unknown string value at top level (e.g., "type": "temporary").
            let _ = read_json_string(bytes, &mut pos)?;
        }

        skip_ws(bytes, &mut pos);
        match peek_byte(bytes, pos) {
            Some(b',') => pos += 1,
            Some(b'}') => {
                pos += 1;
                break;
            }
            _ => {
                return Err(MediaError::Malformed(
                    "expected ',' or '}' in JWK set object",
                ));
            }
        }
    }

    skip_ws(bytes, &mut pos);
    if pos != bytes.len() {
        return Err(MediaError::Malformed("trailing bytes after JWK set"));
    }
    result.ok_or(MediaError::Malformed("JWK set missing 'keys' array"))
}

fn parse_jwk_entry(bytes: &[u8], pos: &mut usize) -> Result<([u8; 16], [u8; 16]), MediaError> {
    expect_byte(bytes, pos, b'{')?;
    let mut kty: Option<String> = None;
    let mut kid_b64: Option<String> = None;
    let mut k_b64: Option<String> = None;

    loop {
        skip_ws(bytes, pos);
        if peek_byte(bytes, *pos) == Some(b'}') {
            *pos += 1;
            break;
        }
        let field = read_json_string(bytes, pos)?;
        skip_ws(bytes, pos);
        expect_byte(bytes, pos, b':')?;
        skip_ws(bytes, pos);
        let val = read_json_string(bytes, pos)?;
        match field.as_str() {
            "kty" => kty = Some(val),
            "kid" => kid_b64 = Some(val),
            "k" => k_b64 = Some(val),
            _ => {}
        }
        skip_ws(bytes, pos);
        match peek_byte(bytes, *pos) {
            Some(b',') => *pos += 1,
            Some(b'}') => {
                *pos += 1;
                break;
            }
            _ => return Err(MediaError::Malformed("expected ',' or '}' in JWK entry")),
        }
    }

    if kty.as_deref() != Some("oct") {
        return Err(MediaError::Malformed("Clear Key JWK kty must be 'oct'"));
    }
    let kid_bytes = decode_base64url(
        kid_b64
            .as_deref()
            .ok_or(MediaError::Malformed("Clear Key JWK missing 'kid'"))?,
    )?;
    let key_bytes = decode_base64url(
        k_b64
            .as_deref()
            .ok_or(MediaError::Malformed("Clear Key JWK missing 'k'"))?,
    )?;
    let kid: [u8; 16] = kid_bytes
        .try_into()
        .map_err(|_| MediaError::Malformed("Clear Key 'kid' must decode to 16 bytes"))?;
    let key: [u8; 16] = key_bytes
        .try_into()
        .map_err(|_| MediaError::Malformed("Clear Key 'k' must decode to 16 bytes"))?;
    Ok((kid, key))
}

fn skip_ws(bytes: &[u8], pos: &mut usize) {
    while let Some(&b) = bytes.get(*pos) {
        if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
            *pos += 1;
        } else {
            break;
        }
    }
}

fn peek_byte(bytes: &[u8], pos: usize) -> Option<u8> {
    bytes.get(pos).copied()
}

fn expect_byte(bytes: &[u8], pos: &mut usize, expected: u8) -> Result<(), MediaError> {
    match bytes.get(*pos) {
        Some(&b) if b == expected => {
            *pos += 1;
            Ok(())
        }
        Some(_) => Err(MediaError::Malformed("unexpected JSON token")),
        None => Err(MediaError::Truncated),
    }
}

fn read_json_string(bytes: &[u8], pos: &mut usize) -> Result<String, MediaError> {
    expect_byte(bytes, pos, b'"')?;
    let mut out = String::new();
    while let Some(&b) = bytes.get(*pos) {
        *pos += 1;
        if b == b'"' {
            return Ok(out);
        }
        if b == b'\\' {
            let esc = *bytes.get(*pos).ok_or(MediaError::Truncated)?;
            *pos += 1;
            match esc {
                b'"' => out.push('"'),
                b'\\' => out.push('\\'),
                b'/' => out.push('/'),
                _ => return Err(MediaError::Malformed("unsupported JSON string escape")),
            }
        } else if b < 0x20 {
            return Err(MediaError::Malformed(
                "unescaped control character in JSON string",
            ));
        } else {
            out.push(char::from(b));
        }
    }
    Err(MediaError::Truncated)
}

fn decode_base64url(input: &str) -> Result<Vec<u8>, MediaError> {
    let trimmed = input.trim_end_matches('=');
    let mut out = Vec::with_capacity((trimmed.len() * 3) / 4);
    let mut buf = 0u32;
    let mut bits = 0u32;

    for b in trimmed.bytes() {
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => return Err(MediaError::Malformed("invalid base64url character")),
        };
        buf = (buf << 6) | u32::from(val);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    if bits >= 6 || (bits > 0 && (buf & ((1u32 << bits) - 1)) != 0) {
        return Err(MediaError::Malformed("invalid base64url trailing bits"));
    }
    Ok(out)
}

// ============================================================================
// FIPS 197 AES-128 Block Cipher & AES-128-CTR Stream (Safe Rust)
// ============================================================================

const AES_SBOX: [u8; 256] = [
    0x63, 0x7c, 0x77, 0x7b, 0xf2, 0x6b, 0x6f, 0xc5, 0x30, 0x01, 0x67, 0x2b, 0xfe, 0xd7, 0xab, 0x76,
    0xca, 0x82, 0xc9, 0x7d, 0xfa, 0x59, 0x47, 0xf0, 0xad, 0xd4, 0xa2, 0xaf, 0x9c, 0xa4, 0x72, 0xc0,
    0xb7, 0xfd, 0x93, 0x26, 0x36, 0x3f, 0xf7, 0xcc, 0x34, 0xa5, 0xe5, 0xf1, 0x71, 0xd8, 0x31, 0x15,
    0x04, 0xc7, 0x23, 0xc3, 0x18, 0x96, 0x05, 0x9a, 0x07, 0x12, 0x80, 0xe2, 0xeb, 0x27, 0xb2, 0x75,
    0x09, 0x83, 0x2c, 0x1a, 0x1b, 0x6e, 0x5a, 0xa0, 0x52, 0x3b, 0xd6, 0xb3, 0x29, 0xe3, 0x2f, 0x84,
    0x53, 0xd1, 0x00, 0xed, 0x20, 0xfc, 0xb1, 0x5b, 0x6a, 0xcb, 0xbe, 0x39, 0x4a, 0x4c, 0x58, 0xcf,
    0xd0, 0xef, 0xaa, 0xfb, 0x43, 0x4d, 0x33, 0x85, 0x45, 0xf9, 0x02, 0x7f, 0x50, 0x3c, 0x9f, 0xa8,
    0x51, 0xa3, 0x40, 0x8f, 0x92, 0x9d, 0x38, 0xf5, 0xbc, 0xb6, 0xda, 0x21, 0x10, 0xff, 0xf3, 0xd2,
    0xcd, 0x0c, 0x13, 0xec, 0x5f, 0x97, 0x44, 0x17, 0xc4, 0xa7, 0x7e, 0x3d, 0x64, 0x5d, 0x19, 0x73,
    0x60, 0x81, 0x4f, 0xdc, 0x22, 0x2a, 0x90, 0x88, 0x46, 0xee, 0xb8, 0x14, 0xde, 0x5e, 0x0b, 0xdb,
    0xe0, 0x32, 0x3a, 0x0a, 0x49, 0x06, 0x24, 0x5c, 0xc2, 0xd3, 0xac, 0x62, 0x91, 0x95, 0xe4, 0x79,
    0xe7, 0xc8, 0x37, 0x6d, 0x8d, 0xd5, 0x4e, 0xa9, 0x6c, 0x56, 0xf4, 0xea, 0x65, 0x7a, 0xae, 0x08,
    0xba, 0x78, 0x25, 0x2e, 0x1c, 0xa6, 0xb4, 0xc6, 0xe8, 0xdd, 0x74, 0x1f, 0x4b, 0xbd, 0x8b, 0x8a,
    0x70, 0x3e, 0xb5, 0x66, 0x48, 0x03, 0xf6, 0x0e, 0x61, 0x35, 0x57, 0xb9, 0x86, 0xc1, 0x1d, 0x9e,
    0xe1, 0xf8, 0x98, 0x11, 0x69, 0xd9, 0x8e, 0x94, 0x9b, 0x1e, 0x87, 0xe9, 0xce, 0x55, 0x28, 0xdf,
    0x8c, 0xa1, 0x89, 0x0d, 0xbf, 0xe6, 0x42, 0x68, 0x41, 0x99, 0x2d, 0x0f, 0xb0, 0x54, 0xbb, 0x16,
];

const AES_RCON: [u8; 10] = [0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80, 0x1b, 0x36];

fn xtime(x: u8) -> u8 {
    (x << 1) ^ (((x >> 7) & 1) * 0x1b)
}

fn aes128_expand_key(key: &[u8; 16]) -> [[u8; 16]; 11] {
    let mut round_keys = [[0u8; 16]; 11];
    round_keys[0] = *key;
    for r in 1..=10 {
        let prev = round_keys[r - 1];
        let mut cur = [0u8; 16];
        // RotWord + SubWord + Rcon on last word of previous round key.
        let t0 = AES_SBOX[usize::from(prev[13])] ^ AES_RCON[r - 1];
        let t1 = AES_SBOX[usize::from(prev[14])];
        let t2 = AES_SBOX[usize::from(prev[15])];
        let t3 = AES_SBOX[usize::from(prev[12])];

        cur[0] = prev[0] ^ t0;
        cur[1] = prev[1] ^ t1;
        cur[2] = prev[2] ^ t2;
        cur[3] = prev[3] ^ t3;

        for i in 4..16 {
            cur[i] = prev[i] ^ cur[i - 4];
        }
        round_keys[r] = cur;
    }
    round_keys
}

fn aes128_encrypt_with_schedule(round_keys: &[[u8; 16]; 11], block: &[u8; 16]) -> [u8; 16] {
    let mut s = *block;
    for i in 0..16 {
        s[i] ^= round_keys[0][i];
    }

    for rk in &round_keys[1..10] {
        // SubBytes
        for b in &mut s {
            *b = AES_SBOX[usize::from(*b)];
        }
        // ShiftRows (column-major state)
        let t = s[1];
        s[1] = s[5];
        s[5] = s[9];
        s[9] = s[13];
        s[13] = t;

        s.swap(2, 10);
        s.swap(6, 14);

        let t = s[15];
        s[15] = s[11];
        s[11] = s[7];
        s[7] = s[3];
        s[3] = t;

        // MixColumns
        for col in 0..4 {
            let c = col * 4;
            let (a0, a1, a2, a3) = (s[c], s[c + 1], s[c + 2], s[c + 3]);
            let xor = a0 ^ a1 ^ a2 ^ a3;
            s[c] = a0 ^ xor ^ xtime(a0 ^ a1);
            s[c + 1] = a1 ^ xor ^ xtime(a1 ^ a2);
            s[c + 2] = a2 ^ xor ^ xtime(a2 ^ a3);
            s[c + 3] = a3 ^ xor ^ xtime(a3 ^ a0);
        }

        // AddRoundKey
        for i in 0..16 {
            s[i] ^= rk[i];
        }
    }

    // Final round (no MixColumns)
    for b in &mut s {
        *b = AES_SBOX[usize::from(*b)];
    }
    let t = s[1];
    s[1] = s[5];
    s[5] = s[9];
    s[9] = s[13];
    s[13] = t;

    s.swap(2, 10);
    s.swap(6, 14);

    let t = s[15];
    s[15] = s[11];
    s[11] = s[7];
    s[7] = s[3];
    s[3] = t;

    for i in 0..16 {
        s[i] ^= round_keys[10][i];
    }
    s
}

/// Encrypts a single 16-byte block with AES-128 (FIPS 197).
#[must_use]
pub fn aes128_encrypt_block(key: &[u8; 16], block: &[u8; 16]) -> [u8; 16] {
    let schedule = aes128_expand_key(key);
    aes128_encrypt_with_schedule(&schedule, block)
}

struct Aes128CtrStream {
    schedule: [[u8; 16]; 11],
    counter: [u8; 16],
    keystream: [u8; 16],
    offset: usize,
}

impl Aes128CtrStream {
    fn new(key: &[u8; 16], initial_counter: &[u8; 16]) -> Self {
        Self {
            schedule: aes128_expand_key(key),
            counter: *initial_counter,
            keystream: [0u8; 16],
            offset: 16,
        }
    }

    fn increment_counter(&mut self) {
        let mut carry = 1u16;
        for byte in self.counter.iter_mut().rev() {
            let sum = u16::from(*byte) + carry;
            *byte = (sum & 0xFF) as u8;
            carry = sum >> 8;
            if carry == 0 {
                break;
            }
        }
    }

    fn apply(&mut self, data: &mut [u8]) {
        for byte in data.iter_mut() {
            if self.offset == 16 {
                self.keystream = aes128_encrypt_with_schedule(&self.schedule, &self.counter);
                self.increment_counter();
                self.offset = 0;
            }
            *byte ^= self.keystream[self.offset];
            self.offset += 1;
        }
    }
}

/// Applies AES-128-CTR encryption or decryption in place using a 128-bit
/// big-endian incrementing counter block.
pub fn aes128_ctr_apply(key: &[u8; 16], initial_counter: &[u8; 16], data: &mut [u8]) {
    let mut stream = Aes128CtrStream::new(key, initial_counter);
    stream.apply(data);
}
