//! Canvas 2D image drawing (`drawImage`), pixel readback/write (`getImageData`
//! / `putImageData`), and `ImageBitmapData` preprocessing (`createImageBitmap`).

use std::sync::Arc;

use rustic_paint::Image;

use super::CanvasError;
use super::composite::{
    composite_empty_unbounded, composite_shadow_from_alpha, polygon_window, premultiply_rgba,
    rasterize_coverage, shadow_blur_reach, write_composited,
};
use super::state::{DrawState, FillRule};
use crate::raster::{RasterLimits, Surface, unpremultiply};

/// Vertical orientation option for [`ImageBitmapData`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ImageOrientation {
    /// Keep image rows top-to-bottom (`"from-image"` / `"none"`).
    #[default]
    FromImage,
    /// Flip image rows vertically (`"flipY"`).
    FlipY,
}

/// Alpha premultiplication option for [`ImageBitmapData`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PremultiplyAlpha {
    /// Do not premultiply (`"none"`).
    None,
    /// Premultiply RGB channels by alpha (`"premultiply"`).
    Premultiply,
    /// Default storage format (`"default"`, straight RGBA8).
    #[default]
    Default,
}

/// Resize filter quality for [`ImageBitmapData`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ResizeQuality {
    /// Nearest-neighbor sampling (`"pixelated"`).
    Pixelated,
    /// Low-quality bilinear sampling (`"low"`, default).
    #[default]
    Low,
    /// Medium-quality bilinear sampling (`"medium"`).
    Medium,
    /// High-quality bilinear sampling (`"high"`).
    High,
}

impl ResizeQuality {
    /// Parse a WebIDL `ResizeQuality` string.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "pixelated" => Some(Self::Pixelated),
            "low" => Some(Self::Low),
            "medium" => Some(Self::Medium),
            "high" => Some(Self::High),
            _ => None,
        }
    }
}

/// Options for constructing an [`ImageBitmapData`] (matching `ImageBitmapOptions`
/// plus optional source crop rectangle `(sx, sy, sw, sh)`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ImageBitmapOptions {
    /// Optional source crop rectangle `(sx, sy, sw, sh)`.
    pub crop: Option<(i32, i32, i32, i32)>,
    /// Row orientation (`FromImage` or `FlipY`).
    pub orientation: ImageOrientation,
    /// Alpha premultiplication mode.
    pub premultiply_alpha: PremultiplyAlpha,
    /// Optional target resize width (preserves aspect ratio if height is `None`).
    pub resize_width: Option<u32>,
    /// Optional target resize height (preserves aspect ratio if width is `None`).
    pub resize_height: Option<u32>,
    /// Resampling filter quality.
    pub resize_quality: ResizeQuality,
}

/// Processed bitmap backing `ImageBitmap` creation (`createImageBitmap`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ImageBitmapData {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
    premultiplied: bool,
}

