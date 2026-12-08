//! Integration tests for `rustic_codecs::pdf` (P2 `features.pdf`).

use std::fmt::Write as _;

use rustic_base::CancellationToken;
use rustic_codecs::pdf::{PdfDocument, PdfError, PdfLimits, PdfRgb, sniff_pdf};

/// Minimal safe-Rust RFC 1950 zlib encoder using stored DEFLATE blocks (for
/// building real `/Filter /FlateDecode` PDF test streams with zero external
/// dependencies).
fn zlib_store(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 16);
    // CMF=0x78 (deflate, 32K window), FLG=0x01 (check bits: 0x7801 % 31 == 0).
    out.push(0x78);
    out.push(0x01);
    let mut pos = 0usize;
    loop {
        let remaining = data.len() - pos;
        let chunk_len = remaining.min(65_535);
        let is_final = pos + chunk_len == data.len();
        out.push(u8::from(is_final));
        let len = chunk_len as u16;
        let nlen = !len;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&nlen.to_le_bytes());
        out.extend_from_slice(&data[pos..pos + chunk_len]);
        pos += chunk_len;
        if is_final {
            break;
        }
    }
    // Adler-32 trailer.
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in data {
        a = (a + u32::from(byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    out.extend_from_slice(&((b << 16) | a).to_be_bytes());
    out
}

/// Build a valid PDF 1.4 file with an xref table from raw `(obj_num, body)` pairs.
fn assemble_pdf(objects: &[(u32, Vec<u8>)], root_id: u32, info_id: Option<u32>) -> Vec<u8> {
    let mut pdf = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");
    let max_id = objects.iter().map(|(id, _)| *id).max().unwrap_or(0);
    let mut offsets = vec![0usize; (max_id + 1) as usize];
    for (id, body) in objects {
        offsets[*id as usize] = pdf.len();
        write_bytes(&mut pdf, format!("{id} 0 obj\n").as_bytes());
        pdf.extend_from_slice(body);
        pdf.extend_from_slice(b"\nendobj\n");
    }
    let xref_offset = pdf.len();
    let mut xref = String::new();
    let _ = writeln!(xref, "xref");
    let _ = writeln!(xref, "0 {}", max_id + 1);
    let _ = writeln!(xref, "0000000000 65535 f ");
    for id in 1..=max_id {
        let off = offsets[id as usize];
        if off > 0 {
            let _ = writeln!(xref, "{off:010} 00000 n ");
        } else {
            let _ = writeln!(xref, "0000000000 65535 f ");
        }
    }
    pdf.extend_from_slice(xref.as_bytes());
    let mut trailer = format!("trailer\n<< /Size {} /Root {root_id} 0 R", max_id + 1);
    if let Some(info) = info_id {
        let _ = write!(trailer, " /Info {info} 0 R");
    }
    let _ = write!(trailer, " >>\nstartxref\n{xref_offset}\n%%EOF\n");
    pdf.extend_from_slice(trailer.as_bytes());
    pdf
}

fn write_bytes(dst: &mut Vec<u8>, src: &[u8]) {
    dst.extend_from_slice(src);
}

#[test]
fn parses_multipage_flate_pdf_with_metadata_outlines_vectors_and_search() {
    let page1_stream = b"q 0.2 0.4 0.8 rg 36 700 200 40 re f Q \
        0 0 0 RG 2 w 36 680 m 540 680 l S \
        BT /F1 18 Tf 72 720 Td (Rustic Browser PDF Guide) Tj \
        0 -24 Td /F1 12 Tf [(Safe ) -200 (Rust ) (Renderer)] TJ ET";
    let compressed_p1 = zlib_store(page1_stream);
    let mut obj4 = format!(
        "<< /Length {} /Filter /FlateDecode >>\nstream\n",
        compressed_p1.len()
    )
    .into_bytes();
    obj4.extend_from_slice(&compressed_p1);
    obj4.extend_from_slice(b"\nendstream");

    let page2_stream = b"BT /F1 14 Tf 1 0 0 1 72 700 Tm (Chapter 2: Post-Quantum TLS) Tj \
        16 TL T* (ML-KEM-768 hybrid key exchange.) Tj ET";
    // Encode page 2 stream with ASCIIHexDecode to exercise filter diversity.
    let hex_p2: String = page2_stream.iter().map(|b| format!("{b:02X}")).collect();
    let obj6 = format!(
        "<< /Length {} /Filter /ASCIIHexDecode >>\nstream\n{hex_p2}>\nendstream",
        hex_p2.len() + 1
    )
    .into_bytes();

    // UTF-16BE title in /Info: "Rustic Manual"
    let utf16_title: String = "Rustic Manual"
        .encode_utf16()
        .map(|u| format!("{u:04X}"))
        .collect();

    let objects = vec![
        (
            1,
            b"<< /Type /Catalog /Pages 2 0 R /Outlines 8 0 R >>".to_vec(),
        ),
        (
            2,
            b"<< /Type /Pages /Kids [3 0 R 5 0 R] /Count 2 /MediaBox [0 0 612 792] >>".to_vec(),
        ),
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R >>".to_vec(),
        ),
        (4, obj4),
        (
            5,
            b"<< /Type /Page /Parent 2 0 R /Rotate 90 /Contents 6 0 R >>".to_vec(),
        ),
        (6, obj6),
        (
            7,
            format!("<< /Title <FEFF{utf16_title}> /Author (Rustic Team) >>").into_bytes(),
        ),
        (
            8,
            b"<< /Type /Outlines /First 9 0 R /Last 10 0 R >>".to_vec(),
        ),
        (
            9,
            b"<< /Title (Overview) /Parent 8 0 R /Next 10 0 R /Dest [3 0 R /Fit] >>".to_vec(),
        ),
        (
            10,
            b"<< /Title (Post-Quantum TLS) /Parent 8 0 R /Prev 9 0 R /Dest [5 0 R /Fit] >>"
                .to_vec(),
        ),
    ];

    let bytes = assemble_pdf(&objects, 1, Some(7));
    assert!(sniff_pdf(&bytes));

    let doc = PdfDocument::parse(&bytes, PdfLimits::default(), &CancellationToken::default())
        .expect("parse valid multipage PDF");

    assert_eq!(doc.version, (1, 4));
    assert_eq!(doc.metadata.title.as_deref(), Some("Rustic Manual"));
    assert_eq!(doc.metadata.author.as_deref(), Some("Rustic Team"));
    assert_eq!(doc.page_count(), 2);

    // Page 1: vector rect, line, and FlateDecode text runs.
    let p1 = &doc.pages[0];
    assert_eq!(p1.width, 612.0);
    assert_eq!(p1.height, 792.0);
    assert_eq!(p1.rotation, 0);
    assert_eq!(p1.rects.len(), 1);
    assert_eq!(
        p1.rects[0].fill,
        Some(PdfRgb {
            r: 51,
            g: 102,
            b: 204
        })
    );
    assert_eq!(p1.lines.len(), 1);
    assert!(p1.plain_text().contains("Rustic Browser PDF Guide"));
    assert!(p1.plain_text().contains("Safe"));
    assert!(p1.plain_text().contains("Renderer"));

    // Page 2: rotated 90 degrees, ASCIIHexDecode text.
    let p2 = &doc.pages[1];
    assert_eq!(p2.rotation, 90);
    assert!(p2.plain_text().contains("Post-Quantum TLS"));
    assert!(p2.plain_text().contains("ML-KEM-768"));

    // Outlines resolved to exact page indices.
    assert_eq!(doc.outlines.len(), 2);
    assert_eq!(doc.outlines[0].title, "Overview");
    assert_eq!(doc.outlines[0].page_index, Some(0));
    assert_eq!(doc.outlines[1].title, "Post-Quantum TLS");
    assert_eq!(doc.outlines[1].page_index, Some(1));

    // Case-insensitive search across pages.
    let hits = doc.search("ml-kem");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].page_index, 1);
}

