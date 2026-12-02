//! Bounded AVIF (ISO-BMFF + AV1 OBU) container/header parser and reviewed
//! image codec policy for HEIF/HEIC and JPEG XL.
//!
//! Parses ISO Base Media File Format (`ISO/IEC 14496-12` / `HEIF` / `AVIF 1.1`)
//! boxes (`ftyp`, `meta`, `hdlr`, `pitm`, `iinf`/`infe`, `iloc`,
//! `iprp`/`ipco`/`ipma`, `ispe`, `av1C`, `colr`, `pixi`, `idat`, `mdat`) with
//! checked offsets, explicit nesting depth and box-count budgets, and parses
//! AV1 OBU headers (`OBU_SEQUENCE_HEADER`, `OBU_FRAME_HEADER`, `OBU_FRAME`) to
//! validate dimensions, bit depth, chroma subsampling, color metadata, and the
//! bounded still-image bitstream payload.

use rustic_base::CancellationToken;
use std::{error::Error, fmt};

/// Path to the ADR recording Rustic's image codec policy.
pub const CODEC_POLICY_ADR: &str = "docs/adr/0113-image-codecs-avif-apng-heif-jxl.md";

/// Decoding and container-parsing budgets for AVIF files.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AvifLimits {
    /// Maximum image width in pixels.
    pub max_width: u32,
    /// Maximum image height in pixels.
    pub max_height: u32,
    /// Maximum ISO-BMFF boxes inspected.
    pub max_boxes: usize,
    /// Maximum ISO-BMFF container nesting depth.
    pub max_depth: usize,
    /// Maximum reassembled AV1 bitstream payload bytes.
    pub max_payload_bytes: usize,
    /// Maximum items in `iinf` / `iloc` / `ipma`.
    pub max_items: usize,
}

impl Default for AvifLimits {
    fn default() -> Self {
        Self {
            max_width: 16_384,
            max_height: 16_384,
            max_boxes: 4_096,
            max_depth: 16,
            max_payload_bytes: 64 * 1024 * 1024,
            max_items: 1_024,
        }
    }
}

/// Errors returned by [`parse_avif`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AvifError {
    /// Missing or non-AVIF `ftyp` box / incompatible brand.
    Signature,
    /// Container, box, extent, or OBU ended unexpectedly.
    Truncated,
    /// Malformed ISO-BMFF box structure, invalid offsets, or invalid AV1 OBU.
    Invalid,
    /// Dimensions, box count, nesting depth, item count, or payload exceed limits.
    Limit,
    /// Cooperative cancellation was triggered.
    Cancelled,
}

impl fmt::Display for AvifError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Signature => "not an AVIF file (missing avif/avis/mif1 ftyp brand)",
            Self::Truncated => "AVIF file ends early",
            Self::Invalid => "AVIF container or AV1 bitstream header is invalid",
            Self::Limit => "AVIF exceeds parsing limits",
            Self::Cancelled => "AVIF parsing cancelled",
        })
    }
}

impl Error for AvifError {}

/// Chroma subsampling mode extracted from `av1C` or `OBU_SEQUENCE_HEADER`.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ChromaSubsampling {
    /// Monochrome (4:0:0).
    Monochrome,
    /// 4:2:0 subsampling.
    Yuv420,
    /// 4:2:2 subsampling.
    Yuv422,
    /// 4:4:4 (no chroma subsampling).
    Yuv444,
}

/// CICP color properties from `colr` (`nclx`) or AV1 `color_config`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NclxColorInfo {
    /// ISO/IEC 23091-2 colour primaries code point.
    pub colour_primaries: u16,
    /// ISO/IEC 23091-2 transfer characteristics code point.
    pub transfer_characteristics: u16,
    /// ISO/IEC 23091-2 matrix coefficients code point.
    pub matrix_coefficients: u16,
    /// Full-range flag (`true` = full range, `false` = studio/limited range).
    pub full_range: bool,
}

/// Parsed AV1 Codec Configuration Record (`av1C` box).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Av1Config {
    /// AV1 sequence profile (`0`, `1`, or `2`).
    pub seq_profile: u8,
    /// AV1 sequence level index for operating point 0.
    pub seq_level_idx_0: u8,
    /// AV1 sequence tier for operating point 0.
    pub seq_tier_0: bool,
    /// Sample bit depth (`8`, `10`, or `12`).
    pub bit_depth: u8,
    /// Chroma subsampling layout.
    pub subsampling: ChromaSubsampling,
}

/// Summary of AV1 OBUs found in the primary still-image bitstream.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Av1ObuSummary {
    /// Whether an `OBU_SEQUENCE_HEADER` (type 1) was parsed.
    pub has_sequence_header: bool,
    /// Whether an `OBU_FRAME_HEADER` (type 3) or `OBU_FRAME` (type 6) was seen.
    pub has_frame: bool,
    /// Total number of OBUs parsed in the bitstream.
    pub obu_count: usize,
    /// Sequence width from `OBU_SEQUENCE_HEADER`.
    pub seq_width: u32,
    /// Sequence height from `OBU_SEQUENCE_HEADER`.
    pub seq_height: u32,
    /// Sequence bit depth (`8`, `10`, or `12`).
    pub bit_depth: u8,
    /// Sequence chroma subsampling.
    pub subsampling: ChromaSubsampling,
    /// Sequence color config if present in `OBU_SEQUENCE_HEADER`.
    pub color_info: Option<NclxColorInfo>,
}

