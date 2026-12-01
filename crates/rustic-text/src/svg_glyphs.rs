//! SVG glyphs (OpenType `SVG ` table): which SVG document draws a glyph and
//! the document's text, gzip-decoded when compressed. Parsing and painting
//! the document is `rustic-paint`'s work.

use skrifa::FontRef;
use skrifa::raw::TableProvider;

use crate::error::{FontError, Tag};
use crate::face::{Face, GlyphId};

/// Largest decoded SVG document read, in bytes.
pub const MAX_SVG_DOCUMENT_BYTES: usize = 8 << 20;

fn bad(reason: &'static str) -> FontError {
    FontError::Invalid {
        table: Tag(*b"SVG "),
        reason,
    }
}

/// The DEFLATE payload of a gzip member (RFC 1952 §2.3), header skipped.
fn gzip_payload(data: &[u8]) -> Option<&[u8]> {
    let header = data.get(..10)?;
    if header[0] != 0x1f || header[1] != 0x8b || header[2] != 8 {
        return None;
    }
    let flags = header[3];
    let mut at = 10usize;
    if flags & 0x04 != 0 {
        let len = data.get(at..at + 2)?;
        at += 2 + usize::from(u16::from_le_bytes([len[0], len[1]]));
    }
    for bit in [0x08, 0x10] {
        if flags & bit != 0 {
            at += data.get(at..)?.iter().position(|&b| b == 0)? + 1;
        }
    }
    if flags & 0x02 != 0 {
        at += 2;
    }
    data.get(at..)
}

impl Face {
    /// The index of the `SVG ` document record that covers `glyph`, if
    /// the face has one: the key for [`Face::svg_document`].
    pub fn svg_glyph_document(&self, glyph: GlyphId) -> Option<usize> {
        let font = FontRef::new(self.bytes()).ok()?;
        let list = font.svg().ok()?.svg_document_list().ok()?;
        let records = list.document_records();
        // Records are sorted and do not overlap.
        let i = records.partition_point(|r| r.end_glyph_id().to_u16() < glyph.0);
        records
            .get(i)
            .filter(|r| r.start_glyph_id().to_u16() <= glyph.0)
            .map(|_| i)
    }

    /// Whether `glyph` has an SVG representation.
    pub fn has_svg_glyph(&self, glyph: GlyphId) -> bool {
        self.svg_glyph_document(glyph).is_some()
    }

    /// The text of SVG document `index` (gzip-decoded), at most
    /// [`MAX_SVG_DOCUMENT_BYTES`].
    pub fn svg_document(&self, index: usize) -> Result<Vec<u8>, FontError> {
        let font = FontRef::new(self.bytes()).map_err(|_| bad("unreadable font"))?;
        let list = font
            .svg()
            .and_then(|svg| svg.svg_document_list())
            .map_err(|_| bad("unreadable document list"))?;
        let record = list
            .document_records()
            .get(index)
            .ok_or(bad("no such document"))?;
        let start = record.svg_doc_offset() as usize;
        let end = start
            .checked_add(record.svg_doc_length() as usize)
            .ok_or(bad("document out of bounds"))?;
        let data = list
            .offset_data()
            .as_bytes()
            .get(start..end)
            .ok_or(bad("document out of bounds"))?;
        if data.starts_with(&[0x1f, 0x8b]) {
            let payload = gzip_payload(data).ok_or(bad("invalid gzip header"))?;
            return rustic_codecs::inflate(
                payload,
                MAX_SVG_DOCUMENT_BYTES,
                &rustic_base::CancellationToken::default(),
            )
            .map_err(|_| bad("invalid compressed document"));
        }
        if data.len() > MAX_SVG_DOCUMENT_BYTES {
            return Err(bad("document too large"));
        }
        Ok(data.to_vec())
    }
}