#[test]
fn rejects_hostile_encrypted_cyclic_and_oversized_pdfs_safely() {
    let cancel = CancellationToken::default();

    // Invalid header.
    assert_eq!(
        PdfDocument::parse(b"<html>not a pdf</html>", PdfLimits::default(), &cancel),
        Err(PdfError::InvalidHeader)
    );

    // Input limit.
    let tiny_limits = PdfLimits {
        max_input_bytes: 16,
        ..PdfLimits::default()
    };
    assert_eq!(
        PdfDocument::parse(b"%PDF-1.7\n0123456789abcdef", tiny_limits, &cancel),
        Err(PdfError::InputLimit)
    );

    // Encrypted trailer rejected explicitly.
    let encrypted = b"%PDF-1.4\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n\
        2 0 obj\n<< /Type /Pages /Kids [] /Count 0 >>\nendobj\n\
        trailer\n<< /Root 1 0 R /Encrypt << /Filter /Standard >> >>\n%%EOF\n";
    assert_eq!(
        PdfDocument::parse(encrypted, PdfLimits::default(), &cancel),
        Err(PdfError::UnsupportedEncryption)
    );

    // Cyclic page tree detected without stack overflow.
    let cyclic = assemble_pdf(
        &[
            (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
            (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
            (3, b"<< /Type /Pages /Kids [2 0 R] /Count 1 >>".to_vec()),
        ],
        1,
        None,
    );
    assert_eq!(
        PdfDocument::parse(&cyclic, PdfLimits::default(), &cancel),
        Err(PdfError::CycleDetected)
    );

    // Page limit enforced.
    let two_pages = assemble_pdf(
        &[
            (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
            (
                2,
                b"<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_vec(),
            ),
            (3, b"<< /Type /Page /Parent 2 0 R >>".to_vec()),
            (4, b"<< /Type /Page /Parent 2 0 R >>".to_vec()),
        ],
        1,
        None,
    );
    let one_page_limit = PdfLimits {
        max_pages: 1,
        ..PdfLimits::default()
    };
    assert_eq!(
        PdfDocument::parse(&two_pages, one_page_limit, &cancel),
        Err(PdfError::PageLimit)
    );

    // Cooperative cancellation.
    let cancelled = CancellationToken::default();
    cancelled.cancel();
    assert_eq!(
        PdfDocument::parse(&two_pages, PdfLimits::default(), &cancelled),
        Err(PdfError::Cancelled)
    );
}
