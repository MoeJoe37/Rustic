//! `rustic print`: lay a document out for print media, break it into
//! pages (CSS Fragmentation 3, `rustic_layout::paginate`) and write a PDF
//! with one image per page.
//!
//! The page box is `--page WxH` CSS pixels (default A4, 794x1123) with
//! `--margin PX` on every side (default 38, about 1 cm); the document lays
//! out in the page area between the margins, with `@media print` rules
//! applied. Each page is rasterized at `--scale` (default 2, 192 dpi) and
//! stored as an RGB image in a PDF 1.4 file. `@page` rules, text as PDF
//! text and vector output are TD-249.

use std::ffi::OsString;
use std::fmt::Write as _;
use std::path::Path;

use rustic_engine::Engine;

use crate::{EscapedText, USAGE, loader, renderer};

/// Parsed `print` arguments.
pub(crate) struct PrintArgs {
    pub(crate) output: OsString,
    pub(crate) page: (f64, f64),
    pub(crate) margin: f64,
    pub(crate) render: crate::RenderArgs,
}

/// Default page: A4 in CSS pixels (210 mm x 297 mm at 96 per inch).
const A4: (f64, f64) = (794.0, 1123.0);

pub(crate) fn parse_print_args(args: &[OsString]) -> Result<PrintArgs, String> {
    let (mut page, mut margin, mut scale) = (A4, 38.0, None);
    let mut rest = Vec::new();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.to_str() {
            Some("--") => {
                rest.push(arg.clone());
                rest.extend(iter.by_ref().cloned());
            }
            Some("--page") => {
                page = iter
                    .next()
                    .and_then(|v| v.to_str())
                    .and_then(|v| v.split_once('x'))
                    .and_then(|(w, h)| Some((w.parse::<u32>().ok()?, h.parse::<u32>().ok()?)))
                    .filter(|&(w, h)| (16..=16_384).contains(&w) && (16..=16_384).contains(&h))
                    .map(|(w, h)| (f64::from(w), f64::from(h)))
                    .ok_or("--page requires WxH with each side from 16 to 16384")?;
            }
            Some("--margin") => {
                margin = iter
                    .next()
                    .and_then(|v| v.to_str())
                    .and_then(|v| v.parse::<f64>().ok())
                    .filter(|m| m.is_finite() && *m >= 0.0)
                    .ok_or("--margin requires a number of CSS pixels")?;
            }
            Some("--scale") => {
                scale = Some(iter.next().cloned().ok_or("--scale requires a number")?);
            }
            Some("--viewport" | "--frames" | "--live" | "--find" | "--find-index") => {
                return Err(format!("{} is not a print option", arg.to_string_lossy()));
            }
            _ => rest.push(arg.clone()),
        }
    }
    let area = (page.0 - 2.0 * margin, page.1 - 2.0 * margin);
    if area.0 < 1.0 || area.1 < 1.0 {
        return Err("--margin leaves no page area".into());
    }
    let mut forwarded: Vec<OsString> = vec![
        "--viewport".into(),
        format!("{}x{}", area.0.floor(), area.1.floor()).into(),
        "--scale".into(),
        scale.unwrap_or_else(|| "2".into()),
    ];
    forwarded.extend(rest);
    let mut render = crate::parse_render_args(&forwarded)?;
    let output = render.output.take().ok_or("missing --output")?;
    render.limits.print = true;
    Ok(PrintArgs {
        output,
        page,
        margin,
        render,
    })
}

pub(crate) fn print_command(engine: &mut Engine, args: &[OsString]) -> u8 {
    let args = match parse_print_args(args) {
        Ok(args) => args,
        Err(message) => {
            eprintln!("rustic print: {message}\n\n{USAGE}");
            return 2;
        }
    };
    let (limits, view) = (args.render.limits, args.render.view);
    let pages = match crate::load(
        engine,
        "print",
        limits,
        &args.render.path,
        |parsed, path| loader::print_pages(parsed, path, limits, view),
    ) {
        Ok(pages) => pages,
        Err(code) => return code,
    };
    let pdf = match encode_pdf(
        &pages,
        args.page,
        args.margin,
        view.scale().get(),
        limits.max_dump_bytes,
    ) {
        Some(pdf) => pdf,
        None => {
            eprintln!("rustic print: the PDF would exceed --max-output-bytes");
            return 1;
        }
    };
    if let Err(error) = renderer::emit_file(&args.output, pdf) {
        eprintln!(
            "rustic print: {}: {error}",
            EscapedText(&Path::new(&args.output).to_string_lossy())
        );
        return 1;
    }
    0
}

/// A zlib stream of `data` in stored (uncompressed) deflate blocks.
fn zlib_stored(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + data.len() / 65_535 * 5 + 11);
    out.extend_from_slice(&[0x78, 0x01]);
    let mut chunks = data.chunks(65_535).peekable();
    if chunks.peek().is_none() {
        out.extend_from_slice(&[1, 0, 0, 0xFF, 0xFF]);
    }
    while let Some(chunk) = chunks.next() {
        out.push(u8::from(chunks.peek().is_none()));
        let len = chunk.len() as u16;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(chunk);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for chunk in data.chunks(5_552) {
        for &byte in chunk {
            a += u32::from(byte);
            b += a;
        }
        a %= 65_521;
        b %= 65_521;
    }
    out.extend_from_slice(&((b << 16) | a).to_be_bytes());
    out
}