/// Parsed AVIF still-image metadata and bounded AV1 payload.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AvifImage {
    /// Major brand from `ftyp` (for example `b"avif"`).
    pub major_brand: [u8; 4],
    /// Compatible brands listed in `ftyp`.
    pub compatible_brands: Vec<[u8; 4]>,
    /// Validated image width in pixels.
    pub width: u32,
    /// Validated image height in pixels.
    pub height: u32,
    /// Primary item ID from `pitm`.
    pub primary_item_id: u32,
    /// Sample bit depth (`8`, `10`, or `12`).
    pub bit_depth: u8,
    /// Chroma subsampling mode.
    pub subsampling: ChromaSubsampling,
    /// Pixel information bits-per-channel from `pixi`, if present.
    pub pixel_bits: Vec<u8>,
    /// `av1C` codec configuration, if present.
    pub av1_config: Option<Av1Config>,
    /// `colr` (`nclx`) color metadata (falling back to AV1 sequence header).
    pub nclx: Option<NclxColorInfo>,
    /// Raw ICC profile bytes from `colr` (`prof` or `rICC`), if present.
    pub icc_profile: Option<Vec<u8>>,
    /// Parsed AV1 OBU summary for the primary item bitstream.
    pub obu_summary: Av1ObuSummary,
    /// Bounded still-image AV1 OBU bitstream payload.
    pub payload: Vec<u8>,
}

// ---------------------------------------------------------------------------
// ISO-BMFF container parsing
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct BoxHeader {
    kind: [u8; 4],
    body_start: usize,
    end: usize,
}

struct ParseBudget {
    limits: AvifLimits,
    boxes_seen: usize,
}

impl ParseBudget {
    fn next_box(&mut self) -> Result<(), AvifError> {
        self.boxes_seen += 1;
        if self.boxes_seen > self.limits.max_boxes {
            return Err(AvifError::Limit);
        }
        Ok(())
    }
}

fn read_u16_be(data: &[u8], off: usize) -> Result<u16, AvifError> {
    let end = off.checked_add(2).ok_or(AvifError::Truncated)?;
    let s = data.get(off..end).ok_or(AvifError::Truncated)?;
    Ok(u16::from_be_bytes([s[0], s[1]]))
}

