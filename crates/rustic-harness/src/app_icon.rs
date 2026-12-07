//! Rustic application icon (`ui.app_icon`): vector SVG mark, deterministic
//! multi-resolution RGBA rasterizer (for X11 `_NET_WM_ICON`, Wayland/macOS/
//! Windows window icons), Windows `.ico` encoder, and Linux `.desktop` entry.

/// Canonical Rustic brand vector icon (256x256 viewBox).
pub const APP_ICON_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 256 256" width="256" height="256" role="img" aria-label="Rustic Browser">
  <defs>
    <linearGradient id="rustic-bg" x1="0%" y1="0%" x2="100%" y2="100%">
      <stop offset="0%" stop-color="#f07a32"/>
      <stop offset="55%" stop-color="#c94a1c"/>
      <stop offset="100%" stop-color="#7c2812"/>
    </linearGradient>
    <linearGradient id="rustic-ring" x1="0%" y1="0%" x2="100%" y2="100%">
      <stop offset="0%" stop-color="#fff4e6"/>
      <stop offset="100%" stop-color="#ffd2a6"/>
    </linearGradient>
  </defs>
  <rect x="12" y="12" width="232" height="232" rx="52" fill="url(#rustic-bg)"/>
  <circle cx="128" cy="128" r="76" fill="none" stroke="url(#rustic-ring)" stroke-width="18"/>
  <polygon points="128,62 152,128 128,194 104,128" fill="#fff8f0"/>
  <polygon points="128,62 152,128 128,128" fill="#ffbe76"/>
  <circle cx="128" cy="128" r="14" fill="#7c2812"/>
</svg>
"##;

/// Linux XDG desktop entry template referencing the Rustic icon.
pub const DESKTOP_ENTRY: &str = "[Desktop Entry]\n\
Version=1.0\n\
Type=Application\n\
Name=Rustic\n\
GenericName=Web Browser\n\
Comment=Original Rust web browser engine\n\
Exec=rustic view %U\n\
Icon=rustic\n\
Terminal=false\n\
Categories=Network;WebBrowser;\n\
MimeType=text/html;text/xml;application/xhtml+xml;application/pdf;x-scheme-handler/http;x-scheme-handler/https;\n\
StartupWMClass=rustic\n";

/// Standard multi-resolution icon sizes for desktop & installer bundles.
pub const STANDARD_ICON_SIZES: &[u32] = &[16, 32, 48, 64, 128, 256];

/// A rasterized RGBA8888 application icon bitmap.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AppIconRgba {
    /// Width and height in pixels (`size x size`).
    pub size: u32,
    /// Straight RGBA8888 pixel buffer (`size * size * 4` bytes).
    pub rgba: Vec<u8>,
}