impl ImageBitmapData {
    /// Create an [`ImageBitmapData`] from straight-alpha RGBA8 bytes, applying
    /// crop, flipY, resize and premultiply options under `limits`.
    pub fn from_straight_rgba(
        width: u32,
        height: u32,
        pixels: &[u8],
        options: ImageBitmapOptions,
        limits: RasterLimits,
    ) -> Result<Self, CanvasError> {
        let src_bytes = checked_rgba_bytes(width, height)?;
        if width == 0 || height == 0 || pixels.len() != src_bytes {
            return Err(CanvasError::InvalidImageData);
        }

        // Step 1: Crop (or copy full image).
        let (crop_w, crop_h, mut buf) = if let Some((sx, sy, sw, sh)) = options.crop {
            if sw == 0 || sh == 0 {
                return Err(CanvasError::InvalidImageData);
            }
            let (start_x, cw) = normalize_i32_span(sx, sw);
            let (start_y, ch) = normalize_i32_span(sy, sh);
            let out_bytes = check_surface_budget(cw, ch, limits)?;
            let mut out = vec![0u8; out_bytes];
            for oy in 0..ch {
                let iy = start_y + i64::from(oy);
                if iy < 0 || iy >= i64::from(height) {
                    continue;
                }
                for ox in 0..cw {
                    let ix = start_x + i64::from(ox);
                    if ix < 0 || ix >= i64::from(width) {
                        continue;
                    }
                    let src_i = (iy as usize * width as usize + ix as usize) * 4;
                    let dst_i = (oy as usize * cw as usize + ox as usize) * 4;
                    out[dst_i..dst_i + 4].copy_from_slice(&pixels[src_i..src_i + 4]);
                }
            }
            (cw, ch, out)
        } else {
            check_surface_budget(width, height, limits)?;
            (width, height, pixels.to_vec())
        };

        // Step 2: Optional vertical flip.
        if options.orientation == ImageOrientation::FlipY {
            let row_bytes = crop_w as usize * 4;
            for y in 0..(crop_h as usize / 2) {
                let top = y * row_bytes;
                let bot = (crop_h as usize - 1 - y) * row_bytes;
                let (head, tail) = buf.split_at_mut(bot);
                head[top..top + row_bytes].swap_with_slice(&mut tail[..row_bytes]);
            }
        }

        // Step 3: Optional resize.
        let (final_w, final_h, mut final_buf) = match (options.resize_width, options.resize_height)
        {
            (None, None) => (crop_w, crop_h, buf),
            (Some(0), _) | (_, Some(0)) => return Err(CanvasError::InvalidImageData),
            (Some(rw), Some(rh)) => {
                let resized = resize_straight_rgba(
                    &buf,
                    crop_w,
                    crop_h,
                    rw,
                    rh,
                    options.resize_quality,
                    limits,
                )?;
                (rw, rh, resized)
            }
            (Some(rw), None) => {
                let rh =
                    ((f64::from(crop_h) * f64::from(rw) / f64::from(crop_w)).round() as u32).max(1);
                let resized = resize_straight_rgba(
                    &buf,
                    crop_w,
                    crop_h,
                    rw,
                    rh,
                    options.resize_quality,
                    limits,
                )?;
                (rw, rh, resized)
            }
            (None, Some(rh)) => {
                let rw =
                    ((f64::from(crop_w) * f64::from(rh) / f64::from(crop_h)).round() as u32).max(1);
                let resized = resize_straight_rgba(
                    &buf,
                    crop_w,
                    crop_h,
                    rw,
                    rh,
                    options.resize_quality,
                    limits,
                )?;
                (rw, rh, resized)
            }
        };

        // Step 4: Optional premultiplication.
        let premultiplied = options.premultiply_alpha == PremultiplyAlpha::Premultiply;
        if premultiplied {
            for p in final_buf.chunks_exact_mut(4) {
                let pm = premultiply_rgba(p[0], p[1], p[2], p[3]);
                p.copy_from_slice(&pm);
            }
        }

        Ok(Self {
            width: final_w,
            height: final_h,
            pixels: final_buf,
            premultiplied,
        })
    }

    /// Create an [`ImageBitmapData`] from a [`rustic_paint::Image`].
    pub fn from_image(
        image: &Image,
        options: ImageBitmapOptions,
        limits: RasterLimits,
    ) -> Result<Self, CanvasError> {
        Self::from_straight_rgba(
            image.width(),
            image.height(),
            image.pixels(),
            options,
            limits,
        )
    }

    /// Create an [`ImageBitmapData`] from a premultiplied [`Surface`].
    pub fn from_surface(
        surface: &Surface,
        options: ImageBitmapOptions,
        limits: RasterLimits,
    ) -> Result<Self, CanvasError> {
        let straight = unpremultiply_surface_pixels(surface, limits)?;
        Self::from_straight_rgba(
            surface.width(),
            surface.height(),
            &straight,
            options,
            limits,
        )
    }

    /// Bitmap width in pixels.
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// Bitmap height in pixels.
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Raw RGBA8 pixel buffer (premultiplied iff [`Self::is_premultiplied`]).
    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    /// Whether [`Self::pixels`] is premultiplied RGBA8.
    pub const fn is_premultiplied(&self) -> bool {
        self.premultiplied
    }

