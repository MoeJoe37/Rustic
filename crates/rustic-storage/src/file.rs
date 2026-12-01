//! Versioned profile files, replaced atomically.
//!
//! Layout: the 8-byte magic `RUSTICPF`, the format version (`u32` little
//! endian), the payload length (`u64`), the payload, then a CRC-32 (IEEE)
//! of everything before it. A writer creates `<name>.tmp`, syncs it, renames
//! it over `<name>` and syncs the directory, so a crash leaves the old file
//! or the new one, never a mix. The checksum detects torn or edited files;
//! it is not a security boundary: the profile directory belongs to the user.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;

const MAGIC: &[u8; 8] = b"RUSTICPF";
const HEADER_BYTES: usize = 8 + 4 + 8;
const TRAILER_BYTES: usize = 4;

/// The format version this build writes. Files with a newer version are
/// refused untouched; older versions are migrated when one exists (none
/// does yet).
pub const FORMAT_VERSION: u32 = 1;

/// Why a profile file could not be used.
#[derive(Debug)]
pub enum FileError {
    /// Reading or writing failed.
    Io(io::Error),
    /// The file is larger than the profile's quotas allow.
    TooLarge,
    /// The magic, length or checksum is wrong, or the payload is malformed.
    Corrupt,
    /// A newer build wrote this file.
    NewerVersion(u32),
}

impl fmt::Display for FileError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "profile file I/O failed: {error}"),
            Self::TooLarge => formatter.write_str("profile file is larger than its quota"),
            Self::Corrupt => formatter.write_str("profile file is corrupt"),
            Self::NewerVersion(version) => write!(
                formatter,
                "profile file has format version {version}, newer than {FORMAT_VERSION}"
            ),
        }
    }
}

impl std::error::Error for FileError {}

const fn crc_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut index = 0;
    while index < 256 {
        let mut value = index as u32;
        let mut bit = 0;
        while bit < 8 {
            value = if value & 1 == 1 {
                0xEDB8_8320 ^ (value >> 1)
            } else {
                value >> 1
            };
            bit += 1;
        }
        table[index] = value;
        index += 1;
    }
    table
}

static CRC_TABLE: [u32; 256] = crc_table();

pub(crate) fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in bytes {
        crc = CRC_TABLE[usize::from((crc as u8) ^ byte)] ^ (crc >> 8);
    }
    !crc
}

/// Write `payload` as `dir/name`, atomically.
pub(crate) fn write_atomic(dir: &Path, name: &str, payload: &[u8]) -> io::Result<()> {
    let mut bytes = Vec::with_capacity(HEADER_BYTES + payload.len() + TRAILER_BYTES);
    bytes.extend_from_slice(MAGIC);
    bytes.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
    bytes.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    bytes.extend_from_slice(payload);
    let crc = crc32(&bytes);
    bytes.extend_from_slice(&crc.to_le_bytes());
    let temporary = dir.join(format!("{name}.tmp"));
    {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&temporary)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
    }
    fs::rename(&temporary, dir.join(name))?;
    sync_dir(dir);
    Ok(())
}

/// Best-effort sync of a directory so renames and unlinks survive crashes.
/// Directories cannot be opened for syncing on every platform; renames
/// remain atomic there.
pub(crate) fn sync_dir(dir: &Path) {
    if let Ok(directory) = File::open(dir) {
        let _ = directory.sync_all();
    }
}

/// Read `path`'s payload, at most `max_payload` bytes. A missing file is
/// `Ok(None)`.
pub(crate) fn read_versioned(
    path: &Path,
    max_payload: usize,
) -> Result<Option<Vec<u8>>, FileError> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(FileError::Io(error)),
    };
    let limit = max_payload.saturating_add(HEADER_BYTES + TRAILER_BYTES);
    let metadata = file.metadata().map_err(FileError::Io)?;
    if !metadata.is_file() {
        return Err(FileError::Corrupt);
    }
    if metadata.len() > limit as u64 {
        return Err(FileError::TooLarge);
    }
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(FileError::Io)?;
    if bytes.len() > limit {
        return Err(FileError::TooLarge);
    }
    decode(&bytes).map(Some)
}

fn decode(bytes: &[u8]) -> Result<Vec<u8>, FileError> {
    if bytes.len() < HEADER_BYTES + TRAILER_BYTES || &bytes[..8] != MAGIC {
        return Err(FileError::Corrupt);
    }
    let (body, trailer) = bytes.split_at(bytes.len() - TRAILER_BYTES);
    let stored = u32::from_le_bytes(trailer.try_into().expect("four bytes"));
    let version = u32::from_le_bytes(body[8..12].try_into().expect("four bytes"));
    if crc32(body) != stored {
        return Err(FileError::Corrupt);
    }
    if version > FORMAT_VERSION {
        return Err(FileError::NewerVersion(version));
    }
    if version < FORMAT_VERSION {
        // No older format has been released, so nothing can migrate.
        return Err(FileError::Corrupt);
    }
    let length = u64::from_le_bytes(body[12..20].try_into().expect("eight bytes"));
    let payload = &body[HEADER_BYTES..];
    if length != payload.len() as u64 {
        return Err(FileError::Corrupt);
    }
    Ok(payload.to_vec())
}