/// A PDF 1.4 file with one page per surface: each page is `page` CSS
/// pixels (3/4 point each) with the surface drawn `margin` from its top
/// left at `scale` device pixels per CSS pixel. `None` past `max_bytes`.
pub(crate) fn encode_pdf(
    pages: &[rustic_raster::Surface],
    page: (f64, f64),
    margin: f64,
    scale: f64,
    max_bytes: usize,
) -> Option<Vec<u8>> {
    let pt = |px: f64| px * 0.75;
    let mut out: Vec<u8> = b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n".to_vec();
    let mut offsets: Vec<usize> = Vec::new();
    let object = |out: &mut Vec<u8>, offsets: &mut Vec<usize>, body: &[u8]| {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", offsets.len()).as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    };
    // Objects: 1 catalog, 2 pages, then per page: page, content, image.
    let kids: String = (0..pages.len())
        .map(|k| format!("{} 0 R", 3 + 3 * k))
        .collect::<Vec<_>>()
        .join(" ");
    object(&mut out, &mut offsets, b"<< /Type /Catalog /Pages 2 0 R >>");
    object(
        &mut out,
        &mut offsets,
        format!("<< /Type /Pages /Kids [{kids}] /Count {} >>", pages.len()).as_bytes(),
    );
    for (k, surface) in pages.iter().enumerate() {
        // Object 3 + 3k is the page itself.
        let (content_obj, image_obj) = (4 + 3 * k, 5 + 3 * k);
        let (w, h) = (surface.width(), surface.height());
        let (draw_w, draw_h) = (pt(f64::from(w) / scale), pt(f64::from(h) / scale));
        let (x, y) = (pt(margin), pt(page.1 - margin) - draw_h);
        object(
            &mut out,
            &mut offsets,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {:.2} {:.2}] \
                 /Resources << /XObject << /P{k} {image_obj} 0 R >> >> /Contents {content_obj} 0 R >>",
                pt(page.0),
                pt(page.1)
            )
            .as_bytes(),
        );
        let mut content = String::new();
        let _ = write!(
            content,
            "q {draw_w:.3} 0 0 {draw_h:.3} {x:.3} {y:.3} cm /P{k} Do Q"
        );
        object(
            &mut out,
            &mut offsets,
            format!(
                "<< /Length {} >>\nstream\n{content}\nendstream",
                content.len()
            )
            .as_bytes(),
        );
        // Premultiplied RGBA over white, as RGB.
        let mut rgb = Vec::with_capacity(w as usize * h as usize * 3);
        for pixel in surface.premultiplied().chunks_exact(4) {
            let white = 255 - u16::from(pixel[3]);
            for &c in &pixel[..3] {
                rgb.push((u16::from(c) + white).min(255) as u8);
            }
        }
        if rgb.len() > max_bytes {
            return None;
        }
        let data = zlib_stored(&rgb);
        let mut body = format!(
            "<< /Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceRGB \
             /BitsPerComponent 8 /Filter /FlateDecode /Length {} >>\nstream\n",
            data.len()
        )
        .into_bytes();
        body.extend_from_slice(&data);
        body.extend_from_slice(b"\nendstream");
        object(&mut out, &mut offsets, &body);
        if out.len() > max_bytes {
            return None;
        }
    }
    let xref = out.len();
    out.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1).as_bytes(),
    );
    for offset in &offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            offsets.len() + 1
        )
        .as_bytes(),
    );
    (out.len() <= max_bytes).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_zlib_round_trips_through_its_framing() {
        let data: Vec<u8> = (0..70_000u32).map(|i| (i % 251) as u8).collect();
        let z = zlib_stored(&data);
        assert_eq!(&z[..2], &[0x78, 0x01]);
        // Two blocks: 65,535 then 4,465 bytes.
        assert_eq!(z[2], 0);
        assert_eq!(u16::from_le_bytes([z[3], z[4]]), 65_535);
        let second = 2 + 5 + 65_535;
        assert_eq!(z[second], 1);
        assert_eq!(u16::from_le_bytes([z[second + 1], z[second + 2]]), 4_465);
        assert_eq!(z.len(), 2 + 5 + 65_535 + 5 + 4_465 + 4);
        assert_eq!(
            zlib_stored(&[]),
            [0x78, 0x01, 1, 0, 0, 0xFF, 0xFF, 0, 0, 0, 1]
        );
    }

    #[test]
    fn pdf_has_one_page_object_per_surface_and_a_valid_xref() {
        let surface = rustic_raster::Surface::from_premultiplied(
            2,
            2,
            vec![255; 16],
            rustic_raster::RasterLimits::default(),
        )
        .unwrap();
        let pdf = encode_pdf(
            &[surface.clone(), surface],
            (100.0, 200.0),
            10.0,
            1.0,
            1 << 20,
        )
        .unwrap();
        let text = String::from_utf8_lossy(&pdf);
        assert!(text.starts_with("%PDF-1.4"));
        assert_eq!(text.matches("/Type /Page ").count(), 2);
        assert!(text.contains("/Count 2"));
        assert!(text.contains("/MediaBox [0 0 75.00 150.00]"));
        // Offsets are in bytes: the image data is binary.
        let find = |needle: &[u8]| {
            pdf.windows(needle.len())
                .rposition(|w| w == needle)
                .unwrap()
        };
        let tail = &pdf[find(b"startxref\n") + 10..];
        let start: usize =
            std::str::from_utf8(&tail[..tail.iter().position(|&b| b == b'\n').unwrap()])
                .unwrap()
                .parse()
                .unwrap();
        assert!(pdf[start..].starts_with(b"xref\n0 9\n"));
        // Every xref offset points at its object.
        let table = std::str::from_utf8(&pdf[start..]).unwrap();
        for (n, line) in table.lines().skip(3).take(8).enumerate() {
            let offset: usize = line[..10].parse().unwrap();
            assert!(
                pdf[offset..].starts_with(format!("{} 0 obj", n + 1).as_bytes()),
                "{n}"
            );
        }
        assert!(encode_pdf(&[], (100.0, 200.0), 10.0, 1.0, 10).is_none());
    }
}