    /// Convert into a straight-alpha [`rustic_paint::Image`] ready for `draw_image`
    /// or `Resources::images`.
    pub fn to_paint_image(&self) -> Arc<Image> {
        let straight = if self.premultiplied {
            let mut out = Vec::with_capacity(self.pixels.len());
            for p in self.pixels.chunks_exact(4) {
                let c = unpremultiply([p[0], p[1], p[2], p[3]]);
                out.extend_from_slice(&[c.r, c.g, c.b, c.a]);
            }
            out
        } else {
            self.pixels.clone()
        };
        Arc::new(
            Image::new(self.width, self.height, straight)
                .expect("ImageBitmapData invariants guarantee valid positive dimensions"),
        )
    }
}

fn resize_straight_rgba(
    src: &[u8],
    sw: u32,
    sh: u32,
    dw: u32,
    dh: u32,
    quality: ResizeQuality,
    limits: RasterLimits,
) -> Result<Vec<u8>, CanvasError> {
    let out_bytes = check_surface_budget(dw, dh, limits)?;
    let mut out = vec![0u8; out_bytes];
    let (sw_u, sh_u) = (sw as usize, sh as usize);
    let (dw_u, dh_u) = (dw as usize, dh as usize);
    let sx_scale = f64::from(sw) / f64::from(dw);
    let sy_scale = f64::from(sh) / f64::from(dh);

    let texel_premul = |x: usize, y: usize| -> [f64; 4] {
        let i = (y * sw_u + x) * 4;
        let a = f64::from(src[i + 3]) / 255.0;
        [
            (f64::from(src[i]) / 255.0) * a,
            (f64::from(src[i + 1]) / 255.0) * a,
            (f64::from(src[i + 2]) / 255.0) * a,
            a,
        ]
    };

    for dy in 0..dh_u {
        let v = (dy as f64 + 0.5) * sy_scale;
        for dx in 0..dw_u {
            let u = (dx as f64 + 0.5) * sx_scale;
            let dst_i = (dy * dw_u + dx) * 4;
            if quality == ResizeQuality::Pixelated {
                let ix = (u.floor() as isize).clamp(0, (sw_u - 1) as isize) as usize;
                let iy = (v.floor() as isize).clamp(0, (sh_u - 1) as isize) as usize;
                let src_i = (iy * sw_u + ix) * 4;
                out[dst_i..dst_i + 4].copy_from_slice(&src[src_i..src_i + 4]);
            } else {
                let x = (u - 0.5).clamp(0.0, (sw_u - 1) as f64);
                let y = (v - 0.5).clamp(0.0, (sh_u - 1) as f64);
                let x0 = x.floor() as usize;
                let y0 = y.floor() as usize;
                let x1 = (x0 + 1).min(sw_u - 1);
                let y1 = (y0 + 1).min(sh_u - 1);
                let fx = x - x0 as f64;
                let fy = y - y0 as f64;
                let p00 = texel_premul(x0, y0);
                let p10 = texel_premul(x1, y0);
                let p01 = texel_premul(x0, y1);
                let p11 = texel_premul(x1, y1);
                let mut pm = [0.0; 4];
                for c in 0..4 {
                    let top = p00[c] + (p10[c] - p00[c]) * fx;
                    let bot = p01[c] + (p11[c] - p01[c]) * fx;
                    pm[c] = top + (bot - top) * fy;
                }
                let a_byte = (pm[3] * 255.0).round().clamp(0.0, 255.0) as u8;
                let r_byte = ((pm[0] * 255.0).round().clamp(0.0, 255.0) as u8).min(a_byte);
                let g_byte = ((pm[1] * 255.0).round().clamp(0.0, 255.0) as u8).min(a_byte);
                let b_byte = ((pm[2] * 255.0).round().clamp(0.0, 255.0) as u8).min(a_byte);
                let straight = unpremultiply([r_byte, g_byte, b_byte, a_byte]);
                out[dst_i..dst_i + 4]
                    .copy_from_slice(&[straight.r, straight.g, straight.b, straight.a]);
            }
        }
    }
    Ok(out)
}