fn read_u32_be(data: &[u8], off: usize) -> Result<u32, AvifError> {
    let end = off.checked_add(4).ok_or(AvifError::Truncated)?;
    let s = data.get(off..end).ok_or(AvifError::Truncated)?;
    Ok(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

fn read_u64_be(data: &[u8], off: usize) -> Result<u64, AvifError> {
    let end = off.checked_add(8).ok_or(AvifError::Truncated)?;
    let s = data.get(off..end).ok_or(AvifError::Truncated)?;
    Ok(u64::from_be_bytes([
        s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
    ]))
}

fn read_uint_sized(data: &[u8], off: usize, size: u8) -> Result<u64, AvifError> {
    match size {
        0 => Ok(0),
        4 => Ok(u64::from(read_u32_be(data, off)?)),
        8 => read_u64_be(data, off),
        _ => Err(AvifError::Invalid),
    }
}

fn read_box_header(
    data: &[u8],
    pos: usize,
    container_end: usize,
    budget: &mut ParseBudget,
) -> Result<BoxHeader, AvifError> {
    budget.next_box()?;
    let head_end = pos.checked_add(8).ok_or(AvifError::Truncated)?;
    if head_end > container_end {
        return Err(AvifError::Truncated);
    }
    let size32 = read_u32_be(data, pos)?;
    let kind = [data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]];

    let (body_start, end) = if size32 == 1 {
        let ext_end = pos.checked_add(16).ok_or(AvifError::Truncated)?;
        if ext_end > container_end {
            return Err(AvifError::Truncated);
        }
        let size64 = read_u64_be(data, pos + 8)?;
        if size64 < 16 {
            return Err(AvifError::Invalid);
        }
        let size_usize = usize::try_from(size64).map_err(|_| AvifError::Limit)?;
        let end = pos.checked_add(size_usize).ok_or(AvifError::Invalid)?;
        (ext_end, end)
    } else if size32 == 0 {
        (head_end, container_end)
    } else {
        if size32 < 8 {
            return Err(AvifError::Invalid);
        }
        let end = pos.checked_add(size32 as usize).ok_or(AvifError::Invalid)?;
        (head_end, end)
    };

    if end > container_end || body_start > end {
        return Err(AvifError::Truncated);
    }
    Ok(BoxHeader {
        kind,
        body_start,
        end,
    })
}

#[derive(Clone)]
enum ItemProperty {
    Ispe { width: u32, height: u32 },
    Av1C(Av1Config),
    ColrNclx(NclxColorInfo),
    ColrIcc(Vec<u8>),
    Pixi(Vec<u8>),
    Unknown,
}

struct IlocItem {
    item_id: u32,
    construction_method: u8,
    base_offset: u64,
    extents: Vec<(u64, u64)>,
}

struct MetaData {
    handler: Option<[u8; 4]>,
    primary_item_id: Option<u32>,
    item_types: Vec<(u32, [u8; 4])>,
    iloc_items: Vec<IlocItem>,
    properties: Vec<ItemProperty>,
    associations: Vec<(u32, Vec<usize>)>,
    idat: Option<(usize, usize)>,
}

impl MetaData {
    fn new() -> Self {
        Self {
            handler: None,
            primary_item_id: None,
            item_types: Vec::new(),
            iloc_items: Vec::new(),
            properties: Vec::new(),
            associations: Vec::new(),
            idat: None,
        }
    }
}

fn parse_ftyp(body: &[u8]) -> Result<([u8; 4], Vec<[u8; 4]>), AvifError> {
    if body.len() < 8 || (body.len() - 8) % 4 != 0 {
        return Err(AvifError::Signature);
    }
    let major = [body[0], body[1], body[2], body[3]];
    let mut compat = Vec::new();
    for chunk in body[8..].chunks_exact(4) {
        compat.push([chunk[0], chunk[1], chunk[2], chunk[3]]);
    }
    let is_avif_brand = |b: &[u8; 4]| b == b"avif" || b == b"avis";
    let is_mif_brand = |b: &[u8; 4]| is_avif_brand(b) || b == b"mif1";
    let has_avif = is_avif_brand(&major) || compat.iter().any(is_avif_brand);
    let has_valid = is_mif_brand(&major) || compat.iter().any(is_mif_brand);
    if !has_avif || !has_valid {
        return Err(AvifError::Signature);
    }
    Ok((major, compat))
}

fn parse_av1c(body: &[u8]) -> Result<Av1Config, AvifError> {
    if body.len() < 4 {
        return Err(AvifError::Truncated);
    }
    // marker (1 bit == 1), version (7 bits == 1)
    if body[0] != 0x81 {
        return Err(AvifError::Invalid);
    }
    let seq_profile = (body[1] >> 5) & 0x07;
    if seq_profile > 2 {
        return Err(AvifError::Invalid);
    }
    let seq_level_idx_0 = body[1] & 0x1f;
    let seq_tier_0 = (body[2] & 0x80) != 0;
    let high_bitdepth = (body[2] & 0x40) != 0;
    let twelve_bit = (body[2] & 0x20) != 0;
    let monochrome = (body[2] & 0x10) != 0;
    let subsampling_x = (body[2] & 0x08) != 0;
    let subsampling_y = (body[2] & 0x04) != 0;

    let bit_depth = if high_bitdepth {
        if twelve_bit { 12 } else { 10 }
    } else {
        8
    };
    let subsampling = if monochrome {
        ChromaSubsampling::Monochrome
    } else if subsampling_x && subsampling_y {
        ChromaSubsampling::Yuv420
    } else if subsampling_x && !subsampling_y {
        ChromaSubsampling::Yuv422
    } else {
        ChromaSubsampling::Yuv444
    };

    Ok(Av1Config {
        seq_profile,
        seq_level_idx_0,
        seq_tier_0,
        bit_depth,
        subsampling,
    })
}

fn parse_colr(body: &[u8], max_payload_bytes: usize) -> Result<ItemProperty, AvifError> {
    if body.len() < 4 {
        return Err(AvifError::Truncated);
    }
    let kind = &body[0..4];
    if kind == b"nclx" {
        if body.len() < 11 {
            return Err(AvifError::Truncated);
        }
        let colour_primaries = read_u16_be(body, 4)?;
        let transfer_characteristics = read_u16_be(body, 6)?;
        let matrix_coefficients = read_u16_be(body, 8)?;
        let full_range = (body[10] & 0x80) != 0;
        Ok(ItemProperty::ColrNclx(NclxColorInfo {
            colour_primaries,
            transfer_characteristics,
            matrix_coefficients,
            full_range,
        }))
    } else if kind == b"prof" || kind == b"rICC" {
        let icc = &body[4..];
        if icc.len() > max_payload_bytes {
            return Err(AvifError::Limit);
        }
        Ok(ItemProperty::ColrIcc(icc.to_vec()))
    } else {
        Ok(ItemProperty::Unknown)
    }
}

fn parse_meta(
    data: &[u8],
    body_start: usize,
    body_end: usize,
    depth: usize,
    budget: &mut ParseBudget,
    meta: &mut MetaData,
    cancellation: &CancellationToken,
) -> Result<(), AvifError> {
    if depth > budget.limits.max_depth {
        return Err(AvifError::Limit);
    }
    // `meta` is a FullBox: 4 bytes version+flags.
    let mut pos = body_start.checked_add(4).ok_or(AvifError::Truncated)?;
    if pos > body_end {
        return Err(AvifError::Truncated);
    }

    while pos < body_end {
        cancellation.check().map_err(|_| AvifError::Cancelled)?;
        let child = read_box_header(data, pos, body_end, budget)?;
        let body = &data[child.body_start..child.end];
        match &child.kind {
            b"hdlr" => {
                if body.len() < 12 {
                    return Err(AvifError::Truncated);
                }
                meta.handler = Some([body[8], body[9], body[10], body[11]]);
            }
            b"pitm" => {
                if body.len() < 6 {
                    return Err(AvifError::Truncated);
                }
                let version = body[0];
                let id = if version == 0 {
                    u32::from(read_u16_be(body, 4)?)
                } else {
                    read_u32_be(body, 4)?
                };
                meta.primary_item_id = Some(id);
            }
            b"iinf" => {
                parse_iinf(
                    data,
                    child.body_start,
                    child.end,
                    depth + 1,
                    budget,
                    meta,
                    cancellation,
                )?;
            }
            b"iloc" => {
                parse_iloc(body, &budget.limits, meta)?;
            }
            b"iprp" => {
                parse_iprp(
                    data,
                    child.body_start,
                    child.end,
                    depth + 1,
                    budget,
                    meta,
                    cancellation,
                )?;
            }
            b"idat" => {
                meta.idat = Some((child.body_start, child.end));
            }
            _ => {}
        }
        pos = child.end;
    }

    Ok(())
}

fn parse_iinf(
    data: &[u8],
    body_start: usize,
    body_end: usize,
    depth: usize,
    budget: &mut ParseBudget,
    meta: &mut MetaData,
    cancellation: &CancellationToken,
) -> Result<(), AvifError> {
    if depth > budget.limits.max_depth {
        return Err(AvifError::Limit);
    }
    let body = &data[body_start..body_end];
    if body.len() < 6 {
        return Err(AvifError::Truncated);
    }
    let version = body[0];
    let (entry_count, header_len) = if version == 0 {
        (usize::from(read_u16_be(body, 4)?), 6usize)
    } else {
        (read_u32_be(body, 4)? as usize, 8usize)
    };
    if entry_count > budget.limits.max_items {
        return Err(AvifError::Limit);
    }

    let mut pos = body_start
        .checked_add(header_len)
        .ok_or(AvifError::Truncated)?;
    let mut parsed = 0usize;
    while pos < body_end && parsed < entry_count {
        cancellation.check().map_err(|_| AvifError::Cancelled)?;
        let infe = read_box_header(data, pos, body_end, budget)?;
        if &infe.kind == b"infe" {
            let ib = &data[infe.body_start..infe.end];
            if ib.len() < 4 {
                return Err(AvifError::Truncated);
            }
            let infe_ver = ib[0];
            if infe_ver == 2 {
                if ib.len() < 12 {
                    return Err(AvifError::Truncated);
                }
                let item_id = u32::from(read_u16_be(ib, 4)?);
                let item_type = [ib[8], ib[9], ib[10], ib[11]];
                meta.item_types.push((item_id, item_type));
            } else if infe_ver == 3 {
                if ib.len() < 14 {
                    return Err(AvifError::Truncated);
                }
                let item_id = read_u32_be(ib, 4)?;
                let item_type = [ib[10], ib[11], ib[12], ib[13]];
                meta.item_types.push((item_id, item_type));
            }
            parsed += 1;
        }
        pos = infe.end;
    }
    Ok(())
}

fn parse_iloc(body: &[u8], limits: &AvifLimits, meta: &mut MetaData) -> Result<(), AvifError> {
    if body.len() < 8 {
        return Err(AvifError::Truncated);
    }
    let version = body[0];
    if version > 2 {
        return Err(AvifError::Invalid);
    }
    let offset_size = body[4] >> 4;
    let length_size = body[4] & 0x0f;
    let base_offset_size = body[5] >> 4;
    let index_size = if version == 1 || version == 2 {
        body[5] & 0x0f
    } else {
        0
    };
    let mut off = 6usize;
    let item_count = if version < 2 {
        let c = usize::from(read_u16_be(body, off)?);
        off += 2;
        c
    } else {
        let c = read_u32_be(body, off)? as usize;
        off += 4;
        c
    };
    if item_count > limits.max_items {
        return Err(AvifError::Limit);
    }

    for _ in 0..item_count {
        let item_id = if version < 2 {
            let id = u32::from(read_u16_be(body, off)?);
            off += 2;
            id
        } else {
            let id = read_u32_be(body, off)?;
            off += 4;
            id
        };
        let construction_method = if version == 1 || version == 2 {
            let cm = read_u16_be(body, off)? & 0x000f;
            off += 2;
            cm as u8
        } else {
            0u8
        };
        // data_reference_index (2 bytes)
        let _dref = read_u16_be(body, off)?;
        off += 2;
        let base_offset = read_uint_sized(body, off, base_offset_size)?;
        off += usize::from(base_offset_size);
        let extent_count = usize::from(read_u16_be(body, off)?);
        off += 2;
        if extent_count > limits.max_items {
            return Err(AvifError::Limit);
        }
        let mut extents = Vec::with_capacity(extent_count);
        for _ in 0..extent_count {
            if (version == 1 || version == 2) && index_size > 0 {
                let _idx = read_uint_sized(body, off, index_size)?;
                off += usize::from(index_size);
            }
            let ext_off = read_uint_sized(body, off, offset_size)?;
            off += usize::from(offset_size);
            let ext_len = read_uint_sized(body, off, length_size)?;
            off += usize::from(length_size);
            extents.push((ext_off, ext_len));
        }
        meta.iloc_items.push(IlocItem {
            item_id,
            construction_method,
            base_offset,
            extents,
        });
    }
    Ok(())
}

fn parse_iprp(
    data: &[u8],
    body_start: usize,
    body_end: usize,
    depth: usize,
    budget: &mut ParseBudget,
    meta: &mut MetaData,
    cancellation: &CancellationToken,
) -> Result<(), AvifError> {
    if depth > budget.limits.max_depth {
        return Err(AvifError::Limit);
    }
    let mut pos = body_start;
    while pos < body_end {
        cancellation.check().map_err(|_| AvifError::Cancelled)?;
        let child = read_box_header(data, pos, body_end, budget)?;
        match &child.kind {
            b"ipco" => {
                parse_ipco(
                    data,
                    child.body_start,
                    child.end,
                    depth + 1,
                    budget,
                    meta,
                    cancellation,
                )?;
            }
            b"ipma" => {
                parse_ipma(&data[child.body_start..child.end], &budget.limits, meta)?;
            }
            _ => {}
        }
        pos = child.end;
    }
    Ok(())
}

fn parse_ipco(
    data: &[u8],
    body_start: usize,
    body_end: usize,
    depth: usize,
    budget: &mut ParseBudget,
    meta: &mut MetaData,
    cancellation: &CancellationToken,
) -> Result<(), AvifError> {
    if depth > budget.limits.max_depth {
        return Err(AvifError::Limit);
    }
    let mut pos = body_start;
    while pos < body_end {
        cancellation.check().map_err(|_| AvifError::Cancelled)?;
        let prop_box = read_box_header(data, pos, body_end, budget)?;
        let body = &data[prop_box.body_start..prop_box.end];
        let prop = match &prop_box.kind {
            b"ispe" => {
                if body.len() < 12 {
                    return Err(AvifError::Truncated);
                }
                let width = read_u32_be(body, 4)?;
                let height = read_u32_be(body, 8)?;
                ItemProperty::Ispe { width, height }
            }
            b"av1C" => ItemProperty::Av1C(parse_av1c(body)?),
            b"colr" => parse_colr(body, budget.limits.max_payload_bytes)?,
            b"pixi" => {
                if body.len() < 5 {
                    return Err(AvifError::Truncated);
                }
                let num_channels = usize::from(body[4]);
                let end = 5usize
                    .checked_add(num_channels)
                    .ok_or(AvifError::Truncated)?;
                let bits = body.get(5..end).ok_or(AvifError::Truncated)?;
                ItemProperty::Pixi(bits.to_vec())
            }
            _ => ItemProperty::Unknown,
        };
        meta.properties.push(prop);
        pos = prop_box.end;
    }
    Ok(())
}

fn parse_ipma(body: &[u8], limits: &AvifLimits, meta: &mut MetaData) -> Result<(), AvifError> {
    if body.len() < 8 {
        return Err(AvifError::Truncated);
    }
    let version = body[0];
    let flags = u32::from_be_bytes([0, body[1], body[2], body[3]]);
    let entry_count = read_u32_be(body, 4)? as usize;
    if entry_count > limits.max_items {
        return Err(AvifError::Limit);
    }
    let mut off = 8usize;
    for _ in 0..entry_count {
        let item_id = if version < 1 {
            let id = u32::from(read_u16_be(body, off)?);
            off += 2;
            id
        } else {
            let id = read_u32_be(body, off)?;
            off += 4;
            id
        };
        let assoc_count = usize::from(*body.get(off).ok_or(AvifError::Truncated)?);
        off += 1;
        let mut indices = Vec::with_capacity(assoc_count);
        for _ in 0..assoc_count {
            let prop_idx = if (flags & 1) != 0 {
                let raw = read_u16_be(body, off)?;
                off += 2;
                usize::from(raw & 0x7fff)
            } else {
                let raw = *body.get(off).ok_or(AvifError::Truncated)?;
                off += 1;
                usize::from(raw & 0x7f)
            };
            if prop_idx > 0 {
                indices.push(prop_idx - 1);
            }
        }
        meta.associations.push((item_id, indices));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// AV1 OBU parser
// ---------------------------------------------------------------------------

struct BitReader<'a> {
    data: &'a [u8],
    bit_pos: usize,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, bit_pos: 0 }
    }

    fn read_bits(&mut self, n: u8) -> Result<u32, AvifError> {
        if n == 0 {
            return Ok(0);
        }
        if n > 32 {
            return Err(AvifError::Invalid);
        }
        let mut acc = 0u32;
        for _ in 0..n {
            let byte_idx = self.bit_pos / 8;
            let bit_in_byte = 7 - (self.bit_pos % 8);
            let byte = *self.data.get(byte_idx).ok_or(AvifError::Truncated)?;
            acc = (acc << 1) | u32::from((byte >> bit_in_byte) & 1);
            self.bit_pos += 1;
        }
        Ok(acc)
    }

    fn read_bool(&mut self) -> Result<bool, AvifError> {
        Ok(self.read_bits(1)? != 0)
    }

    fn read_uvlc(&mut self) -> Result<u32, AvifError> {
        let mut leading_zeros = 0u8;
        while leading_zeros < 32 {
            if self.read_bool()? {
                break;
            }
            leading_zeros += 1;
        }
        if leading_zeros >= 32 {
            return Ok(u32::MAX);
        }
        let val = self.read_bits(leading_zeros)?;
        let base = 1u32
            .checked_shl(u32::from(leading_zeros))
            .ok_or(AvifError::Invalid)?;
        val.checked_add(base - 1).ok_or(AvifError::Invalid)
    }
}

