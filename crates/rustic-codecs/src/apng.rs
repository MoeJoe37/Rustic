//! Bounded Animated PNG (APNG) decoder (PNG Third Edition / APNG 1.0).
//!
//! Parses PNG signature, `IHDR`, `PLTE`, `tRNS`, `acTL`, `fcTL`, `IDAT`,
//! `fdAT`, and `IEND` chunks, verifies CRCs and strictly monotonic sequence
//! numbers across `fcTL` and `fdAT`, validates subframe bounds, decompresses
//! and unfilters each frame using the crate's bounded zlib decoder, and
//! composites frames onto an RGBA8 canvas respecting `dispose_op` and
//! `blend_op`.

use crate::image::{Animation, Frame};
use crate::inflate::{InflateError, zlib_decompress};
use crate::png::{DecodedImage, crc32};
use rustic_base::CancellationToken;
use std::{error::Error, fmt};

/// Decoding budgets for APNG animations, checked before allocation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ApngLimits {
    /// Maximum canvas width in pixels.
    pub max_width: u32,
    /// Maximum canvas height in pixels.
    pub max_height: u32,
    /// Maximum animation frames decoded.
    pub max_frames: usize,
    /// Maximum total decoded RGBA bytes across all composited frames.
    pub max_total_bytes: usize,
    /// Maximum PNG chunks processed.
    pub max_chunks: usize,
}

impl Default for ApngLimits {
    fn default() -> Self {
        Self {
            max_width: 16_384,
            max_height: 16_384,
            max_frames: 1_024,
            max_total_bytes: 256 * 1024 * 1024,
            max_chunks: 100_000,
        }
    }
}

/// APNG frame disposal method (`fcTL.dispose_op`).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum DisposeOp {
    /// No disposal is done on this frame before rendering the next (`0`).
    None,
    /// The frame's region is cleared to fully transparent black (`1`).
    Background,
    /// The frame's region is reverted to the canvas contents before this frame (`2`).
    Previous,
}

/// APNG frame blend operation (`fcTL.blend_op`).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum BlendOp {
    /// Overwrite destination pixels with source pixels (`0`).
    Source,
    /// Composite source over destination using Porter-Duff `src-over` (`1`).
    Over,
}

/// An atomic APNG decoding failure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ApngError {
    /// Input does not begin with the 8-byte PNG signature.
    Signature,
    /// Input ends unexpectedly.
    Truncated,
    /// A chunk CRC32 checksum did not match.
    Crc,
    /// Input is not a valid APNG (missing `acTL`, malformed chunks, etc.).
    Invalid,
    /// `fcTL` / `fdAT` sequence numbers are not strictly monotonic from `0`.
    InvalidSequence,
    /// Subframe rectangle exceeds canvas bounds or has zero area.
    InvalidBounds,
    /// Compressed frame stream failed zlib decompression.
    Compression(InflateError),
    /// Canvas dimensions, frame count, chunk count, or decoded bytes exceed limits.
    Limit,
    /// Cooperative cancellation was triggered.
    Cancelled,
}

impl fmt::Display for ApngError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Signature => f.write_str("not a PNG/APNG file"),
            Self::Truncated => f.write_str("APNG file ends early"),
            Self::Crc => f.write_str("APNG chunk checksum mismatch"),
            Self::Invalid => f.write_str("APNG file is invalid"),
            Self::InvalidSequence => {
                f.write_str("APNG sequence numbers are not strictly monotonic")
            }
            Self::InvalidBounds => f.write_str("APNG subframe exceeds canvas bounds"),
            Self::Compression(err) => write!(f, "APNG compressed data error: {err}"),
            Self::Limit => f.write_str("APNG exceeds decoding limits"),
            Self::Cancelled => f.write_str("APNG decoding cancelled"),
        }
    }
}

impl Error for ApngError {}