pub(crate) enum PixelSource<'a> {
    StraightImage(&'a Image),
    PremulSurface(&'a Surface),
}

impl PixelSource<'_> {
    fn width(&self) -> u32 {
        match self {
            Self::StraightImage(img) => img.width(),
            Self::PremulSurface(s) => s.width(),
        }
    }

    fn height(&self) -> u32 {
        match self {
            Self::StraightImage(img) => img.height(),
            Self::PremulSurface(s) => s.height(),
        }
    }

    fn texel_premul(&self, x: usize, y: usize) -> [f64; 4] {
        let w = self.width() as usize;
        let i = (y * w + x) * 4;
        match self {
            Self::StraightImage(img) => {
                let p = img.pixels();
                let a = f64::from(p[i + 3]) / 255.0;
                [
                    (f64::from(p[i]) / 255.0) * a,
                    (f64::from(p[i + 1]) / 255.0) * a,
                    (f64::from(p[i + 2]) / 255.0) * a,
                    a,
                ]
            }
            Self::PremulSurface(s) => {
                let p = s.premultiplied();
                [
                    f64::from(p[i]) / 255.0,
                    f64::from(p[i + 1]) / 255.0,
                    f64::from(p[i + 2]) / 255.0,
                    f64::from(p[i + 3]) / 255.0,
                ]
            }
        }
    }

    fn sample(
        &self,
        u: f64,
        v: f64,
        clamp_x: (usize, usize),
        clamp_y: (usize, usize),
        smooth: bool,
    ) -> [f64; 4] {
        if !smooth {
            let ix = (u.floor() as isize).clamp(clamp_x.0 as isize, clamp_x.1 as isize) as usize;
            let iy = (v.floor() as isize).clamp(clamp_y.0 as isize, clamp_y.1 as isize) as usize;
            return self.texel_premul(ix, iy);
        }
        let x = (u - 0.5).clamp(clamp_x.0 as f64, clamp_x.1 as f64);
        let y = (v - 0.5).clamp(clamp_y.0 as f64, clamp_y.1 as f64);
        let x0 = x.floor() as usize;
        let y0 = y.floor() as usize;
        let x1 = (x0 + 1).min(clamp_x.1);
        let y1 = (y0 + 1).min(clamp_y.1);
        let fx = x - x0 as f64;
        let fy = y - y0 as f64;
        let p00 = self.texel_premul(x0, y0);
        let p10 = self.texel_premul(x1, y0);
        let p01 = self.texel_premul(x0, y1);
        let p11 = self.texel_premul(x1, y1);
        let mut out = [0.0; 4];
        for c in 0..4 {
            let top = p00[c] + (p10[c] - p00[c]) * fx;
            let bot = p01[c] + (p11[c] - p01[c]) * fx;
            out[c] = top + (bot - top) * fy;
        }
        out
    }
}

/// Clip a 1D source span `(s0, sw)` against `[0, limit]` and proportionally clip
/// the destination span `(d0, dw)`. Returns `None` when completely outside.
fn clip_span(s0: f64, sw: f64, d0: f64, dw: f64, limit: f64) -> Option<(f64, f64, f64, f64)> {
    if sw == 0.0 || dw == 0.0 || limit <= 0.0 {
        return None;
    }
    let (t_lo, t_hi) = if sw > 0.0 {
        ((0.0 - s0) / sw, (limit - s0) / sw)
    } else {
        ((limit - s0) / sw, (0.0 - s0) / sw)
    };
    let t0 = t_lo.max(0.0);
    let t1 = t_hi.min(1.0);
    if t0 >= t1 {
        return None;
    }
    let ns0 = s0 + t0 * sw;
    let ns1 = s0 + t1 * sw;
    let nd0 = d0 + t0 * dw;
    let nd1 = d0 + t1 * dw;
    Some((ns0, ns1 - ns0, nd0, nd1 - nd0))
}