fn read_leb128(data: &[u8], pos: &mut usize) -> Result<usize, AvifError> {
    let mut value = 0u64;
    for i in 0..8 {
        let byte = *data.get(*pos).ok_or(AvifError::Truncated)?;
        *pos += 1;
        value |= u64::from(byte & 0x7f) << (i * 7);
        if (byte & 0x80) == 0 {
            return usize::try_from(value).map_err(|_| AvifError::Limit);
        }
    }
    Err(AvifError::Invalid)
}

struct SequenceHeaderInfo {
    width: u32,
    height: u32,
    bit_depth: u8,
    subsampling: ChromaSubsampling,
    color_info: Option<NclxColorInfo>,
}

fn parse_av1_sequence_header(payload: &[u8]) -> Result<SequenceHeaderInfo, AvifError> {
    let mut r = BitReader::new(payload);
    let seq_profile = r.read_bits(3)? as u8;
    if seq_profile > 2 {
        return Err(AvifError::Invalid);
    }
    let _still_picture = r.read_bool()?;
    let reduced_still_picture_header = r.read_bool()?;

    if reduced_still_picture_header {
        let _seq_level_idx_0 = r.read_bits(5)?;
    } else {
        let timing_info_present = r.read_bool()?;
        let mut decoder_model_info_present = false;
        let mut buffer_delay_length_minus_1 = 0u8;
        if timing_info_present {
            let _num_units = r.read_bits(32)?;
            let _time_scale = r.read_bits(32)?;
            let equal_picture_interval = r.read_bool()?;
            if equal_picture_interval {
                let _ticks = r.read_uvlc()?;
            }
            decoder_model_info_present = r.read_bool()?;
            if decoder_model_info_present {
                buffer_delay_length_minus_1 = r.read_bits(5)? as u8;
                let _num_units_dec = r.read_bits(32)?;
                let _buf_rem = r.read_bits(5)?;
                let _frame_pres = r.read_bits(5)?;
            }
        }
        let initial_display_delay_present = r.read_bool()?;
        let op_cnt = r.read_bits(5)? as usize + 1;
        for _ in 0..op_cnt {
            let _op_idc = r.read_bits(12)?;
            let level = r.read_bits(5)?;
            if level > 7 {
                let _tier = r.read_bool()?;
            }
            if decoder_model_info_present {
                let present = r.read_bool()?;
                if present {
                    let n = buffer_delay_length_minus_1 + 1;
                    let _dec_delay = r.read_bits(n)?;
                    let _enc_delay = r.read_bits(n)?;
                    let _low_delay = r.read_bool()?;
                }
            }
            if initial_display_delay_present {
                let present = r.read_bool()?;
                if present {
                    let _delay = r.read_bits(4)?;
                }
            }
        }
    }

    let frame_width_bits = (r.read_bits(4)? as u8) + 1;
    let frame_height_bits = (r.read_bits(4)? as u8) + 1;
    let width = r
        .read_bits(frame_width_bits)?
        .checked_add(1)
        .ok_or(AvifError::Invalid)?;
    let height = r
        .read_bits(frame_height_bits)?
        .checked_add(1)
        .ok_or(AvifError::Invalid)?;

    if !reduced_still_picture_header {
        let frame_id_present = r.read_bool()?;
        if frame_id_present {
            let _delta_len = r.read_bits(4)?;
            let _add_len = r.read_bits(3)?;
        }
    }
    let _use_128 = r.read_bool()?;
    let _filter_intra = r.read_bool()?;
    let _intra_edge = r.read_bool()?;
    if !reduced_still_picture_header {
        let _interintra = r.read_bool()?;
        let _masked = r.read_bool()?;
        let _warped = r.read_bool()?;
        let _dual = r.read_bool()?;
        let enable_order_hint = r.read_bool()?;
        if enable_order_hint {
            let _jnt = r.read_bool()?;
            let _ref_mvs = r.read_bool()?;
        }
        let choose_screen = r.read_bool()?;
        let force_screen = if choose_screen { 2 } else { r.read_bits(1)? };
        if force_screen > 0 {
            let choose_imv = r.read_bool()?;
            if !choose_imv {
                let _force_imv = r.read_bool()?;
            }
        }
        if enable_order_hint {
            let _order_hint_bits = r.read_bits(3)?;
        }
    }
    let _superres = r.read_bool()?;
    let _cdef = r.read_bool()?;
    let _restoration = r.read_bool()?;

    // color_config()
    let high_bitdepth = r.read_bool()?;
    let bit_depth = if seq_profile == 2 && high_bitdepth {
        if r.read_bool()? { 12 } else { 10 }
    } else if high_bitdepth {
        10
    } else {
        8
    };
    let mono_chrome = if seq_profile == 1 {
        false
    } else {
        r.read_bool()?
    };
    let color_desc_present = r.read_bool()?;
    let (cp, tc, mc) = if color_desc_present {
        (
            r.read_bits(8)? as u16,
            r.read_bits(8)? as u16,
            r.read_bits(8)? as u16,
        )
    } else {
        (2u16, 2u16, 2u16)
    };

    let (full_range, subsampling) = if mono_chrome {
        let fr = r.read_bool()?;
        (fr, ChromaSubsampling::Monochrome)
    } else if cp == 1 && tc == 13 && mc == 0 {
        (true, ChromaSubsampling::Yuv444)
    } else {
        let fr = r.read_bool()?;
        let sub = if seq_profile == 0 {
            ChromaSubsampling::Yuv420
        } else if seq_profile == 1 {
            ChromaSubsampling::Yuv444
        } else if bit_depth == 12 {
            let sx = r.read_bool()?;
            let sy = if sx { r.read_bool()? } else { false };
            if sx && sy {
                ChromaSubsampling::Yuv420
            } else if sx {
                ChromaSubsampling::Yuv422
            } else {
                ChromaSubsampling::Yuv444
            }
        } else {
            ChromaSubsampling::Yuv422
        };
        (fr, sub)
    };

    let color_info = if color_desc_present {
        Some(NclxColorInfo {
            colour_primaries: cp,
            transfer_characteristics: tc,
            matrix_coefficients: mc,
            full_range,
        })
    } else {
        None
    };

    Ok(SequenceHeaderInfo {
        width,
        height,
        bit_depth,
        subsampling,
        color_info,
    })
}