/// Standard FIPS 180-4 SHA-256 digest (pure safe Rust, zero dependencies).
pub fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a_2f98,
        0x7137_4491,
        0xb5c0_fbcf,
        0xe9b5_dba5,
        0x3956_c25b,
        0x59f1_11f1,
        0x923f_82a4,
        0xab1c_5ed5,
        0xd807_aa98,
        0x1283_5b01,
        0x2431_85be,
        0x550c_7dc3,
        0x72be_5d74,
        0x80de_b1fe,
        0x9bdc_06a7,
        0xc19b_f174,
        0xe49b_69c1,
        0xefbe_4786,
        0x0fc1_9dc6,
        0x240c_a1cc,
        0x2de9_2c6f,
        0x4a74_84aa,
        0x5cb0_a9dc,
        0x76f9_88da,
        0x983e_5152,
        0xa831_c66d,
        0xb003_27c8,
        0xbf59_7fc7,
        0xc6e0_0bf3,
        0xd5a7_9147,
        0x06ca_6351,
        0x1429_2967,
        0x27b7_0a85,
        0x2e1b_2138,
        0x4d2c_6dfc,
        0x5338_0d13,
        0x650a_7354,
        0x766a_0abb,
        0x81c2_c92e,
        0x9272_2c85,
        0xa2bf_e8a1,
        0xa81a_664b,
        0xc24b_8b70,
        0xc76c_51a3,
        0xd192_e819,
        0xd699_0624,
        0xf40e_3585,
        0x106a_a070,
        0x19a4_c116,
        0x1e37_6c08,
        0x2748_774c,
        0x34b0_bcb5,
        0x391c_0cb3,
        0x4ed8_aa4a,
        0x5b9c_ca4f,
        0x682e_6ff3,
        0x748f_82ee,
        0x78a5_636f,
        0x84c8_7814,
        0x8cc7_0208,
        0x90be_fffa,
        0xa450_6ceb,
        0xbef9_a3f7,
        0xc671_78f2,
    ];

    let mut h: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len().saturating_add(72));
    padded.extend_from_slice(data);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 64];
    for chunk in padded.chunks_exact(64) {
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

/// Deterministic, filesystem-safe hex directory name for a storage key.
pub(crate) fn hex_hash(input: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = sha256(input);
    let mut out = String::with_capacity(32);
    for &byte in &digest[..16] {
        out.push(HEX[usize::from(byte >> 4)] as char);
        out.push(HEX[usize::from(byte & 0x0F)] as char);
    }
    out
}

/// A bounds-checked reader over a payload.
pub(crate) struct Reader<'a> {
    bytes: &'a [u8],
}

impl<'a> Reader<'a> {
    pub(crate) fn new(bytes: &'a [u8]) -> Self {
        Self { bytes }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    fn take(&mut self, count: usize) -> Result<&'a [u8], FileError> {
        if count > self.bytes.len() {
            return Err(FileError::Corrupt);
        }
        let (taken, rest) = self.bytes.split_at(count);
        self.bytes = rest;
        Ok(taken)
    }

    pub(crate) fn u8(&mut self) -> Result<u8, FileError> {
        Ok(self.take(1)?[0])
    }

    pub(crate) fn bool(&mut self) -> Result<bool, FileError> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(FileError::Corrupt),
        }
    }

    pub(crate) fn u16(&mut self) -> Result<u16, FileError> {
        Ok(u16::from_le_bytes(
            self.take(2)?.try_into().expect("two bytes"),
        ))
    }

    pub(crate) fn u32(&mut self) -> Result<u32, FileError> {
        Ok(u32::from_le_bytes(
            self.take(4)?.try_into().expect("four bytes"),
        ))
    }

    pub(crate) fn u64(&mut self) -> Result<u64, FileError> {
        Ok(u64::from_le_bytes(
            self.take(8)?.try_into().expect("eight bytes"),
        ))
    }

    /// A count of items that each need at least `min_item_bytes`, checked
    /// against the bytes left before anything is allocated.
    pub(crate) fn count(&mut self, min_item_bytes: usize) -> Result<usize, FileError> {
        let count = self.u32()? as usize;
        if count.saturating_mul(min_item_bytes.max(1)) > self.bytes.len() {
            return Err(FileError::Corrupt);
        }
        Ok(count)
    }

    pub(crate) fn utf8(&mut self) -> Result<&'a str, FileError> {
        let length = self.count(1)?;
        std::str::from_utf8(self.take(length)?).map_err(|_| FileError::Corrupt)
    }

    pub(crate) fn bytes(&mut self) -> Result<&'a [u8], FileError> {
        let length = self.count(1)?;
        self.take(length)
    }

    pub(crate) fn utf16(&mut self) -> Result<Vec<u16>, FileError> {
        let length = self.count(2)?;
        let bytes = self.take(length * 2)?;
        Ok(bytes
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect())
    }
}