/// Draw `source` from `src_rect = (sx, sy, sw, sh)` into `dst_rect = (dx, dy, dw, dh)`
/// under the full Canvas 2D pipeline (CTM, clip, globalAlpha, shadow, composite op).
pub(crate) fn draw_pixel_source(
    surface: &mut Surface,
    source: PixelSource<'_>,
    (sx, sy, sw, sh): (f64, f64, f64, f64),
    (dx, dy, dw, dh): (f64, f64, f64, f64),
    state: &DrawState,
    limits: RasterLimits,
) -> Result<(), CanvasError> {
    if !(sx.is_finite()
        && sy.is_finite()
        && sw.is_finite()
        && sh.is_finite()
        && dx.is_finite()
        && dy.is_finite()
        && dw.is_finite()
        && dh.is_finite())
    {
        return Ok(());
    }
    let img_w = f64::from(source.width());
    let img_h = f64::from(source.height());
    let Some(inv_ctm) = state.transform.inverse() else {
        return Ok(());
    };
    let clipped = clip_span(sx, sw, dx, dw, img_w).zip(clip_span(sy, sh, dy, dh, img_h));
    let Some(((csx, csw, cdx, cdw), (csy, csh, cdy, cdh))) = clipped else {
        if state.composite_op.is_unbounded() {
            composite_empty_unbounded(surface, state);
        }
        return Ok(());
    };

    let ctm = state.transform;
    let quad = vec![
        ctm.apply(cdx, cdy),
        ctm.apply(cdx + cdw, cdy),
        ctm.apply(cdx + cdw, cdy + cdh),
        ctm.apply(cdx, cdy + cdh),
    ];
    let polygons = [quad];
    let smooth = state.image_smoothing_enabled;
    let global_alpha = f64::from(state.global_alpha).clamp(0.0, 1.0);
    let op = state.composite_op;
    let cw = surface.width() as usize;
    let ch = surface.height() as usize;

    let max_ix = (source.width() - 1) as usize;
    let max_iy = (source.height() - 1) as usize;
    let smin_x = csx.min(csx + csw);
    let smax_x = csx.max(csx + csw);
    let smin_y = csy.min(csy + csh);
    let smax_y = csy.max(csy + csh);
    let clamp_x = (
        (smin_x.floor() as isize).clamp(0, max_ix as isize) as usize,
        ((smax_x.ceil() as isize) - 1).clamp(0, max_ix as isize) as usize,
    );
    let clamp_y = (
        (smin_y.floor() as isize).clamp(0, max_iy as isize) as usize,
        ((smax_y.ceil() as isize) - 1).clamp(0, max_iy as isize) as usize,
    );
    let clamp_x = (clamp_x.0.min(clamp_x.1), clamp_x.1);
    let clamp_y = (clamp_y.0.min(clamp_y.1), clamp_y.1);

    let sample_at = |px_c: f64, py_c: f64| -> [f64; 4] {
        let (ux, uy) = inv_ctm.apply(px_c, py_c);
        let tx = (ux - cdx) / cdw;
        let ty = (uy - cdy) / cdh;
        let su = csx + tx * csw;
        let sv = csy + ty * csh;
        source.sample(su, sv, clamp_x, clamp_y, smooth)
    };

    if state.has_shadow() {
        let sigma = (state.shadow_blur * 0.5).max(0.0);
        let reach = shadow_blur_reach(sigma) as f64;
        let ox = state.shadow_offset_x;
        let oy = state.shadow_offset_y;
        let shadow_limit = (
            (-ox - reach).min(0.0),
            (-oy - reach).min(0.0),
            (cw as f64 - ox + reach).max(cw as f64),
            (ch as f64 - oy + reach).max(ch as f64),
        );
        if let Some((bx, by, bw, bh)) = polygon_window(&polygons, shadow_limit) {
            let cover = rasterize_coverage(&polygons, (bx, by, bw, bh), FillRule::NonZero, limits)?;
            let mut alpha_buf = vec![0.0_f64; bw * bh];
            for row in 0..bh {
                let py_c = by + row as f64 + 0.5;
                for col in 0..bw {
                    let c = cover[row * bw + col];
                    if c > 0.0 {
                        let s = sample_at(bx + col as f64 + 0.5, py_c);
                        alpha_buf[row * bw + col] = (s[3] * c * global_alpha).clamp(0.0, 1.0);
                    }
                }
            }
            composite_shadow_from_alpha(surface, &alpha_buf, (bx, by, bw, bh), state, limits)?;
        } else if op.is_unbounded() {
            composite_empty_unbounded(surface, state);
        }
    }

    let Some((bx, by, bw, bh)) = polygon_window(&polygons, (0.0, 0.0, cw as f64, ch as f64)) else {
        if op.is_unbounded() {
            composite_empty_unbounded(surface, state);
        }
        return Ok(());
    };
    let cover = rasterize_coverage(&polygons, (bx, by, bw, bh), FillRule::NonZero, limits)?;
    let ox = bx as usize;
    let oy = by as usize;
    let clip_mask = state.clip_mask.as_deref();
    let pixels = surface.pixels_mut_internal();

    if !op.is_unbounded() {
        for row in 0..bh {
            let py = oy + row;
            let py_c = py as f64 + 0.5;
            for col in 0..bw {
                let c = cover[row * bw + col];
                if c <= 0.0 {
                    continue;
                }
                let px = ox + col;
                let idx = py * cw + px;
                let clip = clip_mask.map_or(1.0, |m| f64::from(m[idx]) / 255.0);
                if clip <= 0.0 {
                    continue;
                }
                let s = sample_at(px as f64 + 0.5, py_c);
                let f = c * global_alpha;
                write_composited(
                    &mut pixels[idx * 4..idx * 4 + 4],
                    op,
                    [s[0] * f, s[1] * f, s[2] * f, s[3] * f],
                    clip,
                );
            }
        }
    } else {
        for py in 0..ch {
            let py_c = py as f64 + 0.5;
            for px in 0..cw {
                let idx = py * cw + px;
                let clip = clip_mask.map_or(1.0, |m| f64::from(m[idx]) / 255.0);
                if clip <= 0.0 {
                    continue;
                }
                let src = if px >= ox && px < ox + bw && py >= oy && py < oy + bh {
                    let c = cover[(py - oy) * bw + (px - ox)];
                    if c > 0.0 {
                        let s = sample_at(px as f64 + 0.5, py_c);
                        let f = c * global_alpha;
                        [s[0] * f, s[1] * f, s[2] * f, s[3] * f]
                    } else {
                        [0.0; 4]
                    }
                } else {
                    [0.0; 4]
                };
                write_composited(&mut pixels[idx * 4..idx * 4 + 4], op, src, clip);
            }
        }
    }
    Ok(())
}