fn parse_av1_obus(
    payload: &[u8],
    limits: &AvifLimits,
    cancellation: &CancellationToken,
) -> Result<Av1ObuSummary, AvifError> {
    let mut pos = 0usize;
    let mut obu_count = 0usize;
    let mut seq_info: Option<SequenceHeaderInfo> = None;
    let mut has_frame = false;

    while pos < payload.len() {
        cancellation.check().map_err(|_| AvifError::Cancelled)?;
        obu_count += 1;
        if obu_count > limits.max_boxes {
            return Err(AvifError::Limit);
        }
        let header = payload[pos];
        pos += 1;
        if (header & 0x80) != 0 {
            // obu_forbidden_bit must be 0.
            return Err(AvifError::Invalid);
        }
        let obu_type = (header >> 3) & 0x0f;
        let has_extension = (header & 0x04) != 0;
        let has_size_field = (header & 0x02) != 0;

        if has_extension {
            if pos >= payload.len() {
                return Err(AvifError::Truncated);
            }
            pos += 1;
        }

        let obu_size = if has_size_field {
            read_leb128(payload, &mut pos)?
        } else {
            payload.len() - pos
        };
        let obu_end = pos.checked_add(obu_size).ok_or(AvifError::Truncated)?;
        if obu_end > payload.len() {
            return Err(AvifError::Truncated);
        }
        let obu_body = &payload[pos..obu_end];
        pos = obu_end;

        match obu_type {
            1 => {
                // OBU_SEQUENCE_HEADER
                let info = parse_av1_sequence_header(obu_body)?;
                if info.width > limits.max_width || info.height > limits.max_height {
                    return Err(AvifError::Limit);
                }
                seq_info = Some(info);
            }
            3 | 6 => {
                // OBU_FRAME_HEADER (3) or OBU_FRAME (6)
                if obu_body.is_empty() {
                    return Err(AvifError::Invalid);
                }
                has_frame = true;
            }
            _ => {}
        }
    }

    let seq = seq_info.ok_or(AvifError::Invalid)?;
    Ok(Av1ObuSummary {
        has_sequence_header: true,
        has_frame,
        obu_count,
        seq_width: seq.width,
        seq_height: seq.height,
        bit_depth: seq.bit_depth,
        subsampling: seq.subsampling,
        color_info: seq.color_info,
    })
}