/// A single decoded and composited APNG frame.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ApngFrame {
    /// Full composited RGBA8 canvas after rendering this frame.
    pub image: DecodedImage,
    /// Delay numerator from `fcTL`.
    pub delay_num: u16,
    /// Delay denominator from `fcTL` (`0` means `100`).
    pub delay_den: u16,
    /// Effective frame delay in milliseconds.
    pub delay_ms: u32,
    /// Subframe width in pixels.
    pub width: u32,
    /// Subframe height in pixels.
    pub height: u32,
    /// Subframe X offset on the canvas.
    pub x_offset: u32,
    /// Subframe Y offset on the canvas.
    pub y_offset: u32,
    /// Disposal method applied after this frame.
    pub dispose_op: DisposeOp,
    /// Blend method used to composite this frame.
    pub blend_op: BlendOp,
}

/// A fully decoded APNG animation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ApngAnimation {
    /// Canvas width in pixels (`IHDR.width`).
    pub width: u32,
    /// Canvas height in pixels (`IHDR.height`).
    pub height: u32,
    /// Number of times to loop (`0` means infinite).
    pub num_plays: u32,
    /// Composited animation frames in presentation order.
    pub frames: Vec<ApngFrame>,
}

impl ApngAnimation {
    /// Convert this decoded APNG into the crate's generic [`Animation`] type.
    pub fn into_animation(self) -> Animation {
        Animation {
            frames: self
                .frames
                .into_iter()
                .map(|f| Frame {
                    image: f.image,
                    delay_ms: f.delay_ms,
                })
                .collect(),
            loop_count: self.num_plays,
        }
    }
}

#[derive(Clone, Copy)]
struct Ihdr {
    width: u32,
    height: u32,
    depth: u8,
    color: u8,
    interlaced: bool,
}

impl Ihdr {
    fn channels(self) -> usize {
        match self.color {
            0 | 3 => 1,
            4 => 2,
            2 => 3,
            _ => 4,
        }
    }

    fn bits_per_pixel(self) -> usize {
        self.channels() * usize::from(self.depth)
    }

    fn filter_bpp(self) -> usize {
        self.bits_per_pixel().div_ceil(8)
    }

    fn row_bytes(self, width: usize) -> Option<usize> {
        width
            .checked_mul(self.bits_per_pixel())
            .map(|b| b.div_ceil(8))
    }
}

struct FrameControl {
    width: u32,
    height: u32,
    x_offset: u32,
    y_offset: u32,
    delay_num: u16,
    delay_den: u16,
    dispose_op: DisposeOp,
    blend_op: BlendOp,
}

struct RawFrame {
    control: FrameControl,
    zlib_data: Vec<u8>,
}

const ADAM7: [(usize, usize, usize, usize); 7] = [
    (0, 0, 8, 8),
    (4, 0, 8, 8),
    (0, 4, 4, 8),
    (2, 0, 4, 4),
    (0, 2, 2, 4),
    (1, 0, 2, 2),
    (0, 1, 1, 2),
];