/// Read straight-alpha RGBA8 pixels from `surface` for `(sx, sy, sw, sh)`.
/// Out-of-bounds pixels are transparent black `[0, 0, 0, 0]`.
pub(crate) fn get_image_data_impl(
    surface: &Surface,
    sx: i32,
    sy: i32,
    sw: i32,
    sh: i32,
    limits: RasterLimits,
) -> Result<Vec<u8>, CanvasError> {
    if sw == 0 || sh == 0 {
        return Err(CanvasError::InvalidImageData);
    }
    let (start_x, w) = normalize_i32_span(sx, sw);
    let (start_y, h) = normalize_i32_span(sy, sh);
    let bytes = check_surface_budget(w, h, limits)?;
    let mut out = vec![0u8; bytes];
    let cw = i64::from(surface.width());
    let ch = i64::from(surface.height());
    for oy in 0..h {
        let cy = start_y + i64::from(oy);
        if cy < 0 || cy >= ch {
            continue;
        }
        for ox in 0..w {
            let cx = start_x + i64::from(ox);
            if cx < 0 || cx >= cw {
                continue;
            }
            if let Some(c) = surface.pixel(cx as u32, cy as u32) {
                let i = (oy as usize * w as usize + ox as usize) * 4;
                out[i] = c.r;
                out[i + 1] = c.g;
                out[i + 2] = c.b;
                out[i + 3] = c.a;
            }
        }
    }
    Ok(out)
}