/// Parse an AVIF file's ISO-BMFF container and AV1 OBU headers within `limits`.
pub fn parse_avif(
    data: &[u8],
    limits: AvifLimits,
    cancellation: &CancellationToken,
) -> Result<AvifImage, AvifError> {
    cancellation.check().map_err(|_| AvifError::Cancelled)?;
    if data.len() < 12 {
        return Err(AvifError::Truncated);
    }

    let mut budget = ParseBudget {
        limits,
        boxes_seen: 0,
    };
    let mut pos = 0usize;
    let mut ftyp: Option<([u8; 4], Vec<[u8; 4]>)> = None;
    let mut meta = MetaData::new();
    let mut saw_meta = false;

    while pos < data.len() {
        cancellation.check().map_err(|_| AvifError::Cancelled)?;
        let header = read_box_header(data, pos, data.len(), &mut budget)?;
        let body = &data[header.body_start..header.end];
        match &header.kind {
            b"ftyp" => {
                if ftyp.is_some() {
                    return Err(AvifError::Invalid);
                }
                ftyp = Some(parse_ftyp(body)?);
            }
            b"meta" => {
                if saw_meta {
                    return Err(AvifError::Invalid);
                }
                saw_meta = true;
                parse_meta(
                    data,
                    header.body_start,
                    header.end,
                    1,
                    &mut budget,
                    &mut meta,
                    cancellation,
                )?;
            }
            b"mdat" => {
                // `mdat` bytes are referenced via `iloc` extents.
            }
            _ => {}
        }
        pos = header.end;
    }

    let (major_brand, compatible_brands) = ftyp.ok_or(AvifError::Signature)?;
    if !saw_meta {
        return Err(AvifError::Invalid);
    }
    if meta.handler != Some(*b"pict") {
        return Err(AvifError::Invalid);
    }
    let primary_item_id = meta.primary_item_id.ok_or(AvifError::Invalid)?;

    // Verify primary item type is `av01` if `iinf` was provided.
    if !meta.item_types.is_empty() {
        let primary_type = meta
            .item_types
            .iter()
            .find(|&&(id, _)| id == primary_item_id)
            .map(|&(_, kind)| kind);
        if primary_type != Some(*b"av01") {
            return Err(AvifError::Invalid);
        }
    }

    // Extract associated properties for the primary item.
    let mut ispe_dims: Option<(u32, u32)> = None;
    let mut av1_config: Option<Av1Config> = None;
    let mut nclx: Option<NclxColorInfo> = None;
    let mut icc_profile: Option<Vec<u8>> = None;
    let mut pixel_bits: Vec<u8> = Vec::new();

    if let Some((_, prop_indices)) = meta
        .associations
        .iter()
        .find(|(id, _)| *id == primary_item_id)
    {
        for &idx in prop_indices {
            if let Some(prop) = meta.properties.get(idx) {
                match prop {
                    ItemProperty::Ispe { width, height } => ispe_dims = Some((*width, *height)),
                    ItemProperty::Av1C(cfg) => av1_config = Some(*cfg),
                    ItemProperty::ColrNclx(info) => nclx = Some(*info),
                    ItemProperty::ColrIcc(bytes) => icc_profile = Some(bytes.clone()),
                    ItemProperty::Pixi(bits) => pixel_bits = bits.clone(),
                    ItemProperty::Unknown => {}
                }
            }
        }
    }

    if let Some((w, h)) = ispe_dims {
        if w == 0 || h == 0 {
            return Err(AvifError::Invalid);
        }
        if w > limits.max_width || h > limits.max_height {
            return Err(AvifError::Limit);
        }
    }

    // Reassemble primary item payload from `iloc` extents.
    let iloc = meta
        .iloc_items
        .iter()
        .find(|item| item.item_id == primary_item_id)
        .ok_or(AvifError::Invalid)?;
    if iloc.extents.is_empty() {
        return Err(AvifError::Invalid);
    }

    let mut total_payload = 0usize;
    for &(_, ext_len) in &iloc.extents {
        let len_usize = usize::try_from(ext_len).map_err(|_| AvifError::Limit)?;
        total_payload = total_payload
            .checked_add(len_usize)
            .ok_or(AvifError::Limit)?;
        if total_payload > limits.max_payload_bytes {
            return Err(AvifError::Limit);
        }
    }

    let mut payload = Vec::with_capacity(total_payload);
    for &(ext_off, ext_len) in &iloc.extents {
        let len_usize = usize::try_from(ext_len).map_err(|_| AvifError::Limit)?;
        let raw_off = iloc
            .base_offset
            .checked_add(ext_off)
            .ok_or(AvifError::Invalid)?;
        let off_usize = usize::try_from(raw_off).map_err(|_| AvifError::Limit)?;

        let slice = match iloc.construction_method {
            0 => {
                let end = off_usize.checked_add(len_usize).ok_or(AvifError::Invalid)?;
                data.get(off_usize..end).ok_or(AvifError::Truncated)?
            }
            1 => {
                let (idat_start, idat_end) = meta.idat.ok_or(AvifError::Invalid)?;
                let idat_slice = &data[idat_start..idat_end];
                let end = off_usize.checked_add(len_usize).ok_or(AvifError::Invalid)?;
                idat_slice.get(off_usize..end).ok_or(AvifError::Truncated)?
            }
            _ => return Err(AvifError::Invalid),
        };
        payload.extend_from_slice(slice);
    }

    let obu_summary = parse_av1_obus(&payload, &limits, cancellation)?;
    if let Some((w, h)) = ispe_dims {
        if w != obu_summary.seq_width || h != obu_summary.seq_height {
            return Err(AvifError::Invalid);
        }
    }

    let width = obu_summary.seq_width;
    let height = obu_summary.seq_height;
    let bit_depth = av1_config.map_or(obu_summary.bit_depth, |c| c.bit_depth);
    let subsampling = av1_config.map_or(obu_summary.subsampling, |c| c.subsampling);
    let nclx = nclx.or(obu_summary.color_info);

    Ok(AvifImage {
        major_brand,
        compatible_brands,
        width,
        height,
        primary_item_id,
        bit_depth,
        subsampling,
        pixel_bits,
        av1_config,
        nclx,
        icc_profile,
        obu_summary,
        payload,
    })
}