fn passes(
    width: usize,
    height: usize,
    interlaced: bool,
) -> Vec<(usize, usize, usize, usize, usize, usize)> {
    if !interlaced {
        return vec![(0, 0, 1, 1, width, height)];
    }
    ADAM7
        .iter()
        .map(|&(x0, y0, dx, dy)| {
            let pw = if width > x0 {
                (width - x0).div_ceil(dx)
            } else {
                0
            };
            let ph = if height > y0 {
                (height - y0).div_ceil(dy)
            } else {
                0
            };
            (x0, y0, dx, dy, pw, ph)
        })
        .collect()
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let p = i16::from(a) + i16::from(b) - i16::from(c);
    let (pa, pb, pc) = (
        (p - i16::from(a)).abs(),
        (p - i16::from(b)).abs(),
        (p - i16::from(c)).abs(),
    );
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

fn unfilter(kind: u8, row: &mut [u8], previous: &[u8], bpp: usize) -> Result<(), ApngError> {
    match kind {
        0 => {}
        1 => {
            for i in bpp..row.len() {
                row[i] = row[i].wrapping_add(row[i - bpp]);
            }
        }
        2 => {
            for (x, &up) in row.iter_mut().zip(previous) {
                *x = x.wrapping_add(up);
            }
        }
        3 => {
            for i in 0..row.len() {
                let left = if i >= bpp { u16::from(row[i - bpp]) } else { 0 };
                row[i] = row[i].wrapping_add(((left + u16::from(previous[i])) / 2) as u8);
            }
        }
        4 => {
            for i in 0..row.len() {
                let (left, corner) = if i >= bpp {
                    (row[i - bpp], previous[i - bpp])
                } else {
                    (0, 0)
                };
                row[i] = row[i].wrapping_add(paeth(left, previous[i], corner));
            }
        }
        _ => return Err(ApngError::Invalid),
    }
    Ok(())
}

fn sample(row: &[u8], index: usize, depth: u8) -> u16 {
    match depth {
        16 => u16::from_be_bytes([row[index * 2], row[index * 2 + 1]]),
        8 => u16::from(row[index]),
        _ => {
            let bits = usize::from(depth);
            let bit = index * bits;
            let byte = row[bit / 8];
            let shift = 8 - bits - bit % 8;
            u16::from((byte >> shift) & ((1u8 << bits) - 1))
        }
    }
}

fn to8(value: u16, depth: u8) -> u8 {
    let max = (1u32 << depth) - 1;
    ((u32::from(value) * 255 + max / 2) / max) as u8
}

fn delay_to_ms(delay_num: u16, delay_den: u16) -> u32 {
    let den = if delay_den == 0 {
        100u32
    } else {
        u32::from(delay_den)
    };
    (u32::from(delay_num) * 1_000 + den / 2) / den
}

fn parse_fctl(
    body: &[u8],
    canvas_w: u32,
    canvas_h: u32,
    expected_seq: u32,
) -> Result<FrameControl, ApngError> {
    if body.len() != 26 {
        return Err(ApngError::Invalid);
    }
    let seq = u32::from_be_bytes([body[0], body[1], body[2], body[3]]);
    if seq != expected_seq {
        return Err(ApngError::InvalidSequence);
    }
    let width = u32::from_be_bytes([body[4], body[5], body[6], body[7]]);
    let height = u32::from_be_bytes([body[8], body[9], body[10], body[11]]);
    let x_offset = u32::from_be_bytes([body[12], body[13], body[14], body[15]]);
    let y_offset = u32::from_be_bytes([body[16], body[17], body[18], body[19]]);
    let delay_num = u16::from_be_bytes([body[20], body[21]]);
    let delay_den = u16::from_be_bytes([body[22], body[23]]);
    let dispose_op = match body[24] {
        0 => DisposeOp::None,
        1 => DisposeOp::Background,
        2 => DisposeOp::Previous,
        _ => return Err(ApngError::Invalid),
    };
    let blend_op = match body[25] {
        0 => BlendOp::Source,
        1 => BlendOp::Over,
        _ => return Err(ApngError::Invalid),
    };

    if width == 0 || height == 0 {
        return Err(ApngError::InvalidBounds);
    }
    let right = x_offset
        .checked_add(width)
        .ok_or(ApngError::InvalidBounds)?;
    let bottom = y_offset
        .checked_add(height)
        .ok_or(ApngError::InvalidBounds)?;
    if right > canvas_w || bottom > canvas_h {
        return Err(ApngError::InvalidBounds);
    }

    Ok(FrameControl {
        width,
        height,
        x_offset,
        y_offset,
        delay_num,
        delay_den,
        dispose_op,
        blend_op,
    })
}

fn decode_subframe_rgba(
    ihdr: Ihdr,
    width: u32,
    height: u32,
    palette: &[[u8; 4]],
    transparent: Option<[u16; 3]>,
    zlib_data: &[u8],
    cancellation: &CancellationToken,
) -> Result<Vec<u8>, ApngError> {
    let w = width as usize;
    let h = height as usize;
    let layout = passes(w, h, ihdr.interlaced);
    let mut expected = 0usize;
    for &(.., pw, ph) in &layout {
        if pw == 0 || ph == 0 {
            continue;
        }
        let row = ihdr.row_bytes(pw).ok_or(ApngError::Limit)? + 1;
        expected = row
            .checked_mul(ph)
            .and_then(|n| n.checked_add(expected))
            .ok_or(ApngError::Limit)?;
    }

    let raw = zlib_decompress(zlib_data, expected, cancellation).map_err(|e| match e {
        InflateError::OutputLimit => ApngError::Invalid,
        InflateError::Cancelled => ApngError::Cancelled,
        other => ApngError::Compression(other),
    })?;
    if raw.len() != expected {
        return Err(ApngError::Invalid);
    }

    let pixel_bytes = w
        .checked_mul(h)
        .and_then(|n| n.checked_mul(4))
        .ok_or(ApngError::Limit)?;
    let mut pixels = vec![0u8; pixel_bytes];
    let bpp = ihdr.filter_bpp();
    let channels = ihdr.channels();
    let mut offset = 0usize;

    for &(x0, y0, dx, dy, pw, ph) in &layout {
        if pw == 0 || ph == 0 {
            continue;
        }
        let row_len = ihdr.row_bytes(pw).ok_or(ApngError::Limit)?;
        let mut previous = vec![0u8; row_len];
        let mut current = vec![0u8; row_len];
        for py in 0..ph {
            cancellation.check().map_err(|_| ApngError::Cancelled)?;
            let filter = raw[offset];
            current.copy_from_slice(&raw[offset + 1..offset + 1 + row_len]);
            offset += row_len + 1;
            unfilter(filter, &mut current, &previous, bpp)?;
            let y = y0 + py * dy;
            for px in 0..pw {
                let x = x0 + px * dx;
                let s = |c: usize| sample(&current, px * channels + c, ihdr.depth);
                let rgba = match ihdr.color {
                    0 => {
                        let g = s(0);
                        let a = if transparent.is_some_and(|t| t[0] == g) {
                            0
                        } else {
                            255
                        };
                        let v = to8(g, ihdr.depth);
                        [v, v, v, a]
                    }
                    2 => {
                        let (r, g, b) = (s(0), s(1), s(2));
                        let a = if transparent == Some([r, g, b]) {
                            0
                        } else {
                            255
                        };
                        [
                            to8(r, ihdr.depth),
                            to8(g, ihdr.depth),
                            to8(b, ihdr.depth),
                            a,
                        ]
                    }
                    3 => *palette.get(usize::from(s(0))).ok_or(ApngError::Invalid)?,
                    4 => {
                        let v = to8(s(0), ihdr.depth);
                        [v, v, v, to8(s(1), ihdr.depth)]
                    }
                    _ => [
                        to8(s(0), ihdr.depth),
                        to8(s(1), ihdr.depth),
                        to8(s(2), ihdr.depth),
                        to8(s(3), ihdr.depth),
                    ],
                };
                let i = (y * w + x) * 4;
                pixels[i..i + 4].copy_from_slice(&rgba);
            }
            std::mem::swap(&mut previous, &mut current);
        }
    }

    Ok(pixels)
}

fn blend_over(dst: [u8; 4], src: [u8; 4]) -> [u8; 4] {
    let sa = u32::from(src[3]);
    if sa == 255 {
        return src;
    }
    if sa == 0 {
        return dst;
    }
    let da = u32::from(dst[3]);
    if da == 0 {
        return src;
    }
    let inv_sa = 255 - sa;
    let out_a_255 = sa * 255 + da * inv_sa;
    let out_a = (out_a_255 + 127) / 255;
    if out_a == 0 {
        return [0, 0, 0, 0];
    }
    let mix = |sc: u8, dc: u8| -> u8 {
        let num = u32::from(sc) * sa * 255 + u32::from(dc) * da * inv_sa;
        ((num + out_a_255 / 2) / out_a_255).min(255) as u8
    };
    [
        mix(src[0], dst[0]),
        mix(src[1], dst[1]),
        mix(src[2], dst[2]),
        out_a as u8,
    ]
}

/// Decode an Animated PNG (APNG) byte stream within `limits`.
pub fn decode_apng(
    data: &[u8],
    limits: ApngLimits,
    cancellation: &CancellationToken,
) -> Result<ApngAnimation, ApngError> {
    cancellation.check().map_err(|_| ApngError::Cancelled)?;
    if data.get(..8) != Some(b"\x89PNG\r\n\x1a\n".as_slice()) {
        return Err(
            if data.len() < 8 && b"\x89PNG\r\n\x1a\n".starts_with(data) {
                ApngError::Truncated
            } else {
                ApngError::Signature
            },
        );
    }

    let mut pos = 8usize;
    let mut ihdr: Option<Ihdr> = None;
    let mut palette: Vec<[u8; 4]> = Vec::new();
    let mut transparent: Option<[u16; 3]> = None;
    let mut actl: Option<(u32, u32)> = None; // (num_frames, num_plays)
    let mut next_seq = 0u32;
    let mut idat_state = 0u8; // 0 before, 1 inside, 2 after
    let mut default_is_frame0 = false;
    let mut frames_raw: Vec<RawFrame> = Vec::new();
    let mut chunks = 0usize;

    loop {
        cancellation.check().map_err(|_| ApngError::Cancelled)?;
        chunks += 1;
        if chunks > limits.max_chunks {
            return Err(ApngError::Limit);
        }
        let head = data.get(pos..pos + 8).ok_or(ApngError::Truncated)?;
        let len = u32::from_be_bytes([head[0], head[1], head[2], head[3]]);
        if len > 0x7fff_ffff {
            return Err(ApngError::Invalid);
        }
        let kind: [u8; 4] = [head[4], head[5], head[6], head[7]];
        if !kind.iter().all(u8::is_ascii_alphabetic) {
            return Err(ApngError::Invalid);
        }
        let start = pos + 8;
        let end = start
            .checked_add(len as usize)
            .ok_or(ApngError::Truncated)?;
        let body = data.get(start..end).ok_or(ApngError::Truncated)?;
        let crc = data.get(end..end + 4).ok_or(ApngError::Truncated)?;
        if crc32(&kind, body) != u32::from_be_bytes([crc[0], crc[1], crc[2], crc[3]]) {
            return Err(ApngError::Crc);
        }
        pos = end + 4;

        if ihdr.is_none() && &kind != b"IHDR" {
            return Err(ApngError::Invalid);
        }
        if idat_state == 1 && &kind != b"IDAT" {
            idat_state = 2;
        }

        match &kind {
            b"IHDR" => {
                if ihdr.is_some() || body.len() != 13 {
                    return Err(ApngError::Invalid);
                }
                let width = u32::from_be_bytes([body[0], body[1], body[2], body[3]]);
                let height = u32::from_be_bytes([body[4], body[5], body[6], body[7]]);
                let (depth, color) = (body[8], body[9]);
                let valid_depth = match color {
                    0 => matches!(depth, 1 | 2 | 4 | 8 | 16),
                    3 => matches!(depth, 1 | 2 | 4 | 8),
                    2 | 4 | 6 => matches!(depth, 8 | 16),
                    _ => false,
                };
                if width == 0
                    || height == 0
                    || width > 0x7fff_ffff
                    || height > 0x7fff_ffff
                    || !valid_depth
                    || body[10] != 0
                    || body[11] != 0
                    || body[12] > 1
                {
                    return Err(ApngError::Invalid);
                }
                if width > limits.max_width || height > limits.max_height {
                    return Err(ApngError::Limit);
                }
                let frame_bytes = (width as usize)
                    .checked_mul(height as usize)
                    .and_then(|n| n.checked_mul(4))
                    .ok_or(ApngError::Limit)?;
                if frame_bytes > limits.max_total_bytes {
                    return Err(ApngError::Limit);
                }
                ihdr = Some(Ihdr {
                    width,
                    height,
                    depth,
                    color,
                    interlaced: body[12] == 1,
                });
            }
            b"PLTE" => {
                let h = ihdr.ok_or(ApngError::Invalid)?;
                if idat_state != 0
                    || !palette.is_empty()
                    || body.is_empty()
                    || body.len() % 3 != 0
                    || body.len() / 3 > 256
                    || matches!(h.color, 0 | 4)
                    || (h.color == 3 && body.len() / 3 > 1 << h.depth)
                {
                    return Err(ApngError::Invalid);
                }
                palette = body
                    .chunks_exact(3)
                    .map(|c| [c[0], c[1], c[2], 255])
                    .collect();
            }
            b"tRNS" => {
                let h = ihdr.ok_or(ApngError::Invalid)?;
                if idat_state != 0 || transparent.is_some() {
                    return Err(ApngError::Invalid);
                }
                let word = |i: usize| u16::from_be_bytes([body[i], body[i + 1]]);
                match h.color {
                    0 if body.len() == 2 => transparent = Some([word(0); 3]),
                    2 if body.len() == 6 => transparent = Some([word(0), word(2), word(4)]),
                    3 if !palette.is_empty() && body.len() <= palette.len() => {
                        for (entry, &alpha) in palette.iter_mut().zip(body) {
                            entry[3] = alpha;
                        }
                        transparent = Some([0; 3]);
                    }
                    _ => return Err(ApngError::Invalid),
                }
            }
            b"acTL" => {
                if actl.is_some() || idat_state != 0 || body.len() != 8 {
                    return Err(ApngError::Invalid);
                }
                let num_frames = u32::from_be_bytes([body[0], body[1], body[2], body[3]]);
                let num_plays = u32::from_be_bytes([body[4], body[5], body[6], body[7]]);
                if num_frames == 0 {
                    return Err(ApngError::Invalid);
                }
                if (num_frames as usize) > limits.max_frames {
                    return Err(ApngError::Limit);
                }
                let h = ihdr.ok_or(ApngError::Invalid)?;
                let total_bytes = (h.width as usize)
                    .checked_mul(h.height as usize)
                    .and_then(|n| n.checked_mul(4))
                    .and_then(|n| n.checked_mul(num_frames as usize))
                    .ok_or(ApngError::Limit)?;
                if total_bytes > limits.max_total_bytes {
                    return Err(ApngError::Limit);
                }
                actl = Some((num_frames, num_plays));
            }
            b"fcTL" => {
                let h = ihdr.ok_or(ApngError::Invalid)?;
                if actl.is_none() {
                    return Err(ApngError::Invalid);
                }
                let control = parse_fctl(body, h.width, h.height, next_seq)?;
                next_seq = next_seq.checked_add(1).ok_or(ApngError::InvalidSequence)?;

                if idat_state == 0 {
                    // Only one fcTL may precede IDAT, and it must cover the full canvas.
                    if !frames_raw.is_empty() {
                        return Err(ApngError::Invalid);
                    }
                    if control.x_offset != 0
                        || control.y_offset != 0
                        || control.width != h.width
                        || control.height != h.height
                    {
                        return Err(ApngError::InvalidBounds);
                    }
                    default_is_frame0 = true;
                }
                if frames_raw.len() >= limits.max_frames {
                    return Err(ApngError::Limit);
                }
                frames_raw.push(RawFrame {
                    control,
                    zlib_data: Vec::new(),
                });
            }
            b"IDAT" => {
                if idat_state == 2 || (ihdr.is_some_and(|h| h.color == 3) && palette.is_empty()) {
                    return Err(ApngError::Invalid);
                }
                idat_state = 1;
                if default_is_frame0 {
                    if let Some(frame0) = frames_raw.first_mut() {
                        frame0.zlib_data.extend_from_slice(body);
                    }
                }
            }
            b"fdAT" => {
                if actl.is_none() || idat_state == 0 || body.len() < 4 {
                    return Err(ApngError::Invalid);
                }
                let seq = u32::from_be_bytes([body[0], body[1], body[2], body[3]]);
                if seq != next_seq {
                    return Err(ApngError::InvalidSequence);
                }
                next_seq = next_seq.checked_add(1).ok_or(ApngError::InvalidSequence)?;
                let current = frames_raw.last_mut().ok_or(ApngError::Invalid)?;
                current.zlib_data.extend_from_slice(&body[4..]);
            }
            b"IEND" => {
                if idat_state == 0 || !body.is_empty() {
                    return Err(ApngError::Invalid);
                }
                break;
            }
            _ if kind[0].is_ascii_uppercase() => return Err(ApngError::Invalid),
            _ => {}
        }
    }

    let h = ihdr.ok_or(ApngError::Invalid)?;
    let (num_frames, num_plays) = actl.ok_or(ApngError::Invalid)?;
    if frames_raw.len() != num_frames as usize {
        return Err(ApngError::Invalid);
    }

    let canvas_w = h.width as usize;
    let canvas_h = h.height as usize;
    let canvas_bytes = canvas_w
        .checked_mul(canvas_h)
        .and_then(|n| n.checked_mul(4))
        .ok_or(ApngError::Limit)?;
    let mut canvas = vec![0u8; canvas_bytes];
    let mut output_frames = Vec::with_capacity(frames_raw.len());

    for (index, raw_frame) in frames_raw.into_iter().enumerate() {
        cancellation.check().map_err(|_| ApngError::Cancelled)?;
        if raw_frame.zlib_data.is_empty() {
            return Err(ApngError::Invalid);
        }
        let ctrl = raw_frame.control;
        let sub_pixels = decode_subframe_rgba(
            h,
            ctrl.width,
            ctrl.height,
            &palette,
            transparent,
            &raw_frame.zlib_data,
            cancellation,
        )?;

        let saved_previous = if ctrl.dispose_op == DisposeOp::Previous {
            if index == 0 {
                // Per APNG spec, DisposeOp::Previous on frame 0 acts as Background.
                None
            } else {
                Some(canvas.clone())
            }
        } else {
            None
        };

        let sub_w = ctrl.width as usize;
        let sub_h = ctrl.height as usize;
        let x0 = ctrl.x_offset as usize;
        let y0 = ctrl.y_offset as usize;

        for sy in 0..sub_h {
            let cy = y0 + sy;
            for sx in 0..sub_w {
                let cx = x0 + sx;
                let si = (sy * sub_w + sx) * 4;
                let ci = (cy * canvas_w + cx) * 4;
                let src = [
                    sub_pixels[si],
                    sub_pixels[si + 1],
                    sub_pixels[si + 2],
                    sub_pixels[si + 3],
                ];
                let out = match ctrl.blend_op {
                    BlendOp::Source => src,
                    BlendOp::Over => {
                        let dst = [canvas[ci], canvas[ci + 1], canvas[ci + 2], canvas[ci + 3]];
                        blend_over(dst, src)
                    }
                };
                canvas[ci..ci + 4].copy_from_slice(&out);
            }
        }

        output_frames.push(ApngFrame {
            image: DecodedImage {
                width: h.width,
                height: h.height,
                pixels: canvas.clone(),
            },
            delay_num: ctrl.delay_num,
            delay_den: ctrl.delay_den,
            delay_ms: delay_to_ms(ctrl.delay_num, ctrl.delay_den),
            width: ctrl.width,
            height: ctrl.height,
            x_offset: ctrl.x_offset,
            y_offset: ctrl.y_offset,
            dispose_op: ctrl.dispose_op,
            blend_op: ctrl.blend_op,
        });

        match ctrl.dispose_op {
            DisposeOp::None => {}
            DisposeOp::Background => {
                for sy in 0..sub_h {
                    let cy = y0 + sy;
                    let row_start = (cy * canvas_w + x0) * 4;
                    let row_end = row_start + sub_w * 4;
                    canvas[row_start..row_end].fill(0);
                }
            }
            DisposeOp::Previous => {
                if let Some(prev) = saved_previous {
                    canvas = prev;
                } else {
                    for sy in 0..sub_h {
                        let cy = y0 + sy;
                        let row_start = (cy * canvas_w + x0) * 4;
                        let row_end = row_start + sub_w * 4;
                        canvas[row_start..row_end].fill(0);
                    }
                }
            }
        }
    }

    Ok(ApngAnimation {
        width: h.width,
        height: h.height,
        num_plays,
        frames: output_frames,
    })
}