/// Write straight-alpha RGBA8 `data` of dimensions `(sw, sh)` directly onto
/// `surface` at `(dx, dy)` (with optional dirty rect), bypassing CTM, clip,
/// alpha, compositing and shadows.
pub(crate) fn put_image_data_impl(
    surface: &mut Surface,
    data: &[u8],
    sw: u32,
    sh: u32,
    dx: i32,
    dy: i32,
    dirty: Option<(i32, i32, i32, i32)>,
) -> Result<(), CanvasError> {
    let expected = checked_rgba_bytes(sw, sh)?;
    if sw == 0 || sh == 0 || data.len() != expected {
        return Err(CanvasError::InvalidImageData);
    }
    let sw_i = i64::from(sw);
    let sh_i = i64::from(sh);
    let (rx0, ry0, rx1, ry1) = match dirty {
        None => (0i64, 0i64, sw_i, sh_i),
        Some((dirty_x, dirty_y, dirty_w, dirty_h)) => {
            let (x0, x1) = if dirty_w < 0 {
                (i64::from(dirty_x) + i64::from(dirty_w), i64::from(dirty_x))
            } else {
                (i64::from(dirty_x), i64::from(dirty_x) + i64::from(dirty_w))
            };
            let (y0, y1) = if dirty_h < 0 {
                (i64::from(dirty_y) + i64::from(dirty_h), i64::from(dirty_y))
            } else {
                (i64::from(dirty_y), i64::from(dirty_y) + i64::from(dirty_h))
            };
            (
                x0.clamp(0, sw_i),
                y0.clamp(0, sh_i),
                x1.clamp(0, sw_i),
                y1.clamp(0, sh_i),
            )
        }
    };
    if rx0 >= rx1 || ry0 >= ry1 {
        return Ok(());
    }

    let cw = i64::from(surface.width());
    let ch = i64::from(surface.height());
    let cw_u = surface.width() as usize;
    let sw_u = sw as usize;
    let dst_pixels = surface.pixels_mut_internal();
    for iy in ry0..ry1 {
        let ty = i64::from(dy) + iy;
        if ty < 0 || ty >= ch {
            continue;
        }
        for ix in rx0..rx1 {
            let tx = i64::from(dx) + ix;
            if tx < 0 || tx >= cw {
                continue;
            }
            let src_i = (iy as usize * sw_u + ix as usize) * 4;
            let dst_i = (ty as usize * cw_u + tx as usize) * 4;
            let pm = premultiply_rgba(
                data[src_i],
                data[src_i + 1],
                data[src_i + 2],
                data[src_i + 3],
            );
            dst_pixels[dst_i..dst_i + 4].copy_from_slice(&pm);
        }
    }
    Ok(())
}

/// A straight-alpha RGBA8 pixel buffer (`ImageData` in HTML Canvas 2D).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ImageData {
    width: u32,
    height: u32,
    data: Vec<u8>,
}

impl ImageData {
    /// Allocate a transparent `width × height` [`ImageData`] under `limits`.
    pub fn new(width: u32, height: u32, limits: RasterLimits) -> Result<Self, CanvasError> {
        if width == 0 || height == 0 {
            return Err(CanvasError::InvalidImageData);
        }
        let bytes = check_surface_budget(width, height, limits)?;
        Ok(Self {
            width,
            height,
            data: vec![0u8; bytes],
        })
    }

    /// Wrap an existing straight-alpha RGBA8 byte buffer after checking dimensions and budget.
    pub fn from_rgba(
        width: u32,
        height: u32,
        data: Vec<u8>,
        limits: RasterLimits,
    ) -> Result<Self, CanvasError> {
        if width == 0 || height == 0 {
            return Err(CanvasError::InvalidImageData);
        }
        let expected = check_surface_budget(width, height, limits)?;
        if data.len() != expected {
            return Err(CanvasError::InvalidImageData);
        }
        Ok(Self {
            width,
            height,
            data,
        })
    }

    /// Width in pixels (always positive).
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// Height in pixels (always positive).
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Straight-alpha RGBA8 pixel slice (`width * height * 4` bytes).
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// Mutable straight-alpha RGBA8 pixel slice (`width * height * 4` bytes).
    pub fn data_mut(&mut self) -> &mut [u8] {
        &mut self.data
    }