// ---------------------------------------------------------------------------
// Reviewed image codec policy API (ADR 0113)
// ---------------------------------------------------------------------------

/// Image formats explicitly supported by Rustic's codec stack.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ImageCodecFormat {
    /// Static PNG (`image/png`).
    Png,
    /// Animated PNG (`image/apng`).
    Apng,
    /// Baseline/progressive JPEG (`image/jpeg`).
    Jpeg,
    /// GIF87a / GIF89a (`image/gif`).
    Gif,
    /// WebP (`image/webp`).
    WebP,
    /// AV1 Image File Format (`image/avif`).
    Avif,
}

/// Image formats explicitly reviewed and declined under ADR 0113.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum DeclinedCodecFormat {
    /// HEIF / HEIC (HEVC-based still/sequence container).
    Heif,
    /// JPEG XL (`image/jxl`).
    JpegXl,
}

/// Result of evaluating a MIME type or leading magic bytes against Rustic's
/// reviewed image codec policy.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CodecFormatDecision {
    /// The format is supported by Rustic.
    Supported {
        /// The recognized supported format.
        format: ImageCodecFormat,
    },
    /// The format was explicitly reviewed and declined.
    Declined {
        /// The declined format.
        format: DeclinedCodecFormat,
        /// Human-readable policy rationale.
        reason: &'static str,
        /// Repository path to the governing ADR.
        adr: &'static str,
    },
    /// Input does not match a known MIME type or magic-byte signature.
    Unknown,
}