pub(crate) fn put_u8(out: &mut Vec<u8>, value: u8) {
    out.push(value);
}

pub(crate) fn put_bool(out: &mut Vec<u8>, value: bool) {
    out.push(u8::from(value));
}

pub(crate) fn put_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

pub(crate) fn put_u32(out: &mut Vec<u8>, value: usize) {
    out.extend_from_slice(
        &u32::try_from(value)
            .expect("bounded by quotas")
            .to_le_bytes(),
    );
}

pub(crate) fn put_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_le_bytes());
}

pub(crate) fn put_utf8(out: &mut Vec<u8>, text: &str) {
    put_u32(out, text.len());
    out.extend_from_slice(text.as_bytes());
}

pub(crate) fn put_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    put_u32(out, bytes.len());
    out.extend_from_slice(bytes);
}

pub(crate) fn put_utf16(out: &mut Vec<u8>, units: &[u16]) {
    put_u32(out, units.len());
    for unit in units {
        out.extend_from_slice(&unit.to_le_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_matches_the_ieee_check_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn files_round_trip_and_damage_is_detected() {
        let dir = std::env::temp_dir().join(format!("rustic-storage-file-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        write_atomic(&dir, "data", b"payload").unwrap();
        let path = dir.join("data");
        assert_eq!(read_versioned(&path, 64).unwrap().unwrap(), b"payload");
        assert!(!dir.join("data.tmp").exists());
        assert!(matches!(read_versioned(&path, 3), Err(FileError::TooLarge)));
        let mut bytes = fs::read(&path).unwrap();
        bytes[HEADER_BYTES] ^= 1;
        fs::write(&path, &bytes).unwrap();
        assert!(matches!(read_versioned(&path, 64), Err(FileError::Corrupt)));
        // A newer version with a valid checksum is refused as newer.
        let mut newer = Vec::new();
        newer.extend_from_slice(MAGIC);
        newer.extend_from_slice(&2u32.to_le_bytes());
        newer.extend_from_slice(&0u64.to_le_bytes());
        let crc = crc32(&newer);
        newer.extend_from_slice(&crc.to_le_bytes());
        fs::write(&path, &newer).unwrap();
        assert!(matches!(
            read_versioned(&path, 64),
            Err(FileError::NewerVersion(2))
        ));
        fs::write(&path, b"short").unwrap();
        assert!(matches!(read_versioned(&path, 64), Err(FileError::Corrupt)));
        assert!(read_versioned(&dir.join("missing"), 64).unwrap().is_none());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn readers_check_counts_before_allocating() {
        let mut out = Vec::new();
        put_utf8(&mut out, "ab");
        put_utf16(&mut out, &[0x41, 0xD800]);
        let mut reader = Reader::new(&out);
        assert_eq!(reader.utf8().unwrap(), "ab");
        assert_eq!(reader.utf16().unwrap(), [0x41, 0xD800]);
        assert!(reader.is_empty());
        let huge = u32::MAX.to_le_bytes();
        assert!(matches!(
            Reader::new(&huge).utf16(),
            Err(FileError::Corrupt)
        ));
    }

    #[test]
    fn sha256_matches_nist_vectors() {
        assert_eq!(
            sha256(b"abc"),
            [
                0xba, 0x78, 0x16, 0xbf, 0x8f, 0x01, 0xcf, 0xea, 0x41, 0x41, 0x40, 0xde, 0x5d, 0xae,
                0x22, 0x23, 0xb0, 0x03, 0x61, 0xa3, 0x96, 0x17, 0x7a, 0x9c, 0xb4, 0x10, 0xff, 0x61,
                0xf2, 0x00, 0x15, 0xad,
            ]
        );
        assert_eq!(
            sha256(b""),
            [
                0xe3, 0xb0, 0xc4, 0x42, 0x98, 0xfc, 0x1c, 0x14, 0x9a, 0xfb, 0xf4, 0xc8, 0x99, 0x6f,
                0xb9, 0x24, 0x27, 0xae, 0x41, 0xe4, 0x64, 0x9b, 0x93, 0x4c, 0xa4, 0x95, 0x99, 0x1b,
                0x78, 0x52, 0xb8, 0x55,
            ]
        );
    }
}