    /// Consume and return the underlying straight-alpha RGBA8 buffer.
    pub fn into_data(self) -> Vec<u8> {
        self.data
    }
}

/// Convert a straight-alpha RGBA8 buffer into premultiplied RGBA8 bytes.
/// Returns [`CanvasError::InvalidImageData`] if `straight.len()` is not a multiple of 4.
pub fn premultiply_rgba_bytes(straight: &[u8]) -> Result<Vec<u8>, CanvasError> {
    if straight.len() % 4 != 0 {
        return Err(CanvasError::InvalidImageData);
    }
    let mut out = Vec::with_capacity(straight.len());
    for p in straight.chunks_exact(4) {
        let pm = premultiply_rgba(p[0], p[1], p[2], p[3]);
        out.extend_from_slice(&pm);
    }
    Ok(out)
}

/// Convert a premultiplied RGBA8 buffer into straight-alpha RGBA8 bytes.
/// Returns [`CanvasError::InvalidImageData`] if `premultiplied.len()` is not a multiple of 4.
pub fn unpremultiply_rgba_bytes(premultiplied: &[u8]) -> Result<Vec<u8>, CanvasError> {
    if premultiplied.len() % 4 != 0 {
        return Err(CanvasError::InvalidImageData);
    }
    let mut out = Vec::with_capacity(premultiplied.len());
    for p in premultiplied.chunks_exact(4) {
        let c = unpremultiply([p[0], p[1], p[2], p[3]]);
        out.extend_from_slice(&[c.r, c.g, c.b, c.a]);
    }
    Ok(out)
}

pub(crate) fn get_image_data_struct(
    surface: Option<&Surface>,
    sx: i32,
    sy: i32,
    sw: i32,
    sh: i32,
    limits: RasterLimits,
) -> Result<ImageData, CanvasError> {
    if sw == 0 || sh == 0 {
        return Err(CanvasError::InvalidImageData);
    }
    let (_, w) = normalize_i32_span(sx, sw);
    let (_, h) = normalize_i32_span(sy, sh);
    let data = match surface {
        Some(s) => get_image_data_impl(s, sx, sy, sw, sh, limits)?,
        None => {
            let bytes = check_surface_budget(w, h, limits)?;
            vec![0u8; bytes]
        }
    };
    Ok(ImageData {
        width: w,
        height: h,
        data,
    })
}

pub(crate) fn unpremultiply_surface_pixels(
    surface: &Surface,
    limits: RasterLimits,
) -> Result<Vec<u8>, CanvasError> {
    let bytes = check_surface_budget(surface.width(), surface.height(), limits)?;
    let mut out = Vec::with_capacity(bytes);
    for p in surface.premultiplied().chunks_exact(4) {
        let c = unpremultiply([p[0], p[1], p[2], p[3]]);
        out.extend_from_slice(&[c.r, c.g, c.b, c.a]);
    }
    Ok(out)
}

fn normalize_i32_span(start: i32, extent: i32) -> (i64, u32) {
    if extent < 0 {
        (i64::from(start) + i64::from(extent), extent.unsigned_abs())
    } else {
        (i64::from(start), extent as u32)
    }
}

fn checked_rgba_bytes(width: u32, height: u32) -> Result<usize, CanvasError> {
    usize::try_from(width)
        .ok()
        .and_then(|w| w.checked_mul(usize::try_from(height).ok()?))
        .and_then(|n| n.checked_mul(4))
        .ok_or(CanvasError::SurfaceSize)
}

pub(crate) fn check_surface_budget(
    width: u32,
    height: u32,
    limits: RasterLimits,
) -> Result<usize, CanvasError> {
    let surface_limits = rustic_base::SurfaceLimits {
        max_width: limits.max_width,
        max_height: limits.max_height,
        max_bytes: limits.max_bytes,
    };
    rustic_base::SurfaceAllocation::check(width, height, 4, surface_limits)
        .map(|a| a.bytes())
        .map_err(|_| CanvasError::SurfaceSize)
}