/// Deterministically rasterize Rustic's compass-badge icon at `size x size`
/// pixels (clamped to `1..=512`).
pub fn render_app_icon_rgba(size: u32) -> AppIconRgba {
    let size = size.clamp(1, 512);
    let mut rgba = vec![0u8; (size as usize) * (size as usize) * 4];
    let s = f64::from(size);
    let half = s * 0.5;
    let corner_r = s * (52.0 / 256.0);
    let margin = s * (12.0 / 256.0);
    let inner_min = margin;
    let inner_max = s - margin;

    for y in 0..size {
        for x in 0..size {
            let px = f64::from(x) + 0.5;
            let py = f64::from(y) + 0.5;
            let idx = ((y as usize) * (size as usize) + (x as usize)) * 4;

            // Rounded square SDF for badge background.
            let qx = (px - half).abs() - ((inner_max - inner_min) * 0.5 - corner_r);
            let qy = (py - half).abs() - ((inner_max - inner_min) * 0.5 - corner_r);
            let dist_badge = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - corner_r;
            if dist_badge > 0.5 {
                continue;
            }
            let alpha = (0.5 - dist_badge).clamp(0.0, 1.0);

            // Diagonal gradient from #f07a32 to #7c2812.
            let t = ((px + py) / (2.0 * s)).clamp(0.0, 1.0);
            let mut r = lerp(240.0, 124.0, t);
            let mut g = lerp(122.0, 40.0, t);
            let mut b = lerp(50.0, 18.0, t);

            // Compass ring at radius 76/256 with stroke width 18/256.
            let dx = px - half;
            let dy = py - half;
            let rad = dx.hypot(dy);
            let ring_r = s * (76.0 / 256.0);
            let ring_half_w = s * (9.0 / 256.0);
            if (rad - ring_r).abs() <= ring_half_w {
                r = lerp(255.0, 255.0, t);
                g = lerp(244.0, 210.0, t);
                b = lerp(230.0, 166.0, t);
            }

            // Diamond compass needle (|dx|/24 + |dy|/66 <= 1).
            let nx = dx.abs() / (s * (24.0 / 256.0));
            let ny = dy.abs() / (s * (66.0 / 256.0));
            if nx + ny <= 1.0 {
                if dy < 0.0 && dx >= 0.0 {
                    r = 255.0;
                    g = 190.0;
                    b = 118.0;
                } else {
                    r = 255.0;
                    g = 248.0;
                    b = 240.0;
                }
            }

            // Center pivot dot (radius 14/256).
            if rad <= s * (14.0 / 256.0) {
                r = 124.0;
                g = 40.0;
                b = 18.0;
            }

            rgba[idx] = r.round().clamp(0.0, 255.0) as u8;
            rgba[idx + 1] = g.round().clamp(0.0, 255.0) as u8;
            rgba[idx + 2] = b.round().clamp(0.0, 255.0) as u8;
            rgba[idx + 3] = (alpha * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }

    AppIconRgba { size, rgba }
}

/// Encode the icon in X11 `_NET_WM_ICON` format (`[width, height, ARGB32...]`).
pub fn encode_net_wm_icon(icon: &AppIconRgba) -> Vec<u32> {
    let mut out = Vec::with_capacity(2 + (icon.size as usize) * (icon.size as usize));
    out.push(icon.size);
    out.push(icon.size);
    for px in icon.rgba.chunks_exact(4) {
        let argb = (u32::from(px[3]) << 24)
            | (u32::from(px[0]) << 16)
            | (u32::from(px[1]) << 8)
            | u32::from(px[2]);
        out.push(argb);
    }
    out
}

/// Encode a multi-resolution Windows `.ico` file containing 32-bit BGRA DIB
/// bitmaps for each requested size (`1..=256`).
pub fn encode_windows_ico(sizes: &[u32]) -> Vec<u8> {
    let valid_sizes: Vec<u32> = sizes
        .iter()
        .copied()
        .filter(|&s| (1..=256).contains(&s))
        .collect();
    let count = valid_sizes.len() as u16;
    let mut out = Vec::new();
    // ICONDIR header (6 bytes)
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());

    let mut payloads: Vec<(u32, Vec<u8>)> = Vec::with_capacity(valid_sizes.len());
    for &sz in &valid_sizes {
        let icon = render_app_icon_rgba(sz);
        let dib = encode_dib_bmp(&icon);
        payloads.push((sz, dib));
    }

    let mut offset = 6u32 + u32::from(count) * 16;
    for (sz, dib) in &payloads {
        let dim = if *sz == 256 { 0u8 } else { *sz as u8 };
        out.push(dim); // width
        out.push(dim); // height
        out.push(0); // palette
        out.push(0); // reserved
        out.extend_from_slice(&1u16.to_le_bytes()); // color planes
        out.extend_from_slice(&32u16.to_le_bytes()); // bpp
        out.extend_from_slice(&(dib.len() as u32).to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset = offset.saturating_add(dib.len() as u32);
    }
    for (_, dib) in payloads {
        out.extend_from_slice(&dib);
    }
    out
}

fn encode_dib_bmp(icon: &AppIconRgba) -> Vec<u8> {
    let s = icon.size;
    let mask_row_bytes = ((s as usize).div_ceil(32)) * 4;
    let xor_size = (s as usize) * (s as usize) * 4;
    let and_size = mask_row_bytes * (s as usize);
    let mut dib = Vec::with_capacity(40 + xor_size + and_size);
    // BITMAPINFOHEADER (40 bytes); height is 2*s for XOR+AND masks.
    dib.extend_from_slice(&40u32.to_le_bytes());
    dib.extend_from_slice(&(s as i32).to_le_bytes());
    dib.extend_from_slice(&((s * 2) as i32).to_le_bytes());
    dib.extend_from_slice(&1u16.to_le_bytes());
    dib.extend_from_slice(&32u16.to_le_bytes());
    dib.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    dib.extend_from_slice(&((xor_size + and_size) as u32).to_le_bytes());
    dib.extend_from_slice(&[0u8; 16]);
    // Bottom-up BGRA rows
    for y in (0..s as usize).rev() {
        let row_start = y * (s as usize) * 4;
        for x in 0..s as usize {
            let p = row_start + x * 4;
            dib.push(icon.rgba[p + 2]); // B
            dib.push(icon.rgba[p + 1]); // G
            dib.push(icon.rgba[p]); // R
            dib.push(icon.rgba[p + 3]); // A
        }
    }
    // AND mask (all 0 = rely on alpha channel)
    dib.resize(dib.len() + and_size, 0);
    dib
}

fn lerp(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}