const HEIF_DECLINE_REASON: &str = "HEIF/HEIC is declined due to HEVC patent encumbrance and licensing constraints; use royalty-free AVIF or WebP";
const JXL_DECLINE_REASON: &str = "JPEG XL is declined under ADR 0113 pending broad web platform convergence and clean-room maintenance budget";

fn has_apng_actl(bytes: &[u8]) -> bool {
    let mut pos = 8usize;
    let mut chunks = 0usize;
    while pos + 8 <= bytes.len() && chunks < 64 {
        chunks += 1;
        let len = u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
            as usize;
        let kind = &bytes[pos + 4..pos + 8];
        if kind == b"acTL" {
            return true;
        }
        if kind == b"IDAT" || kind == b"IEND" {
            return false;
        }
        let Some(next) = pos.checked_add(12).and_then(|n| n.checked_add(len)) else {
            return false;
        };
        pos = next;
    }
    false
}

fn evaluate_ftyp_magic(bytes: &[u8]) -> Option<CodecFormatDecision> {
    if bytes.len() < 12 || &bytes[4..8] != b"ftyp" {
        return None;
    }
    let size = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    let end = if size >= 12 {
        size.min(bytes.len())
    } else {
        bytes.len()
    };
    let major = &bytes[8..12];
    let mut brands: Vec<&[u8]> = vec![major];
    if end >= 16 {
        for chunk in bytes[16..end].chunks_exact(4) {
            brands.push(chunk);
        }
    }

    if brands.iter().any(|&b| b == b"avif" || b == b"avis") {
        return Some(CodecFormatDecision::Supported {
            format: ImageCodecFormat::Avif,
        });
    }
    if brands.iter().any(|&b| {
        b == b"heic" || b == b"heix" || b == b"hevc" || b == b"hevx" || b == b"heim" || b == b"heis"
    }) {
        return Some(CodecFormatDecision::Declined {
            format: DeclinedCodecFormat::Heif,
            reason: HEIF_DECLINE_REASON,
            adr: CODEC_POLICY_ADR,
        });
    }
    None
}

/// Evaluate a MIME type string (for example `b"image/avif"` or
/// `b"image/heic; charset=binary"`) or leading file magic bytes against Rustic's
/// reviewed image codec policy (ADR 0113).
pub fn evaluate_image_format(mime_or_magic: &[u8]) -> CodecFormatDecision {
    // 1. Check magic-byte signatures first.
    if mime_or_magic.starts_with(b"\x89PNG\r\n\x1a\n") {
        let format = if has_apng_actl(mime_or_magic) {
            ImageCodecFormat::Apng
        } else {
            ImageCodecFormat::Png
        };
        return CodecFormatDecision::Supported { format };
    }
    if mime_or_magic.starts_with(b"\xff\xd8\xff") {
        return CodecFormatDecision::Supported {
            format: ImageCodecFormat::Jpeg,
        };
    }
    if mime_or_magic.starts_with(b"GIF87a") || mime_or_magic.starts_with(b"GIF89a") {
        return CodecFormatDecision::Supported {
            format: ImageCodecFormat::Gif,
        };
    }
    if mime_or_magic.len() >= 14
        && &mime_or_magic[..4] == b"RIFF"
        && &mime_or_magic[8..14] == b"WEBPVP"
    {
        return CodecFormatDecision::Supported {
            format: ImageCodecFormat::WebP,
        };
    }
    if mime_or_magic.starts_with(b"\xff\x0a")
        || mime_or_magic.starts_with(b"\x00\x00\x00\x0cJXL \r\n\x87\n")
    {
        return CodecFormatDecision::Declined {
            format: DeclinedCodecFormat::JpegXl,
            reason: JXL_DECLINE_REASON,
            adr: CODEC_POLICY_ADR,
        };
    }
    if let Some(decision) = evaluate_ftyp_magic(mime_or_magic) {
        return decision;
    }

    // 2. Check ASCII MIME type essence (case-insensitive, stripping parameters).
    if let Ok(text) = std::str::from_utf8(mime_or_magic) {
        let essence = text
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        return match essence.as_str() {
            "image/png" => CodecFormatDecision::Supported {
                format: ImageCodecFormat::Png,
            },
            "image/apng" => CodecFormatDecision::Supported {
                format: ImageCodecFormat::Apng,
            },
            "image/jpeg" | "image/jpg" => CodecFormatDecision::Supported {
                format: ImageCodecFormat::Jpeg,
            },
            "image/gif" => CodecFormatDecision::Supported {
                format: ImageCodecFormat::Gif,
            },
            "image/webp" => CodecFormatDecision::Supported {
                format: ImageCodecFormat::WebP,
            },
            "image/avif" | "image/avif-sequence" => CodecFormatDecision::Supported {
                format: ImageCodecFormat::Avif,
            },
            "image/heif" | "image/heic" | "image/heif-sequence" | "image/heic-sequence" => {
                CodecFormatDecision::Declined {
                    format: DeclinedCodecFormat::Heif,
                    reason: HEIF_DECLINE_REASON,
                    adr: CODEC_POLICY_ADR,
                }
            }
            "image/jxl" => CodecFormatDecision::Declined {
                format: DeclinedCodecFormat::JpegXl,
                reason: JXL_DECLINE_REASON,
                adr: CODEC_POLICY_ADR,
            },
            _ => CodecFormatDecision::Unknown,
        };
    }

    CodecFormatDecision::Unknown
}
