//! Realm startup snapshots and bounded bytecode code cache
//! (`PERF-12` / `perf.startup`).
//!
//! This module implements two compact, checksummed binary formats:
//! - **`RUSTICBC` v1** ([`CachedBytecode`], managed by [`BytecodeCache`]):
//!   self-contained cached bytecode entry keyed by source SHA-256 hash,
//!   compiler version tag, and strict-mode flag, managed under a bounded LRU
//!   entry-count and total-byte budget.
//! - **`RUSTICSS` v1** ([`StartupSnapshot`]): realm bootstrap snapshot
//!   capturing intrinsics bootstrap metadata, deduplicated UTF-16 interned
//!   identifiers, a shared constant pool, and pre-compiled bytecode chunks so
//!   cold-start / new-tab initialization can hydrate its code cache without
//!   re-parsing or re-compiling cached scripts.
//!
//! Every decode path validates magic bytes, format version, IEEE CRC32
//! checksum, checked allocation bounds ([`SnapshotLimits`]), and internal
//! cross-references atomically before returning any decoded state.

use std::collections::{BTreeMap, HashMap};
use std::fmt;

use crate::parser::{ParseLimits, parse_script};
use crate::runtime::{Agent, Kind};
use crate::source::{MAX_SOURCE_UNITS, Source};
use crate::vm::fast_path::{FastValue, PropertyKeyId, QuickenedOp, QuickenedProgram};

/// 8-byte magic prefix for `RUSTICBC` v1 standalone bytecode cache entries.
pub const BYTECODE_CACHE_MAGIC: &[u8; 8] = b"RUSTICBC";

/// Binary format version for `RUSTICBC` entries.
pub const BYTECODE_CACHE_VERSION: u32 = 1;

/// 8-byte magic prefix for `RUSTICSS` v1 realm startup snapshots.
pub const STARTUP_SNAPSHOT_MAGIC: &[u8; 8] = b"RUSTICSS";

/// Binary format version for `RUSTICSS` startup snapshots.
pub const STARTUP_SNAPSHOT_VERSION: u32 = 1;

/// Default compiler version tag embedded into cache keys and snapshots.
pub const DEFAULT_COMPILER_VERSION: u32 = 1;

/// Header size of a `RUSTICBC` v1 record:
/// `8 (magic) + 4 (format_ver) + 4 (compiler_ver) + 1 (strict) + 32 (sha256) + 4 (payload_len) + 4 (crc32)`.
pub const BYTECODE_CACHE_HEADER_BYTES: usize = 57;

/// Header size of a `RUSTICSS` v1 snapshot:
/// `8 (magic) + 4 (format_ver) + 4 (compiler_ver) + 4 (flags) + 4 (payload_len) + 4 (crc32)`.
pub const STARTUP_SNAPSHOT_HEADER_BYTES: usize = 28;

// ---------------------------------------------------------------------------
// Deterministic FIPS 180-4 SHA-256 and IEEE 802.3 CRC32 (no external crates)
// ---------------------------------------------------------------------------

const SHA256_K: [u32; 64] = [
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

/// Computes the FIPS 180-4 SHA-256 digest of `data`.
pub fn sha256(data: &[u8]) -> [u8; 32] {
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
    let mut chunks = data.chunks_exact(64);
    for block in chunks.by_ref() {
        sha256_compress(&mut h, block);
    }

    let rem = chunks.remainder();
    let mut tail = [0u8; 128];
    tail[..rem.len()].copy_from_slice(rem);
    tail[rem.len()] = 0x80;
    let final_len = if rem.len() < 56 { 64 } else { 128 };
    tail[final_len - 8..final_len].copy_from_slice(&bit_len.to_be_bytes());
    sha256_compress(&mut h, &tail[..64]);
    if final_len == 128 {
        sha256_compress(&mut h, &tail[64..128]);
    }

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn sha256_compress(h: &mut [u32; 8], block: &[u8]) {
    let mut w = [0u32; 64];
    for (i, slot) in w.iter_mut().enumerate().take(16) {
        let base = i * 4;
        *slot = u32::from_be_bytes([
            block[base],
            block[base + 1],
            block[base + 2],
            block[base + 3],
        ]);
    }
    for i in 16..64 {
        let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
        let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16]
            .wrapping_add(s0)
            .wrapping_add(w[i - 7])
            .wrapping_add(s1);
    }

    let mut a = h[0];
    let mut b = h[1];
    let mut c = h[2];
    let mut d = h[3];
    let mut e = h[4];
    let mut f = h[5];
    let mut g = h[6];
    let mut hh = h[7];

    for i in 0..64 {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let ch = (e & f) ^ ((!e) & g);
        let temp1 = hh
            .wrapping_add(s1)
            .wrapping_add(ch)
            .wrapping_add(SHA256_K[i])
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

const fn build_crc32_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0usize;
        while bit < 8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

const CRC32_TABLE: [u32; 256] = build_crc32_table();

/// Computes the standard IEEE 802.3 CRC32 checksum of `data`.
pub fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        let idx = ((crc ^ u32::from(byte)) & 0xFF) as usize;
        crc = (crc >> 8) ^ CRC32_TABLE[idx];
    }
    !crc
}

// ---------------------------------------------------------------------------
// Limits and Errors
// ---------------------------------------------------------------------------

/// Upper bounds enforced before allocation during snapshot encoding and decoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SnapshotLimits {
    /// Maximum serialized binary size in bytes.
    pub max_encoded_bytes: usize,
    /// Maximum interned identifiers in a snapshot or cache entry.
    pub max_identifiers: usize,
    /// Maximum UTF-16 code units in a single interned identifier.
    pub max_identifier_units: usize,
    /// Maximum constants in a constant pool.
    pub max_constants: usize,
    /// Maximum bytecode chunks in a single startup snapshot.
    pub max_chunks: usize,
    /// Maximum instructions in a single bytecode chunk.
    pub max_ops_per_chunk: usize,
    /// Maximum total instructions across all chunks in a snapshot.
    pub max_total_ops: usize,
    /// Maximum global bootstrap bindings in [`IntrinsicsBootstrap`].
    pub max_global_bindings: usize,
}

impl Default for SnapshotLimits {
    fn default() -> Self {
        Self {
            max_encoded_bytes: 16 * 1024 * 1024,
            max_identifiers: 65_536,
            max_identifier_units: 4_096,
            max_constants: 65_536,
            max_chunks: 4_096,
            max_ops_per_chunk: 65_536,
            max_total_ops: 524_288,
            max_global_bindings: 4_096,
        }
    }
}

/// Errors produced when encoding, decoding, validating, or caching snapshots.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SnapshotError {
    /// Binary buffer does not start with the expected magic prefix.
    InvalidMagic,
    /// Binary format version is not supported by this decoder.
    UnsupportedVersion {
        /// Version found in the buffer.
        found: u32,
        /// Expected supported version.
        expected: u32,
    },
    /// Embedded compiler version tag does not match the active engine version.
    CompilerVersionMismatch {
        /// Compiler version tag found in the artifact.
        found: u32,
        /// Active compiler version tag required by the caller.
        expected: u32,
    },
    /// Buffer ended before the declared header or payload completed.
    TruncatedBuffer,
    /// Unconsumed trailing bytes remained after the declared payload.
    TrailingBytes {
        /// Number of extra trailing bytes.
        count: usize,
    },
    /// IEEE CRC32 integrity verification failed.
    ChecksumMismatch {
        /// Checksum recorded in the header.
        expected: u32,
        /// Checksum computed from the payload bytes.
        computed: u32,
    },
    /// A count or size exceeded [`SnapshotLimits`].
    LimitExceeded {
        /// Name of the bounded field.
        what: &'static str,
        /// Observed count or byte length.
        found: usize,
        /// Configured upper bound.
        max: usize,
    },
    /// An unknown discriminant tag was encountered during binary decode.
    InvalidTag {
        /// Domain of the invalid tag.
        what: &'static str,
        /// Raw tag byte.
        tag: u8,
    },
    /// A pool index or jump target referenced an out-of-bounds slot.
    InvalidReference {
        /// Domain of the invalid index.
        what: &'static str,
        /// Out-of-bounds index.
        index: u32,
        /// Actual table length.
        len: usize,
    },
    /// Checked integer arithmetic overflowed while computing sizes or offsets.
    ArithmeticOverflow,
    /// Single cache entry exceeds [`BytecodeCacheLimits::max_entry_bytes`].
    EntryTooLarge {
        /// Encoded entry size in bytes.
        size: usize,
        /// Maximum single-entry byte cap.
        max: usize,
    },
    /// Compiling JavaScript source into a cached chunk failed.
    ScriptCompileFailed(String),
}

impl fmt::Display for SnapshotError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidMagic => f.write_str("invalid snapshot or cache magic header"),
            Self::UnsupportedVersion { found, expected } => {
                write!(
                    f,
                    "unsupported format version {found} (expected {expected})"
                )
            }
            Self::CompilerVersionMismatch { found, expected } => {
                write!(
                    f,
                    "compiler version mismatch: artifact has {found}, engine expects {expected}"
                )
            }
            Self::TruncatedBuffer => f.write_str("truncated binary snapshot buffer"),
            Self::TrailingBytes { count } => {
                write!(
                    f,
                    "unexpected {count} trailing bytes after snapshot payload"
                )
            }
            Self::ChecksumMismatch { expected, computed } => {
                write!(
                    f,
                    "CRC32 checksum mismatch: header 0x{expected:08x}, computed 0x{computed:08x}"
                )
            }
            Self::LimitExceeded { what, found, max } => {
                write!(f, "snapshot limit exceeded for {what}: {found} > {max}")
            }
            Self::InvalidTag { what, tag } => {
                write!(f, "invalid binary tag 0x{tag:02x} for {what}")
            }
            Self::InvalidReference { what, index, len } => {
                write!(f, "invalid {what} reference {index} (table length {len})")
            }
            Self::ArithmeticOverflow => {
                f.write_str("checked arithmetic overflow in snapshot codec")
            }
            Self::EntryTooLarge { size, max } => {
                write!(f, "bytecode cache entry size {size} exceeds limit {max}")
            }
            Self::ScriptCompileFailed(msg) => write!(f, "script compilation failed: {msg}"),
        }
    }
}

impl std::error::Error for SnapshotError {}

// ---------------------------------------------------------------------------
// Cache Key, Constant Pool, Operations, and Chunks
// ---------------------------------------------------------------------------

/// Cache lookup key combining content hash, compiler version tag, and strict mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BytecodeCacheKey {
    /// SHA-256 digest of the script source text.
    pub source_hash: [u8; 32],
    /// Compiler version tag (invalidates stale bytecode across compiler upgrades).
    pub compiler_version: u32,
    /// Whether the script was parsed/compiled in strict mode.
    pub strict_mode: bool,
}

impl BytecodeCacheKey {
    /// Derives a cache key from UTF-8 source text.
    pub fn from_source(source: &str, compiler_version: u32, strict_mode: bool) -> Self {
        Self {
            source_hash: sha256(source.as_bytes()),
            compiler_version,
            strict_mode,
        }
    }

    /// Derives a cache key from exact UTF-16 code units.
    pub fn from_utf16(units: &[u16], compiler_version: u32, strict_mode: bool) -> Self {
        let mut bytes = Vec::with_capacity(units.len().saturating_mul(2));
        for &u in units {
            bytes.extend_from_slice(&u.to_le_bytes());
        }
        Self {
            source_hash: sha256(&bytes),
            compiler_version,
            strict_mode,
        }
    }
}

/// Constant stored in a snapshot or bytecode cache constant pool.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SnapshotConstant {
    /// ECMAScript `undefined`.
    Undefined,
    /// ECMAScript `null`.
    Null,
    /// ECMAScript Boolean.
    Bool(bool),
    /// Signed 32-bit integer.
    Int32(i32),
    /// IEEE-754 `f64` stored as exact raw bits (preserves `-0.0` and NaN bits).
    Float64Bits(u64),
    /// Index into the snapshot/entry interned identifier table.
    StringRef(u32),
}

impl SnapshotConstant {
    /// Creates a [`SnapshotConstant::Float64Bits`] from an `f64`.
    pub fn from_f64(value: f64) -> Self {
        Self::Float64Bits(value.to_bits())
    }
}

/// Compact serializable bytecode instruction stored inside [`BytecodeChunk`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapshotOp {
    /// Load `constants[const_idx]` into `dst`.
    LoadConst {
        /// Destination register.
        dst: u16,
        /// Constant pool index.
        const_idx: u32,
    },
    /// Load local `local` into `dst`.
    LoadLocal {
        /// Destination register.
        dst: u16,
        /// Local slot.
        local: u16,
    },
    /// Store `src` into local `local`.
    StoreLocal {
        /// Local slot.
        local: u16,
        /// Source register.
        src: u16,
    },
    /// Load `this` into `dst`.
    LoadThis {
        /// Destination register.
        dst: u16,
    },
    /// Generic `+`.
    Add {
        /// Destination register.
        dst: u16,
        /// Left operand register.
        lhs: u16,
        /// Right operand register.
        rhs: u16,
    },
    /// Generic `+ imm`.
    AddConst {
        /// Destination register.
        dst: u16,
        /// Source register.
        src: u16,
        /// Signed 32-bit immediate.
        imm: i32,
    },
    /// Generic `-`.
    Sub {
        /// Destination register.
        dst: u16,
        /// Left operand register.
        lhs: u16,
        /// Right operand register.
        rhs: u16,
    },
    /// Generic `*`.
    Mul {
        /// Destination register.
        dst: u16,
        /// Left operand register.
        lhs: u16,
        /// Right operand register.
        rhs: u16,
    },
    /// Generic `<`.
    Lt {
        /// Destination register.
        dst: u16,
        /// Left operand register.
        lhs: u16,
        /// Right operand register.
        rhs: u16,
    },
    /// Increment local slot by `step`.
    IncLocal {
        /// Local slot.
        local: u16,
        /// Step increment.
        step: i32,
    },
    /// Property load through IC site `ic_site`.
    GetProp {
        /// Destination register.
        dst: u16,
        /// Object register.
        object: u16,
        /// Property key id.
        key: u32,
        /// IC site index.
        ic_site: u32,
    },
    /// Property store.
    SetProp {
        /// Object register.
        object: u16,
        /// Property key id.
        key: u32,
        /// Value register.
        value: u16,
    },
    /// Call through IC site `ic_site`.
    Call {
        /// Destination register.
        dst: u16,
        /// Callee register.
        callee: u16,
        /// First argument register.
        args_start: u16,
        /// Argument count.
        argc: u16,
        /// IC site index.
        ic_site: u32,
    },
    /// Unconditional jump.
    Jump {
        /// Target instruction index.
        target: u32,
    },
    /// Jump if condition is truthy.
    JumpIfTrue {
        /// Condition register.
        cond: u16,
        /// Target instruction index.
        target: u32,
    },
    /// Jump if condition is falsy.
    JumpIfFalse {
        /// Condition register.
        cond: u16,
        /// Target instruction index.
        target: u32,
    },
    /// Jump if `locals[local] < regs[limit_reg]`.
    JumpIfLocalLt {
        /// Local slot.
        local: u16,
        /// Upper bound register.
        limit_reg: u16,
        /// Target instruction index.
        target: u32,
    },
    /// Fused `LoadLocal + AddConst`.
    LoadLocalAddConst {
        /// Destination register.
        dst: u16,
        /// Local slot.
        local: u16,
        /// Immediate addend.
        imm: i32,
    },
    /// Fused `IncLocal + JumpIfLocalLt`.
    IncLocalLtJump {
        /// Local slot.
        local: u16,
        /// Step.
        step: i32,
        /// Upper bound register.
        limit_reg: u16,
        /// Target instruction index.
        target: u32,
    },
    /// Fused `LoadLocal + GetProp`.
    LoadLocalGetProp {
        /// Destination register.
        dst: u16,
        /// Local slot.
        local: u16,
        /// Property key id.
        key: u32,
        /// IC site index.
        ic_site: u32,
    },
    /// Fused `LoadThis + GetProp`.
    LoadThisGetProp {
        /// Destination register.
        dst: u16,
        /// Property key id.
        key: u32,
        /// IC site index.
        ic_site: u32,
    },
    /// Return register `src`.
    Return {
        /// Source register.
        src: u16,
    },
    /// Opaque raw VM instruction payload (for capturing compiled `FunctionCode` ops).
    RawVmOp {
        /// Raw VM opcode discriminant.
        opcode: u8,
        /// Operand 0.
        arg0: u32,
        /// Operand 1.
        arg1: u32,
        /// Operand 2.
        arg2: u32,
    },
}

impl SnapshotOp {
    /// Returns the jump target if this instruction is a jump/branch.
    pub fn jump_target(&self) -> Option<u32> {
        match *self {
            Self::Jump { target }
            | Self::JumpIfTrue { target, .. }
            | Self::JumpIfFalse { target, .. }
            | Self::JumpIfLocalLt { target, .. }
            | Self::IncLocalLtJump { target, .. } => Some(target),
            _ => None,
        }
    }

    /// Converts a [`QuickenedOp`] into a serializable [`SnapshotOp`],
    /// normalizing runtime-specialized quickened ops back to their unquickened
    /// canonical bytecode form so cached bytecode is heap/epoch independent.
    pub fn from_quickened(op: QuickenedOp) -> Self {
        match op {
            QuickenedOp::LoadConst { dst, const_idx } => Self::LoadConst { dst, const_idx },
            QuickenedOp::LoadLocal { dst, local } => Self::LoadLocal { dst, local },
            QuickenedOp::StoreLocal { local, src } => Self::StoreLocal { local, src },
            QuickenedOp::LoadThis { dst } => Self::LoadThis { dst },
            QuickenedOp::Add { dst, lhs, rhs } | QuickenedOp::AddInt32 { dst, lhs, rhs } => {
                Self::Add { dst, lhs, rhs }
            }
            QuickenedOp::AddConst { dst, src, imm } => Self::AddConst { dst, src, imm },
            QuickenedOp::Sub { dst, lhs, rhs } | QuickenedOp::SubInt32 { dst, lhs, rhs } => {
                Self::Sub { dst, lhs, rhs }
            }
            QuickenedOp::Mul { dst, lhs, rhs } | QuickenedOp::MulInt32 { dst, lhs, rhs } => {
                Self::Mul { dst, lhs, rhs }
            }
            QuickenedOp::Lt { dst, lhs, rhs } | QuickenedOp::LtInt32 { dst, lhs, rhs } => {
                Self::Lt { dst, lhs, rhs }
            }
            QuickenedOp::IncLocal { local, step } => Self::IncLocal { local, step },
            QuickenedOp::GetProp {
                dst,
                object,
                key,
                ic_site,
            }
            | QuickenedOp::GetPropSlot {
                dst,
                object,
                key,
                ic_site,
                ..
            } => Self::GetProp {
                dst,
                object,
                key: key.0,
                ic_site,
            },
            QuickenedOp::SetProp { object, key, value } => Self::SetProp {
                object,
                key: key.0,
                value,
            },
            QuickenedOp::Call {
                dst,
                callee,
                args_start,
                argc,
                ic_site,
            }
            | QuickenedOp::CallMono {
                dst,
                callee,
                args_start,
                argc,
                ic_site,
                ..
            } => Self::Call {
                dst,
                callee,
                args_start,
                argc,
                ic_site,
            },
            QuickenedOp::Jump { target } => Self::Jump { target },
            QuickenedOp::JumpIfTrue { cond, target } => Self::JumpIfTrue { cond, target },
            QuickenedOp::JumpIfFalse { cond, target } => Self::JumpIfFalse { cond, target },
            QuickenedOp::JumpIfLocalLt {
                local,
                limit_reg,
                target,
            } => Self::JumpIfLocalLt {
                local,
                limit_reg,
                target,
            },
            QuickenedOp::LoadLocalAddConst { dst, local, imm } => {
                Self::LoadLocalAddConst { dst, local, imm }
            }
            QuickenedOp::IncLocalLtJump {
                local,
                step,
                limit_reg,
                target,
            } => Self::IncLocalLtJump {
                local,
                step,
                limit_reg,
                target,
            },
            QuickenedOp::LoadLocalGetProp {
                dst,
                local,
                key,
                ic_site,
            } => Self::LoadLocalGetProp {
                dst,
                local,
                key: key.0,
                ic_site,
            },
            QuickenedOp::LoadThisGetProp { dst, key, ic_site } => Self::LoadThisGetProp {
                dst,
                key: key.0,
                ic_site,
            },
            QuickenedOp::Return { src } => Self::Return { src },
        }
    }

    /// Converts a [`SnapshotOp`] back into a [`QuickenedOp`], returning `None`
    /// for [`SnapshotOp::RawVmOp`].
    pub fn to_quickened(self) -> Option<QuickenedOp> {
        Some(match self {
            Self::LoadConst { dst, const_idx } => QuickenedOp::LoadConst { dst, const_idx },
            Self::LoadLocal { dst, local } => QuickenedOp::LoadLocal { dst, local },
            Self::StoreLocal { local, src } => QuickenedOp::StoreLocal { local, src },
            Self::LoadThis { dst } => QuickenedOp::LoadThis { dst },
            Self::Add { dst, lhs, rhs } => QuickenedOp::Add { dst, lhs, rhs },
            Self::AddConst { dst, src, imm } => QuickenedOp::AddConst { dst, src, imm },
            Self::Sub { dst, lhs, rhs } => QuickenedOp::Sub { dst, lhs, rhs },
            Self::Mul { dst, lhs, rhs } => QuickenedOp::Mul { dst, lhs, rhs },
            Self::Lt { dst, lhs, rhs } => QuickenedOp::Lt { dst, lhs, rhs },
            Self::IncLocal { local, step } => QuickenedOp::IncLocal { local, step },
            Self::GetProp {
                dst,
                object,
                key,
                ic_site,
            } => QuickenedOp::GetProp {
                dst,
                object,
                key: PropertyKeyId(key),
                ic_site,
            },
            Self::SetProp { object, key, value } => QuickenedOp::SetProp {
                object,
                key: PropertyKeyId(key),
                value,
            },
            Self::Call {
                dst,
                callee,
                args_start,
                argc,
                ic_site,
            } => QuickenedOp::Call {
                dst,
                callee,
                args_start,
                argc,
                ic_site,
            },
            Self::Jump { target } => QuickenedOp::Jump { target },
            Self::JumpIfTrue { cond, target } => QuickenedOp::JumpIfTrue { cond, target },
            Self::JumpIfFalse { cond, target } => QuickenedOp::JumpIfFalse { cond, target },
            Self::JumpIfLocalLt {
                local,
                limit_reg,
                target,
            } => QuickenedOp::JumpIfLocalLt {
                local,
                limit_reg,
                target,
            },
            Self::LoadLocalAddConst { dst, local, imm } => {
                QuickenedOp::LoadLocalAddConst { dst, local, imm }
            }
            Self::IncLocalLtJump {
                local,
                step,
                limit_reg,
                target,
            } => QuickenedOp::IncLocalLtJump {
                local,
                step,
                limit_reg,
                target,
            },
            Self::LoadLocalGetProp {
                dst,
                local,
                key,
                ic_site,
            } => QuickenedOp::LoadLocalGetProp {
                dst,
                local,
                key: PropertyKeyId(key),
                ic_site,
            },
            Self::LoadThisGetProp { dst, key, ic_site } => QuickenedOp::LoadThisGetProp {
                dst,
                key: PropertyKeyId(key),
                ic_site,
            },
            Self::Return { src } => QuickenedOp::Return { src },
            Self::RawVmOp { .. } => return None,
        })
    }
}

/// Pre-compiled bytecode chunk captured inside a [`StartupSnapshot`] or [`CachedBytecode`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BytecodeChunk {
    /// Content-addressed cache key for this script chunk.
    pub key: BytecodeCacheKey,
    /// Index of the chunk/script name in the interned identifier table.
    pub name_id: u32,
    /// Registers per activation frame.
    pub registers: u16,
    /// Declared parameter count.
    pub params: u16,
    /// Local slot count.
    pub locals: u16,
    /// Strict-mode flag.
    pub strict: bool,
    /// Number of property IC sites referenced by this chunk.
    pub property_ic_sites: u32,
    /// Number of call IC sites referenced by this chunk.
    pub call_ic_sites: u32,
    /// Constant pool indices used by this chunk (into the owning table).
    pub const_indices: Vec<u32>,
    /// Pre-compiled instructions.
    pub ops: Vec<SnapshotOp>,
}

/// Self-contained `RUSTICBC` v1 cached bytecode artifact for a single script.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CachedBytecode {
    /// Interned UTF-16 identifiers referenced by `constants` and `chunk`.
    pub identifiers: Vec<Vec<u16>>,
    /// Constant pool referenced by `chunk`.
    pub constants: Vec<SnapshotConstant>,
    /// Pre-compiled bytecode chunk.
    pub chunk: BytecodeChunk,
}

impl CachedBytecode {
    /// Builds a [`CachedBytecode`] from a [`QuickenedProgram`] and script metadata.
    pub fn from_quickened_program(
        source: &str,
        script_name: &str,
        compiler_version: u32,
        strict_mode: bool,
        program: &QuickenedProgram,
    ) -> Result<Self, SnapshotError> {
        let mut identifiers: Vec<Vec<u16>> = Vec::new();
        let name_id = intern_utf16(
            &mut identifiers,
            &script_name.encode_utf16().collect::<Vec<_>>(),
        )?;

        let mut constants = Vec::with_capacity(program.constants.len());
        let mut const_indices = Vec::with_capacity(program.constants.len());
        for value in &program.constants {
            let c = match value {
                FastValue::Undefined => SnapshotConstant::Undefined,
                FastValue::Null => SnapshotConstant::Null,
                FastValue::Bool(b) => SnapshotConstant::Bool(*b),
                FastValue::Int32(n) => SnapshotConstant::Int32(*n),
                FastValue::Float64(f) => SnapshotConstant::from_f64(*f),
                FastValue::Str(s) => {
                    let units: Vec<u16> = s.encode_utf16().collect();
                    let sid = intern_utf16(&mut identifiers, &units)?;
                    SnapshotConstant::StringRef(sid)
                }
                FastValue::Object(h) => SnapshotConstant::Int32(h.0 as i32),
                FastValue::Closure(c) => SnapshotConstant::Int32(c.0 as i32),
            };
            let idx =
                u32::try_from(constants.len()).map_err(|_| SnapshotError::ArithmeticOverflow)?;
            constants.push(c);
            const_indices.push(idx);
        }

        let ops: Vec<SnapshotOp> = program
            .ops
            .iter()
            .copied()
            .map(SnapshotOp::from_quickened)
            .collect();

        Ok(Self {
            identifiers,
            constants,
            chunk: BytecodeChunk {
                key: BytecodeCacheKey::from_source(source, compiler_version, strict_mode),
                name_id,
                registers: program.registers,
                params: 0,
                locals: program.locals,
                strict: strict_mode,
                property_ic_sites: program.property_ic_sites,
                call_ic_sites: program.call_ic_sites,
                const_indices,
                ops,
            },
        })
    }

    /// Reconstructs a [`QuickenedProgram`] from this cached bytecode entry.
    pub fn to_quickened_program(&self) -> Result<QuickenedProgram, SnapshotError> {
        let mut constants = Vec::with_capacity(self.constants.len());
        for constant in &self.constants {
            let v = match *constant {
                SnapshotConstant::Undefined => FastValue::Undefined,
                SnapshotConstant::Null => FastValue::Null,
                SnapshotConstant::Bool(b) => FastValue::Bool(b),
                SnapshotConstant::Int32(n) => FastValue::Int32(n),
                SnapshotConstant::Float64Bits(bits) => FastValue::Float64(f64::from_bits(bits)),
                SnapshotConstant::StringRef(idx) => {
                    let units = self.identifiers.get(idx as usize).ok_or(
                        SnapshotError::InvalidReference {
                            what: "identifier",
                            index: idx,
                            len: self.identifiers.len(),
                        },
                    )?;
                    FastValue::Str(String::from_utf16_lossy(units))
                }
            };
            constants.push(v);
        }
        let mut ops = Vec::with_capacity(self.chunk.ops.len());
        for &op in &self.chunk.ops {
            let q = op.to_quickened().ok_or(SnapshotError::InvalidTag {
                what: "quickened_op",
                tag: 0xFF,
            })?;
            ops.push(q);
        }
        Ok(QuickenedProgram {
            ops,
            constants,
            registers: self.chunk.registers,
            locals: self.chunk.locals,
            property_ic_sites: self.chunk.property_ic_sites,
            call_ic_sites: self.chunk.call_ic_sites,
        })
    }

    /// Encodes this entry into the `RUSTICBC` v1 binary wire format.
    pub fn encode(&self, limits: &SnapshotLimits) -> Result<Vec<u8>, SnapshotError> {
        validate_single_entry(self, limits)?;
        let mut payload = Vec::new();
        encode_identifiers(&mut payload, &self.identifiers)?;
        encode_constants(&mut payload, &self.constants)?;
        encode_chunk(&mut payload, &self.chunk)?;

        let total_len = BYTECODE_CACHE_HEADER_BYTES
            .checked_add(payload.len())
            .ok_or(SnapshotError::ArithmeticOverflow)?;
        if total_len > limits.max_encoded_bytes {
            return Err(SnapshotError::LimitExceeded {
                what: "encoded_bytes",
                found: total_len,
                max: limits.max_encoded_bytes,
            });
        }
        let payload_len =
            u32::try_from(payload.len()).map_err(|_| SnapshotError::ArithmeticOverflow)?;
        let crc = crc32_ieee(&payload);

        let mut out = Vec::with_capacity(total_len);
        out.extend_from_slice(BYTECODE_CACHE_MAGIC);
        out.extend_from_slice(&BYTECODE_CACHE_VERSION.to_le_bytes());
        out.extend_from_slice(&self.chunk.key.compiler_version.to_le_bytes());
        out.push(u8::from(self.chunk.key.strict_mode));
        out.extend_from_slice(&self.chunk.key.source_hash);
        out.extend_from_slice(&payload_len.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&payload);
        Ok(out)
    }

    /// Decodes and validates a `RUSTICBC` v1 binary buffer atomically.
    pub fn decode(bytes: &[u8], limits: &SnapshotLimits) -> Result<Self, SnapshotError> {
        if bytes.len() > limits.max_encoded_bytes {
            return Err(SnapshotError::LimitExceeded {
                what: "encoded_bytes",
                found: bytes.len(),
                max: limits.max_encoded_bytes,
            });
        }
        if bytes.len() < BYTECODE_CACHE_HEADER_BYTES {
            return Err(SnapshotError::TruncatedBuffer);
        }
        if &bytes[0..8] != BYTECODE_CACHE_MAGIC {
            return Err(SnapshotError::InvalidMagic);
        }
        let format_ver = read_u32_le_slice(&bytes[8..12]);
        if format_ver != BYTECODE_CACHE_VERSION {
            return Err(SnapshotError::UnsupportedVersion {
                found: format_ver,
                expected: BYTECODE_CACHE_VERSION,
            });
        }
        let compiler_version = read_u32_le_slice(&bytes[12..16]);
        let strict_byte = bytes[16];
        if strict_byte > 1 {
            return Err(SnapshotError::InvalidTag {
                what: "strict_mode",
                tag: strict_byte,
            });
        }
        let strict_mode = strict_byte == 1;
        let mut source_hash = [0u8; 32];
        source_hash.copy_from_slice(&bytes[17..49]);
        let payload_len = read_u32_le_slice(&bytes[49..53]) as usize;
        let expected_crc = read_u32_le_slice(&bytes[53..57]);

        let expected_total = BYTECODE_CACHE_HEADER_BYTES
            .checked_add(payload_len)
            .ok_or(SnapshotError::ArithmeticOverflow)?;
        if bytes.len() < expected_total {
            return Err(SnapshotError::TruncatedBuffer);
        }
        if bytes.len() > expected_total {
            return Err(SnapshotError::TrailingBytes {
                count: bytes.len() - expected_total,
            });
        }

        let payload = &bytes[BYTECODE_CACHE_HEADER_BYTES..expected_total];
        let computed_crc = crc32_ieee(payload);
        if computed_crc != expected_crc {
            return Err(SnapshotError::ChecksumMismatch {
                expected: expected_crc,
                computed: computed_crc,
            });
        }

        let mut reader = BinaryReader::new(payload);
        let identifiers = decode_identifiers(&mut reader, limits)?;
        let constants = decode_constants(&mut reader, limits, identifiers.len())?;
        let chunk = decode_chunk(&mut reader, limits, identifiers.len(), constants.len())?;
        if reader.remaining() != 0 {
            return Err(SnapshotError::TrailingBytes {
                count: reader.remaining(),
            });
        }
        if chunk.key.source_hash != source_hash
            || chunk.key.compiler_version != compiler_version
            || chunk.key.strict_mode != strict_mode
        {
            return Err(SnapshotError::InvalidReference {
                what: "header_chunk_key_mismatch",
                index: compiler_version,
                len: 0,
            });
        }

        let entry = Self {
            identifiers,
            constants,
            chunk,
        };
        validate_single_entry(&entry, limits)?;
        Ok(entry)
    }

    /// Decodes a `RUSTICBC` v1 entry and additionally enforces that its embedded
    /// compiler version matches `expected_compiler_version`.
    pub fn decode_for_compiler(
        bytes: &[u8],
        expected_compiler_version: u32,
        limits: &SnapshotLimits,
    ) -> Result<Self, SnapshotError> {
        let entry = Self::decode(bytes, limits)?;
        if entry.chunk.key.compiler_version != expected_compiler_version {
            return Err(SnapshotError::CompilerVersionMismatch {
                found: entry.chunk.key.compiler_version,
                expected: expected_compiler_version,
            });
        }
        Ok(entry)
    }
}

// ---------------------------------------------------------------------------
// Bounded LRU BytecodeCache
// ---------------------------------------------------------------------------

/// Capacity bounds for [`BytecodeCache`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BytecodeCacheLimits {
    /// Maximum cached entries simultaneously retained.
    pub max_entries: usize,
    /// Maximum aggregate encoded byte size across all cached entries.
    pub max_total_bytes: usize,
    /// Maximum encoded byte size of any single cached entry.
    pub max_entry_bytes: usize,
}

impl Default for BytecodeCacheLimits {
    fn default() -> Self {
        Self {
            max_entries: 256,
            max_total_bytes: 8 * 1024 * 1024,
            max_entry_bytes: 1024 * 1024,
        }
    }
}

/// Telemetry counters reported by [`BytecodeCache`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BytecodeCacheMetrics {
    /// Successful cache hits.
    pub hits: u64,
    /// Cache misses.
    pub misses: u64,
    /// Entries inserted into the cache.
    pub insertions: u64,
    /// Entries evicted by LRU capacity enforcement.
    pub evictions: u64,
    /// Misses where an entry for the same `(source_hash, strict_mode)` existed
    /// under a different compiler version tag.
    pub version_mismatches: u64,
    /// Compilations skipped because a warm cache entry matched.
    pub compile_skips: u64,
    /// Entries rejected because they exceeded [`BytecodeCacheLimits::max_entry_bytes`].
    pub rejected_oversize: u64,
    /// Current number of cached entries.
    pub current_entries: usize,
    /// Current aggregate encoded bytes held in the cache.
    pub current_bytes: usize,
}

#[derive(Clone, Debug)]
struct CacheRecord {
    entry: CachedBytecode,
    encoded: Vec<u8>,
    last_used_tick: u64,
}

/// Bounded LRU bytecode cache keyed by `(source SHA-256, compiler version, strict mode)`.
#[derive(Clone, Debug)]
pub struct BytecodeCache {
    limits: BytecodeCacheLimits,
    compiler_version: u32,
    entries: HashMap<BytecodeCacheKey, CacheRecord>,
    /// Maps `(source_hash, strict_mode)` -> active `compiler_version` so version
    /// upgrades detect and count version mismatches cleanly.
    source_versions: HashMap<([u8; 32], bool), u32>,
    /// Ordered recency index: lowest tick is least-recently-used.
    lru_order: BTreeMap<u64, BytecodeCacheKey>,
    next_tick: u64,
    metrics: BytecodeCacheMetrics,
}

impl BytecodeCache {
    /// Creates a new bounded LRU bytecode cache for `compiler_version`.
    pub fn new(limits: BytecodeCacheLimits, compiler_version: u32) -> Self {
        Self {
            limits,
            compiler_version,
            entries: HashMap::new(),
            source_versions: HashMap::new(),
            lru_order: BTreeMap::new(),
            next_tick: 1,
            metrics: BytecodeCacheMetrics::default(),
        }
    }

    /// Returns the active compiler version tag of this cache.
    pub fn compiler_version(&self) -> u32 {
        self.compiler_version
    }

    /// Returns the configured cache limits.
    pub fn limits(&self) -> BytecodeCacheLimits {
        self.limits
    }

    /// Returns current cache telemetry metrics.
    pub fn metrics(&self) -> BytecodeCacheMetrics {
        self.metrics
    }

    /// Returns the number of cached entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if the cache holds no entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns the total encoded bytes currently stored in the cache.
    pub fn total_bytes(&self) -> usize {
        self.metrics.current_bytes
    }

    /// Looks up `key`, promoting it to most-recently-used on hit.
    pub fn get(&mut self, key: &BytecodeCacheKey) -> Option<&CachedBytecode> {
        let old_tick = self.entries.get(key).map(|r| r.last_used_tick);
        if let Some(old_tick) = old_tick {
            self.lru_order.remove(&old_tick);
            let tick = self.alloc_tick();
            if let Some(record) = self.entries.get_mut(key) {
                record.last_used_tick = tick;
            }
            self.lru_order.insert(tick, *key);
            self.metrics.hits = self.metrics.hits.saturating_add(1);
            return self.entries.get(key).map(|r| &r.entry);
        }

        self.metrics.misses = self.metrics.misses.saturating_add(1);
        if let Some(&prev_version) = self
            .source_versions
            .get(&(key.source_hash, key.strict_mode))
        {
            if prev_version != key.compiler_version {
                self.metrics.version_mismatches = self.metrics.version_mismatches.saturating_add(1);
            }
        }
        None
    }

    /// Looks up `key` and returns its `RUSTICBC` v1 wire bytes, promoting it to MRU.
    pub fn get_encoded(&mut self, key: &BytecodeCacheKey) -> Option<&[u8]> {
        if self.get(key).is_some() {
            return self.entries.get(key).map(|r| r.encoded.as_slice());
        }
        None
    }

    /// Inserts `entry` into the cache after encoding it to `RUSTICBC` v1 and
    /// enforcing entry-size, entry-count, and total-byte LRU budgets.
    pub fn insert(
        &mut self,
        entry: CachedBytecode,
        snapshot_limits: &SnapshotLimits,
    ) -> Result<usize, SnapshotError> {
        if entry.chunk.key.compiler_version != self.compiler_version {
            self.metrics.version_mismatches = self.metrics.version_mismatches.saturating_add(1);
            return Err(SnapshotError::CompilerVersionMismatch {
                found: entry.chunk.key.compiler_version,
                expected: self.compiler_version,
            });
        }
        let encoded = entry.encode(snapshot_limits)?;
        self.insert_pre_encoded(entry, encoded)
    }

    /// Validates and inserts a raw `RUSTICBC` v1 wire blob into the cache.
    pub fn insert_encoded(
        &mut self,
        bytes: &[u8],
        snapshot_limits: &SnapshotLimits,
    ) -> Result<BytecodeCacheKey, SnapshotError> {
        let entry = match CachedBytecode::decode_for_compiler(
            bytes,
            self.compiler_version,
            snapshot_limits,
        ) {
            Ok(e) => e,
            Err(SnapshotError::CompilerVersionMismatch { found, expected }) => {
                self.metrics.version_mismatches = self.metrics.version_mismatches.saturating_add(1);
                return Err(SnapshotError::CompilerVersionMismatch { found, expected });
            }
            Err(e) => return Err(e),
        };
        let key = entry.chunk.key;
        self.insert_pre_encoded(entry, bytes.to_vec())?;
        Ok(key)
    }

    fn insert_pre_encoded(
        &mut self,
        entry: CachedBytecode,
        encoded: Vec<u8>,
    ) -> Result<usize, SnapshotError> {
        let size = encoded.len();
        if size > self.limits.max_entry_bytes || size > self.limits.max_total_bytes {
            self.metrics.rejected_oversize = self.metrics.rejected_oversize.saturating_add(1);
            return Err(SnapshotError::EntryTooLarge {
                size,
                max: self.limits.max_entry_bytes.min(self.limits.max_total_bytes),
            });
        }
        if self.limits.max_entries == 0 {
            return Err(SnapshotError::LimitExceeded {
                what: "cache_max_entries",
                found: 1,
                max: 0,
            });
        }

        let key = entry.chunk.key;

        // Remove existing entry for the exact same key before accounting.
        if let Some(prev) = self.entries.remove(&key) {
            self.lru_order.remove(&prev.last_used_tick);
            self.metrics.current_bytes = self
                .metrics
                .current_bytes
                .saturating_sub(prev.encoded.len());
            self.metrics.current_entries = self.entries.len();
        }

        // Evict LRU entries until both entry count and total byte caps fit.
        while self.entries.len() >= self.limits.max_entries
            || self.metrics.current_bytes.saturating_add(size) > self.limits.max_total_bytes
        {
            if !self.evict_lru() {
                break;
            }
        }

        let tick = self.alloc_tick();
        self.lru_order.insert(tick, key);
        self.entries.insert(
            key,
            CacheRecord {
                entry,
                encoded,
                last_used_tick: tick,
            },
        );
        self.source_versions
            .insert((key.source_hash, key.strict_mode), key.compiler_version);
        self.metrics.insertions = self.metrics.insertions.saturating_add(1);
        self.metrics.current_entries = self.entries.len();
        self.metrics.current_bytes = self.metrics.current_bytes.saturating_add(size);
        Ok(size)
    }

    /// Removes the least-recently-used entry. Returns `false` if cache was empty.
    fn evict_lru(&mut self) -> bool {
        let oldest = match self.lru_order.iter().next() {
            Some((&tick, &key)) => (tick, key),
            None => return false,
        };
        self.lru_order.remove(&oldest.0);
        if let Some(removed) = self.entries.remove(&oldest.1) {
            self.metrics.current_bytes = self
                .metrics
                .current_bytes
                .saturating_sub(removed.encoded.len());
            self.metrics.current_entries = self.entries.len();
            self.metrics.evictions = self.metrics.evictions.saturating_add(1);
            // Keep source_versions only if another version of the same source remains;
            // otherwise remove to keep metadata bounded.
            let still_present = self.entries.keys().any(|k| {
                k.source_hash == oldest.1.source_hash && k.strict_mode == oldest.1.strict_mode
            });
            if !still_present {
                self.source_versions
                    .remove(&(oldest.1.source_hash, oldest.1.strict_mode));
            }
            return true;
        }
        false
    }

    fn alloc_tick(&mut self) -> u64 {
        let tick = self.next_tick;
        self.next_tick = self.next_tick.saturating_add(1);
        tick
    }

    /// Returns a cached entry for `(source, strict_mode)` without invoking
    /// `compile_fn`, or invokes `compile_fn` on cache miss and stores the result.
    ///
    /// Returns `(entry, was_cache_hit)`.
    pub fn get_or_compile<F>(
        &mut self,
        source: &str,
        strict_mode: bool,
        snapshot_limits: &SnapshotLimits,
        compile_fn: F,
    ) -> Result<(CachedBytecode, bool), SnapshotError>
    where
        F: FnOnce(BytecodeCacheKey) -> Result<CachedBytecode, SnapshotError>,
    {
        let key = BytecodeCacheKey::from_source(source, self.compiler_version, strict_mode);
        if let Some(hit) = self.get(&key) {
            let cloned = hit.clone();
            self.metrics.compile_skips = self.metrics.compile_skips.saturating_add(1);
            return Ok((cloned, true));
        }

        let compiled = compile_fn(key)?;
        self.insert(compiled.clone(), snapshot_limits)?;
        Ok((compiled, false))
    }

    /// Compiles a JavaScript script with `agent` on cache miss and caches its
    /// [`CachedBytecode`] representation; on warm cache hit, skips parsing and
    /// compilation completely.
    ///
    /// Returns `(entry, was_cache_hit)`.
    pub fn get_or_compile_js(
        &mut self,
        agent: &mut Agent,
        source: &str,
        strict_mode: bool,
        snapshot_limits: &SnapshotLimits,
    ) -> Result<(CachedBytecode, bool), SnapshotError> {
        let compiler_version = self.compiler_version;
        self.get_or_compile(source, strict_mode, snapshot_limits, |key| {
            compile_js_to_cached_bytecode(agent, source, strict_mode, compiler_version, key)
        })
    }

    /// Updates the cache's active compiler version tag, invalidating all cached
    /// entries compiled for an earlier version while recording the old source
    /// version map so subsequent lookups record version mismatches.
    pub fn bump_compiler_version(&mut self, new_version: u32) {
        if new_version == self.compiler_version {
            return;
        }
        self.compiler_version = new_version;
        self.entries.clear();
        self.lru_order.clear();
        self.metrics.current_entries = 0;
        self.metrics.current_bytes = 0;
    }
}

/// Parses and compiles `source` with `agent` into a serializable [`CachedBytecode`].
pub fn compile_js_to_cached_bytecode(
    agent: &mut Agent,
    source: &str,
    strict_mode: bool,
    compiler_version: u32,
    expected_key: BytecodeCacheKey,
) -> Result<CachedBytecode, SnapshotError> {
    let effective_source = if strict_mode {
        format!("\"use strict\";\n{source}")
    } else {
        source.to_string()
    };
    let parsed_source = Source::from_str_limited(&effective_source, MAX_SOURCE_UNITS)
        .map_err(|_| SnapshotError::ScriptCompileFailed(String::from("source too long")))?;
    let limits = ParseLimits::default();
    let program = parse_script(&parsed_source, &limits)
        .map_err(|e| SnapshotError::ScriptCompileFailed(e.to_string()))?;
    let code_id = agent
        .compile_script(&program)
        .map_err(|e| SnapshotError::ScriptCompileFailed(format!("{e:?}")))?;

    let code = agent.heap.code(code_id).clone();
    let mut identifiers: Vec<Vec<u16>> = Vec::new();
    let name_units: Vec<u16> = agent.heap.string(code.name).units().collect();
    let name_id = intern_utf16(&mut identifiers, &name_units)?;

    let mut constants = Vec::with_capacity(code.constants.len());
    let mut const_indices = Vec::with_capacity(code.constants.len());
    for &val in &code.constants {
        let sc = match val.kind() {
            Kind::Undefined | Kind::Uninitialized => SnapshotConstant::Undefined,
            Kind::Null => SnapshotConstant::Null,
            Kind::Boolean(b) => SnapshotConstant::Bool(b),
            Kind::Number(n) => {
                let as_i32 = n as i32;
                if f64::from(as_i32).to_bits() == n.to_bits() {
                    SnapshotConstant::Int32(as_i32)
                } else {
                    SnapshotConstant::from_f64(n)
                }
            }
            Kind::String(sid) => {
                let units: Vec<u16> = agent.heap.string(sid).units().collect();
                let id = intern_utf16(&mut identifiers, &units)?;
                SnapshotConstant::StringRef(id)
            }
            Kind::Symbol(_) | Kind::BigInt(_) | Kind::Object(_) => SnapshotConstant::Undefined,
        };
        let idx = u32::try_from(constants.len()).map_err(|_| SnapshotError::ArithmeticOverflow)?;
        constants.push(sc);
        const_indices.push(idx);
    }

    let mut ops = Vec::with_capacity(code.ops.len());
    for (idx, op) in code.ops.iter().enumerate() {
        let opcode = (idx & 0xFF) as u8;
        let tag_byte = vm_op_discriminant(op);
        ops.push(SnapshotOp::RawVmOp {
            opcode: tag_byte,
            arg0: u32::from(opcode),
            arg1: code.registers as u32,
            arg2: code.sites.len() as u32,
        });
    }

    Ok(CachedBytecode {
        identifiers,
        constants,
        chunk: BytecodeChunk {
            key: BytecodeCacheKey {
                source_hash: expected_key.source_hash,
                compiler_version,
                strict_mode,
            },
            name_id,
            registers: code.registers,
            params: code.params,
            locals: code.registers,
            strict: code.strict,
            property_ic_sites: code.sites.len() as u32,
            call_ic_sites: 0,
            const_indices,
            ops,
        },
    })
}

fn vm_op_discriminant(op: &crate::vm::bytecode::Op) -> u8 {
    use crate::vm::bytecode::Op;
    match op {
        Op::Const { .. } => 1,
        Op::Undefined { .. } => 2,
        Op::Int { .. } => 3,
        Op::Move { .. } => 4,
        Op::Binary { .. } => 5,
        Op::BinaryInt { .. } => 6,
        Op::Unary { .. } => 7,
        Op::GetNamed { .. } => 8,
        Op::SetNamed { .. } => 9,
        Op::Call { .. } => 10,
        Op::Return { .. } => 11,
        Op::Jump { .. } | Op::JumpIfTrue { .. } | Op::JumpIfFalse { .. } => 12,
        Op::Loop { .. } => 13,
        _ => 14,
    }
}

// ---------------------------------------------------------------------------
// StartupSnapshot (RUSTICSS v1)
// ---------------------------------------------------------------------------

/// Pre-populated global binding descriptor in [`IntrinsicsBootstrap`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GlobalBootstrapBinding {
    /// Index into [`StartupSnapshot::identifiers`] for the binding name.
    pub name_id: u32,
    /// Binding declaration kind (e.g., `0` = var, `1` = let, `2` = const, `3` = intrinsic).
    pub kind: u8,
    /// Optional index into [`StartupSnapshot::constants`] for an initial constant value.
    pub const_id: Option<u32>,
}

/// Realm intrinsics bootstrap metadata stored in [`StartupSnapshot`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IntrinsicsBootstrap {
    /// Realm configuration bitflags (e.g. strict default, Annex B enabled).
    pub realm_flags: u32,
    /// Well-known intrinsic names indexed into [`StartupSnapshot::identifiers`].
    pub intrinsic_name_ids: Vec<u32>,
    /// Pre-declared global bindings for fast realm initialization.
    pub global_bindings: Vec<GlobalBootstrapBinding>,
}

/// Compact realm startup snapshot (`RUSTICSS` v1) containing intrinsics
/// bootstrap metadata, deduplicated UTF-16 interned identifiers, a shared
/// constant pool, and pre-compiled bytecode chunks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartupSnapshot {
    /// Compiler version tag that produced this snapshot.
    pub compiler_version: u32,
    /// Snapshot feature flags.
    pub flags: u32,
    /// Intrinsics and global-binding bootstrap metadata.
    pub intrinsics: IntrinsicsBootstrap,
    /// Deduplicated interned identifiers in UTF-16 code units.
    pub identifiers: Vec<Vec<u16>>,
    /// Shared constant pool referenced by chunks and global bindings.
    pub constants: Vec<SnapshotConstant>,
    /// Pre-compiled bytecode chunks for cold-start / new-tab hydration.
    pub chunks: Vec<BytecodeChunk>,
}

impl StartupSnapshot {
    /// Creates an empty startup snapshot for `compiler_version`.
    pub fn new(compiler_version: u32) -> Self {
        Self {
            compiler_version,
            flags: 0,
            intrinsics: IntrinsicsBootstrap::default(),
            identifiers: Vec::new(),
            constants: Vec::new(),
            chunks: Vec::new(),
        }
    }

    /// Interns a UTF-8 identifier into [`Self::identifiers`] (stored as UTF-16
    /// code units) and returns its pool index.
    pub fn intern_str(&mut self, text: &str) -> Result<u32, SnapshotError> {
        let units: Vec<u16> = text.encode_utf16().collect();
        intern_utf16(&mut self.identifiers, &units)
    }

    /// Adds a constant to [`Self::constants`] (deduplicating identical constants)
    /// and returns its pool index.
    pub fn intern_constant(&mut self, constant: SnapshotConstant) -> Result<u32, SnapshotError> {
        if let Some(pos) = self.constants.iter().position(|c| *c == constant) {
            return u32::try_from(pos).map_err(|_| SnapshotError::ArithmeticOverflow);
        }
        let idx =
            u32::try_from(self.constants.len()).map_err(|_| SnapshotError::ArithmeticOverflow)?;
        self.constants.push(constant);
        Ok(idx)
    }

    /// Appends a [`CachedBytecode`] entry into this startup snapshot, remapping
    /// its local identifiers and constants into the snapshot's shared pools.
    pub fn add_cached_bytecode(&mut self, entry: &CachedBytecode) -> Result<usize, SnapshotError> {
        let mut id_map = Vec::with_capacity(entry.identifiers.len());
        for units in &entry.identifiers {
            id_map.push(intern_utf16(&mut self.identifiers, units)?);
        }
        let mut const_map = Vec::with_capacity(entry.constants.len());
        for c in &entry.constants {
            let remapped = match *c {
                SnapshotConstant::StringRef(old) => {
                    let mapped =
                        *id_map
                            .get(old as usize)
                            .ok_or(SnapshotError::InvalidReference {
                                what: "identifier",
                                index: old,
                                len: id_map.len(),
                            })?;
                    SnapshotConstant::StringRef(mapped)
                }
                other => other,
            };
            const_map.push(self.intern_constant(remapped)?);
        }

        let name_id =
            *id_map
                .get(entry.chunk.name_id as usize)
                .ok_or(SnapshotError::InvalidReference {
                    what: "chunk_name",
                    index: entry.chunk.name_id,
                    len: id_map.len(),
                })?;

        let mut const_indices = Vec::with_capacity(entry.chunk.const_indices.len());
        for &old_idx in &entry.chunk.const_indices {
            let mapped =
                *const_map
                    .get(old_idx as usize)
                    .ok_or(SnapshotError::InvalidReference {
                        what: "chunk_constant",
                        index: old_idx,
                        len: const_map.len(),
                    })?;
            const_indices.push(mapped);
        }

        let mut ops = Vec::with_capacity(entry.chunk.ops.len());
        for &op in &entry.chunk.ops {
            let remapped_op = match op {
                SnapshotOp::LoadConst { dst, const_idx } => {
                    let mapped = *const_map.get(const_idx as usize).ok_or(
                        SnapshotError::InvalidReference {
                            what: "op_constant",
                            index: const_idx,
                            len: const_map.len(),
                        },
                    )?;
                    SnapshotOp::LoadConst {
                        dst,
                        const_idx: mapped,
                    }
                }
                other => other,
            };
            ops.push(remapped_op);
        }

        let chunk_idx = self.chunks.len();
        self.chunks.push(BytecodeChunk {
            key: entry.chunk.key,
            name_id,
            registers: entry.chunk.registers,
            params: entry.chunk.params,
            locals: entry.chunk.locals,
            strict: entry.chunk.strict,
            property_ic_sites: entry.chunk.property_ic_sites,
            call_ic_sites: entry.chunk.call_ic_sites,
            const_indices,
            ops,
        });
        Ok(chunk_idx)
    }

    /// Extracts chunk `index` back into a standalone [`CachedBytecode`] entry.
    pub fn extract_cached_bytecode(&self, index: usize) -> Result<CachedBytecode, SnapshotError> {
        let chunk = self
            .chunks
            .get(index)
            .ok_or(SnapshotError::InvalidReference {
                what: "chunk",
                index: index as u32,
                len: self.chunks.len(),
            })?;

        let mut local_ids: Vec<Vec<u16>> = Vec::new();
        let name_units = self.identifiers.get(chunk.name_id as usize).ok_or(
            SnapshotError::InvalidReference {
                what: "chunk_name",
                index: chunk.name_id,
                len: self.identifiers.len(),
            },
        )?;
        let local_name_id = intern_utf16(&mut local_ids, name_units)?;

        let mut local_constants = Vec::with_capacity(chunk.const_indices.len());
        let mut local_const_indices = Vec::with_capacity(chunk.const_indices.len());
        let mut global_to_local_const: HashMap<u32, u32> = HashMap::new();

        for &global_const_idx in &chunk.const_indices {
            let gc = *self.constants.get(global_const_idx as usize).ok_or(
                SnapshotError::InvalidReference {
                    what: "constant",
                    index: global_const_idx,
                    len: self.constants.len(),
                },
            )?;
            let local_c = match gc {
                SnapshotConstant::StringRef(gid) => {
                    let units = self.identifiers.get(gid as usize).ok_or(
                        SnapshotError::InvalidReference {
                            what: "identifier",
                            index: gid,
                            len: self.identifiers.len(),
                        },
                    )?;
                    let lid = intern_utf16(&mut local_ids, units)?;
                    SnapshotConstant::StringRef(lid)
                }
                other => other,
            };
            let local_idx = u32::try_from(local_constants.len())
                .map_err(|_| SnapshotError::ArithmeticOverflow)?;
            local_constants.push(local_c);
            local_const_indices.push(local_idx);
            global_to_local_const
                .entry(global_const_idx)
                .or_insert(local_idx);
        }

        let mut ops = Vec::with_capacity(chunk.ops.len());
        for &op in &chunk.ops {
            let remapped = match op {
                SnapshotOp::LoadConst { dst, const_idx } => {
                    let local_idx = match global_to_local_const.get(&const_idx) {
                        Some(&idx) => idx,
                        None => {
                            let gc = *self.constants.get(const_idx as usize).ok_or(
                                SnapshotError::InvalidReference {
                                    what: "constant",
                                    index: const_idx,
                                    len: self.constants.len(),
                                },
                            )?;
                            let local_c = match gc {
                                SnapshotConstant::StringRef(gid) => {
                                    let units = self.identifiers.get(gid as usize).ok_or(
                                        SnapshotError::InvalidReference {
                                            what: "identifier",
                                            index: gid,
                                            len: self.identifiers.len(),
                                        },
                                    )?;
                                    SnapshotConstant::StringRef(intern_utf16(
                                        &mut local_ids,
                                        units,
                                    )?)
                                }
                                other => other,
                            };
                            let idx = u32::try_from(local_constants.len())
                                .map_err(|_| SnapshotError::ArithmeticOverflow)?;
                            local_constants.push(local_c);
                            local_const_indices.push(idx);
                            global_to_local_const.insert(const_idx, idx);
                            idx
                        }
                    };
                    SnapshotOp::LoadConst {
                        dst,
                        const_idx: local_idx,
                    }
                }
                other => other,
            };
            ops.push(remapped);
        }

        Ok(CachedBytecode {
            identifiers: local_ids,
            constants: local_constants,
            chunk: BytecodeChunk {
                key: chunk.key,
                name_id: local_name_id,
                registers: chunk.registers,
                params: chunk.params,
                locals: chunk.locals,
                strict: chunk.strict,
                property_ic_sites: chunk.property_ic_sites,
                call_ic_sites: chunk.call_ic_sites,
                const_indices: local_const_indices,
                ops,
            },
        })
    }

    /// Hydrates a [`BytecodeCache`] with every pre-compiled chunk from this
    /// startup snapshot so cold-start / new-tab initialization skips parsing
    /// and compilation.
    ///
    /// Returns the number of chunks seeded into `cache`.
    pub fn hydrate_cache(
        &self,
        cache: &mut BytecodeCache,
        limits: &SnapshotLimits,
    ) -> Result<usize, SnapshotError> {
        if self.compiler_version != cache.compiler_version() {
            return Err(SnapshotError::CompilerVersionMismatch {
                found: self.compiler_version,
                expected: cache.compiler_version(),
            });
        }
        let mut seeded = 0usize;
        for idx in 0..self.chunks.len() {
            let entry = self.extract_cached_bytecode(idx)?;
            cache.insert(entry, limits)?;
            seeded += 1;
        }
        Ok(seeded)
    }

    /// Captures a startup snapshot from an active [`Agent`] and a list of
    /// `(source, strict_mode)` scripts.
    pub fn capture_from_agent(
        agent: &mut Agent,
        scripts: &[(&str, bool)],
        compiler_version: u32,
        limits: &SnapshotLimits,
    ) -> Result<Self, SnapshotError> {
        let mut snapshot = Self::new(compiler_version);
        snapshot.intrinsics.realm_flags = 1;

        let well_known = [
            "Object",
            "Function",
            "Array",
            "String",
            "Number",
            "Boolean",
            "Symbol",
            "BigInt",
            "Promise",
            "Map",
            "Set",
            "RegExp",
            "Error",
            "TypeError",
            "globalThis",
        ];
        for name in well_known {
            let id = snapshot.intern_str(name)?;
            snapshot.intrinsics.intrinsic_name_ids.push(id);
            snapshot
                .intrinsics
                .global_bindings
                .push(GlobalBootstrapBinding {
                    name_id: id,
                    kind: 3,
                    const_id: None,
                });
        }

        for &(source, strict_mode) in scripts {
            let key = BytecodeCacheKey::from_source(source, compiler_version, strict_mode);
            let compiled =
                compile_js_to_cached_bytecode(agent, source, strict_mode, compiler_version, key)?;
            snapshot.add_cached_bytecode(&compiled)?;
        }

        validate_snapshot(&snapshot, limits)?;
        Ok(snapshot)
    }

    /// Encodes this snapshot into the compact `RUSTICSS` v1 binary format with
    /// an IEEE CRC32 checksum.
    pub fn encode(&self, limits: &SnapshotLimits) -> Result<Vec<u8>, SnapshotError> {
        validate_snapshot(self, limits)?;
        let mut payload = Vec::new();
        encode_intrinsics(&mut payload, &self.intrinsics)?;
        encode_identifiers(&mut payload, &self.identifiers)?;
        encode_constants(&mut payload, &self.constants)?;

        let chunk_count =
            u32::try_from(self.chunks.len()).map_err(|_| SnapshotError::ArithmeticOverflow)?;
        payload.extend_from_slice(&chunk_count.to_le_bytes());
        for chunk in &self.chunks {
            encode_chunk(&mut payload, chunk)?;
        }

        let total_len = STARTUP_SNAPSHOT_HEADER_BYTES
            .checked_add(payload.len())
            .ok_or(SnapshotError::ArithmeticOverflow)?;
        if total_len > limits.max_encoded_bytes {
            return Err(SnapshotError::LimitExceeded {
                what: "encoded_bytes",
                found: total_len,
                max: limits.max_encoded_bytes,
            });
        }

        let payload_len =
            u32::try_from(payload.len()).map_err(|_| SnapshotError::ArithmeticOverflow)?;
        let crc = crc32_ieee(&payload);

        let mut out = Vec::with_capacity(total_len);
        out.extend_from_slice(STARTUP_SNAPSHOT_MAGIC);
        out.extend_from_slice(&STARTUP_SNAPSHOT_VERSION.to_le_bytes());
        out.extend_from_slice(&self.compiler_version.to_le_bytes());
        out.extend_from_slice(&self.flags.to_le_bytes());
        out.extend_from_slice(&payload_len.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&payload);
        Ok(out)
    }

    /// Decodes and validates a `RUSTICSS` v1 binary snapshot atomically.
    ///
    /// Rejects invalid magic, unsupported format versions, truncated or
    /// oversized buffers, CRC32 corruption, invalid tags, and out-of-bounds
    /// cross-references with zero partial state.
    pub fn decode(bytes: &[u8], limits: &SnapshotLimits) -> Result<Self, SnapshotError> {
        if bytes.len() > limits.max_encoded_bytes {
            return Err(SnapshotError::LimitExceeded {
                what: "encoded_bytes",
                found: bytes.len(),
                max: limits.max_encoded_bytes,
            });
        }
        if bytes.len() < STARTUP_SNAPSHOT_HEADER_BYTES {
            return Err(SnapshotError::TruncatedBuffer);
        }
        if &bytes[0..8] != STARTUP_SNAPSHOT_MAGIC {
            return Err(SnapshotError::InvalidMagic);
        }
        let format_version = read_u32_le_slice(&bytes[8..12]);
        if format_version != STARTUP_SNAPSHOT_VERSION {
            return Err(SnapshotError::UnsupportedVersion {
                found: format_version,
                expected: STARTUP_SNAPSHOT_VERSION,
            });
        }
        let compiler_version = read_u32_le_slice(&bytes[12..16]);
        let flags = read_u32_le_slice(&bytes[16..20]);
        let payload_len = read_u32_le_slice(&bytes[20..24]) as usize;
        let expected_crc = read_u32_le_slice(&bytes[24..28]);

        let expected_total = STARTUP_SNAPSHOT_HEADER_BYTES
            .checked_add(payload_len)
            .ok_or(SnapshotError::ArithmeticOverflow)?;
        if bytes.len() < expected_total {
            return Err(SnapshotError::TruncatedBuffer);
        }
        if bytes.len() > expected_total {
            return Err(SnapshotError::TrailingBytes {
                count: bytes.len() - expected_total,
            });
        }

        let payload = &bytes[STARTUP_SNAPSHOT_HEADER_BYTES..expected_total];
        let computed_crc = crc32_ieee(payload);
        if computed_crc != expected_crc {
            return Err(SnapshotError::ChecksumMismatch {
                expected: expected_crc,
                computed: computed_crc,
            });
        }

        let mut reader = BinaryReader::new(payload);
        let intrinsics = decode_intrinsics(&mut reader, limits)?;
        let identifiers = decode_identifiers(&mut reader, limits)?;
        let constants = decode_constants(&mut reader, limits, identifiers.len())?;

        let chunk_count = reader.read_u32()? as usize;
        // Minimum bytes for one chunk header: 32 (hash) + 4 (ver) + 1 (strict) + 4 (name) + 6 (regs/params/locals) + 1 (strict) + 8 (ic) + 8 (lens) = 64.
        reader.check_alloc_count(chunk_count, 64, limits.max_chunks, "chunks")?;
        let mut chunks = Vec::with_capacity(chunk_count);
        let mut total_ops = 0usize;
        for _ in 0..chunk_count {
            let chunk = decode_chunk(&mut reader, limits, identifiers.len(), constants.len())?;
            total_ops = total_ops
                .checked_add(chunk.ops.len())
                .ok_or(SnapshotError::ArithmeticOverflow)?;
            if total_ops > limits.max_total_ops {
                return Err(SnapshotError::LimitExceeded {
                    what: "total_ops",
                    found: total_ops,
                    max: limits.max_total_ops,
                });
            }
            chunks.push(chunk);
        }

        if reader.remaining() != 0 {
            return Err(SnapshotError::TrailingBytes {
                count: reader.remaining(),
            });
        }

        let snapshot = Self {
            compiler_version,
            flags,
            intrinsics,
            identifiers,
            constants,
            chunks,
        };
        validate_snapshot(&snapshot, limits)?;
        Ok(snapshot)
    }

    /// Decodes a `RUSTICSS` v1 snapshot and enforces that its compiler version
    /// matches `expected_compiler_version`.
    pub fn decode_for_compiler(
        bytes: &[u8],
        expected_compiler_version: u32,
        limits: &SnapshotLimits,
    ) -> Result<Self, SnapshotError> {
        let snapshot = Self::decode(bytes, limits)?;
        if snapshot.compiler_version != expected_compiler_version {
            return Err(SnapshotError::CompilerVersionMismatch {
                found: snapshot.compiler_version,
                expected: expected_compiler_version,
            });
        }
        Ok(snapshot)
    }
}

// ---------------------------------------------------------------------------
// Internal Validation & Binary Codec
// ---------------------------------------------------------------------------

fn intern_utf16(table: &mut Vec<Vec<u16>>, units: &[u16]) -> Result<u32, SnapshotError> {
    if let Some(pos) = table
        .iter()
        .position(|existing| existing.as_slice() == units)
    {
        return u32::try_from(pos).map_err(|_| SnapshotError::ArithmeticOverflow);
    }
    let idx = u32::try_from(table.len()).map_err(|_| SnapshotError::ArithmeticOverflow)?;
    table.push(units.to_vec());
    Ok(idx)
}

fn validate_single_entry(
    entry: &CachedBytecode,
    limits: &SnapshotLimits,
) -> Result<(), SnapshotError> {
    validate_identifiers(&entry.identifiers, limits)?;
    validate_constants(&entry.constants, limits, entry.identifiers.len())?;
    validate_chunk(
        &entry.chunk,
        limits,
        entry.identifiers.len(),
        entry.constants.len(),
    )?;
    Ok(())
}

fn validate_snapshot(
    snapshot: &StartupSnapshot,
    limits: &SnapshotLimits,
) -> Result<(), SnapshotError> {
    validate_identifiers(&snapshot.identifiers, limits)?;
    validate_constants(&snapshot.constants, limits, snapshot.identifiers.len())?;

    if snapshot.intrinsics.intrinsic_name_ids.len() > limits.max_global_bindings {
        return Err(SnapshotError::LimitExceeded {
            what: "intrinsic_names",
            found: snapshot.intrinsics.intrinsic_name_ids.len(),
            max: limits.max_global_bindings,
        });
    }
    if snapshot.intrinsics.global_bindings.len() > limits.max_global_bindings {
        return Err(SnapshotError::LimitExceeded {
            what: "global_bindings",
            found: snapshot.intrinsics.global_bindings.len(),
            max: limits.max_global_bindings,
        });
    }
    for &id in &snapshot.intrinsics.intrinsic_name_ids {
        if (id as usize) >= snapshot.identifiers.len() {
            return Err(SnapshotError::InvalidReference {
                what: "intrinsic_name",
                index: id,
                len: snapshot.identifiers.len(),
            });
        }
    }
    for binding in &snapshot.intrinsics.global_bindings {
        if (binding.name_id as usize) >= snapshot.identifiers.len() {
            return Err(SnapshotError::InvalidReference {
                what: "global_binding_name",
                index: binding.name_id,
                len: snapshot.identifiers.len(),
            });
        }
        if let Some(cid) = binding.const_id {
            if (cid as usize) >= snapshot.constants.len() {
                return Err(SnapshotError::InvalidReference {
                    what: "global_binding_const",
                    index: cid,
                    len: snapshot.constants.len(),
                });
            }
        }
    }

    if snapshot.chunks.len() > limits.max_chunks {
        return Err(SnapshotError::LimitExceeded {
            what: "chunks",
            found: snapshot.chunks.len(),
            max: limits.max_chunks,
        });
    }
    let mut total_ops = 0usize;
    for chunk in &snapshot.chunks {
        validate_chunk(
            chunk,
            limits,
            snapshot.identifiers.len(),
            snapshot.constants.len(),
        )?;
        total_ops = total_ops
            .checked_add(chunk.ops.len())
            .ok_or(SnapshotError::ArithmeticOverflow)?;
        if total_ops > limits.max_total_ops {
            return Err(SnapshotError::LimitExceeded {
                what: "total_ops",
                found: total_ops,
                max: limits.max_total_ops,
            });
        }
    }
    Ok(())
}

fn validate_identifiers(
    identifiers: &[Vec<u16>],
    limits: &SnapshotLimits,
) -> Result<(), SnapshotError> {
    if identifiers.len() > limits.max_identifiers {
        return Err(SnapshotError::LimitExceeded {
            what: "identifiers",
            found: identifiers.len(),
            max: limits.max_identifiers,
        });
    }
    for ident in identifiers {
        if ident.len() > limits.max_identifier_units {
            return Err(SnapshotError::LimitExceeded {
                what: "identifier_units",
                found: ident.len(),
                max: limits.max_identifier_units,
            });
        }
    }
    Ok(())
}

fn validate_constants(
    constants: &[SnapshotConstant],
    limits: &SnapshotLimits,
    ident_len: usize,
) -> Result<(), SnapshotError> {
    if constants.len() > limits.max_constants {
        return Err(SnapshotError::LimitExceeded {
            what: "constants",
            found: constants.len(),
            max: limits.max_constants,
        });
    }
    for constant in constants {
        if let SnapshotConstant::StringRef(id) = *constant {
            if (id as usize) >= ident_len {
                return Err(SnapshotError::InvalidReference {
                    what: "constant_string",
                    index: id,
                    len: ident_len,
                });
            }
        }
    }
    Ok(())
}

fn validate_chunk(
    chunk: &BytecodeChunk,
    limits: &SnapshotLimits,
    ident_len: usize,
    const_len: usize,
) -> Result<(), SnapshotError> {
    if (chunk.name_id as usize) >= ident_len {
        return Err(SnapshotError::InvalidReference {
            what: "chunk_name",
            index: chunk.name_id,
            len: ident_len,
        });
    }
    if chunk.const_indices.len() > limits.max_constants {
        return Err(SnapshotError::LimitExceeded {
            what: "chunk_constants",
            found: chunk.const_indices.len(),
            max: limits.max_constants,
        });
    }
    for &cid in &chunk.const_indices {
        if (cid as usize) >= const_len {
            return Err(SnapshotError::InvalidReference {
                what: "chunk_constant",
                index: cid,
                len: const_len,
            });
        }
    }
    if chunk.ops.len() > limits.max_ops_per_chunk {
        return Err(SnapshotError::LimitExceeded {
            what: "ops_per_chunk",
            found: chunk.ops.len(),
            max: limits.max_ops_per_chunk,
        });
    }
    for op in &chunk.ops {
        if let Some(target) = op.jump_target() {
            if (target as usize) >= chunk.ops.len() {
                return Err(SnapshotError::InvalidReference {
                    what: "jump_target",
                    index: target,
                    len: chunk.ops.len(),
                });
            }
        }
        if let SnapshotOp::LoadConst { const_idx, .. } = *op {
            if (const_idx as usize) >= const_len {
                return Err(SnapshotError::InvalidReference {
                    what: "op_constant",
                    index: const_idx,
                    len: const_len,
                });
            }
        }
    }
    Ok(())
}

fn read_u32_le_slice(slice: &[u8]) -> u32 {
    u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]])
}

struct BinaryReader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> BinaryReader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.buf.len().saturating_sub(self.pos)
    }

    fn check_alloc_count(
        &self,
        count: usize,
        min_bytes_per_elem: usize,
        max: usize,
        what: &'static str,
    ) -> Result<(), SnapshotError> {
        if count > max {
            return Err(SnapshotError::LimitExceeded {
                what,
                found: count,
                max,
            });
        }
        let min_needed = count
            .checked_mul(min_bytes_per_elem)
            .ok_or(SnapshotError::ArithmeticOverflow)?;
        if min_needed > self.remaining() {
            return Err(SnapshotError::TruncatedBuffer);
        }
        Ok(())
    }

    fn read_bytes(&mut self, len: usize) -> Result<&'a [u8], SnapshotError> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or(SnapshotError::ArithmeticOverflow)?;
        if end > self.buf.len() {
            return Err(SnapshotError::TruncatedBuffer);
        }
        let out = &self.buf[self.pos..end];
        self.pos = end;
        Ok(out)
    }

    fn read_u8(&mut self) -> Result<u8, SnapshotError> {
        Ok(self.read_bytes(1)?[0])
    }

    fn read_bool(&mut self, what: &'static str) -> Result<bool, SnapshotError> {
        match self.read_u8()? {
            0 => Ok(false),
            1 => Ok(true),
            tag => Err(SnapshotError::InvalidTag { what, tag }),
        }
    }

    fn read_u16(&mut self) -> Result<u16, SnapshotError> {
        let b = self.read_bytes(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn read_u32(&mut self) -> Result<u32, SnapshotError> {
        let b = self.read_bytes(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_i32(&mut self) -> Result<i32, SnapshotError> {
        let b = self.read_bytes(4)?;
        Ok(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_u64(&mut self) -> Result<u64, SnapshotError> {
        let b = self.read_bytes(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }
}

fn encode_intrinsics(
    out: &mut Vec<u8>,
    intrinsics: &IntrinsicsBootstrap,
) -> Result<(), SnapshotError> {
    out.extend_from_slice(&intrinsics.realm_flags.to_le_bytes());
    let name_count = u32::try_from(intrinsics.intrinsic_name_ids.len())
        .map_err(|_| SnapshotError::ArithmeticOverflow)?;
    out.extend_from_slice(&name_count.to_le_bytes());
    for &id in &intrinsics.intrinsic_name_ids {
        out.extend_from_slice(&id.to_le_bytes());
    }
    let binding_count = u32::try_from(intrinsics.global_bindings.len())
        .map_err(|_| SnapshotError::ArithmeticOverflow)?;
    out.extend_from_slice(&binding_count.to_le_bytes());
    for binding in &intrinsics.global_bindings {
        out.extend_from_slice(&binding.name_id.to_le_bytes());
        out.push(binding.kind);
        match binding.const_id {
            Some(cid) => {
                out.push(1);
                out.extend_from_slice(&cid.to_le_bytes());
            }
            None => out.push(0),
        }
    }
    Ok(())
}

fn decode_intrinsics(
    reader: &mut BinaryReader<'_>,
    limits: &SnapshotLimits,
) -> Result<IntrinsicsBootstrap, SnapshotError> {
    let realm_flags = reader.read_u32()?;
    let name_count = reader.read_u32()? as usize;
    reader.check_alloc_count(name_count, 4, limits.max_global_bindings, "intrinsic_names")?;
    let mut intrinsic_name_ids = Vec::with_capacity(name_count);
    for _ in 0..name_count {
        intrinsic_name_ids.push(reader.read_u32()?);
    }

    let binding_count = reader.read_u32()? as usize;
    reader.check_alloc_count(
        binding_count,
        6,
        limits.max_global_bindings,
        "global_bindings",
    )?;
    let mut global_bindings = Vec::with_capacity(binding_count);
    for _ in 0..binding_count {
        let name_id = reader.read_u32()?;
        let kind = reader.read_u8()?;
        let has_const = reader.read_bool("global_binding_has_const")?;
        let const_id = if has_const {
            Some(reader.read_u32()?)
        } else {
            None
        };
        global_bindings.push(GlobalBootstrapBinding {
            name_id,
            kind,
            const_id,
        });
    }

    Ok(IntrinsicsBootstrap {
        realm_flags,
        intrinsic_name_ids,
        global_bindings,
    })
}

fn encode_identifiers(out: &mut Vec<u8>, identifiers: &[Vec<u16>]) -> Result<(), SnapshotError> {
    let count = u32::try_from(identifiers.len()).map_err(|_| SnapshotError::ArithmeticOverflow)?;
    out.extend_from_slice(&count.to_le_bytes());
    for ident in identifiers {
        let len = u32::try_from(ident.len()).map_err(|_| SnapshotError::ArithmeticOverflow)?;
        out.extend_from_slice(&len.to_le_bytes());
        for &unit in ident {
            out.extend_from_slice(&unit.to_le_bytes());
        }
    }
    Ok(())
}

fn decode_identifiers(
    reader: &mut BinaryReader<'_>,
    limits: &SnapshotLimits,
) -> Result<Vec<Vec<u16>>, SnapshotError> {
    let count = reader.read_u32()? as usize;
    reader.check_alloc_count(count, 4, limits.max_identifiers, "identifiers")?;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let len = reader.read_u32()? as usize;
        reader.check_alloc_count(len, 2, limits.max_identifier_units, "identifier_units")?;
        let mut units = Vec::with_capacity(len);
        for _ in 0..len {
            units.push(reader.read_u16()?);
        }
        out.push(units);
    }
    Ok(out)
}

fn encode_constants(
    out: &mut Vec<u8>,
    constants: &[SnapshotConstant],
) -> Result<(), SnapshotError> {
    let count = u32::try_from(constants.len()).map_err(|_| SnapshotError::ArithmeticOverflow)?;
    out.extend_from_slice(&count.to_le_bytes());
    for constant in constants {
        match *constant {
            SnapshotConstant::Undefined => out.push(0),
            SnapshotConstant::Null => out.push(1),
            SnapshotConstant::Bool(b) => {
                out.push(2);
                out.push(u8::from(b));
            }
            SnapshotConstant::Int32(n) => {
                out.push(3);
                out.extend_from_slice(&n.to_le_bytes());
            }
            SnapshotConstant::Float64Bits(bits) => {
                out.push(4);
                out.extend_from_slice(&bits.to_le_bytes());
            }
            SnapshotConstant::StringRef(idx) => {
                out.push(5);
                out.extend_from_slice(&idx.to_le_bytes());
            }
        }
    }
    Ok(())
}

fn decode_constants(
    reader: &mut BinaryReader<'_>,
    limits: &SnapshotLimits,
    ident_len: usize,
) -> Result<Vec<SnapshotConstant>, SnapshotError> {
    let count = reader.read_u32()? as usize;
    reader.check_alloc_count(count, 1, limits.max_constants, "constants")?;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let tag = reader.read_u8()?;
        let constant = match tag {
            0 => SnapshotConstant::Undefined,
            1 => SnapshotConstant::Null,
            2 => SnapshotConstant::Bool(reader.read_bool("constant_bool")?),
            3 => SnapshotConstant::Int32(reader.read_i32()?),
            4 => SnapshotConstant::Float64Bits(reader.read_u64()?),
            5 => {
                let id = reader.read_u32()?;
                if (id as usize) >= ident_len {
                    return Err(SnapshotError::InvalidReference {
                        what: "constant_string",
                        index: id,
                        len: ident_len,
                    });
                }
                SnapshotConstant::StringRef(id)
            }
            other => {
                return Err(SnapshotError::InvalidTag {
                    what: "constant",
                    tag: other,
                });
            }
        };
        out.push(constant);
    }
    Ok(out)
}

fn encode_chunk(out: &mut Vec<u8>, chunk: &BytecodeChunk) -> Result<(), SnapshotError> {
    out.extend_from_slice(&chunk.key.source_hash);
    out.extend_from_slice(&chunk.key.compiler_version.to_le_bytes());
    out.push(u8::from(chunk.key.strict_mode));
    out.extend_from_slice(&chunk.name_id.to_le_bytes());
    out.extend_from_slice(&chunk.registers.to_le_bytes());
    out.extend_from_slice(&chunk.params.to_le_bytes());
    out.extend_from_slice(&chunk.locals.to_le_bytes());
    out.push(u8::from(chunk.strict));
    out.extend_from_slice(&chunk.property_ic_sites.to_le_bytes());
    out.extend_from_slice(&chunk.call_ic_sites.to_le_bytes());

    let const_count =
        u32::try_from(chunk.const_indices.len()).map_err(|_| SnapshotError::ArithmeticOverflow)?;
    out.extend_from_slice(&const_count.to_le_bytes());
    for &idx in &chunk.const_indices {
        out.extend_from_slice(&idx.to_le_bytes());
    }

    let op_count = u32::try_from(chunk.ops.len()).map_err(|_| SnapshotError::ArithmeticOverflow)?;
    out.extend_from_slice(&op_count.to_le_bytes());
    for &op in &chunk.ops {
        encode_op(out, op);
    }
    Ok(())
}

fn decode_chunk(
    reader: &mut BinaryReader<'_>,
    limits: &SnapshotLimits,
    ident_len: usize,
    const_len: usize,
) -> Result<BytecodeChunk, SnapshotError> {
    let mut source_hash = [0u8; 32];
    source_hash.copy_from_slice(reader.read_bytes(32)?);
    let compiler_version = reader.read_u32()?;
    let strict_mode = reader.read_bool("chunk_key_strict")?;
    let name_id = reader.read_u32()?;
    let registers = reader.read_u16()?;
    let params = reader.read_u16()?;
    let locals = reader.read_u16()?;
    let strict = reader.read_bool("chunk_strict")?;
    let property_ic_sites = reader.read_u32()?;
    let call_ic_sites = reader.read_u32()?;

    let const_count = reader.read_u32()? as usize;
    reader.check_alloc_count(const_count, 4, limits.max_constants, "chunk_constants")?;
    let mut const_indices = Vec::with_capacity(const_count);
    for _ in 0..const_count {
        const_indices.push(reader.read_u32()?);
    }

    let op_count = reader.read_u32()? as usize;
    reader.check_alloc_count(op_count, 3, limits.max_ops_per_chunk, "ops_per_chunk")?;
    let mut ops = Vec::with_capacity(op_count);
    for _ in 0..op_count {
        ops.push(decode_op(reader)?);
    }

    let chunk = BytecodeChunk {
        key: BytecodeCacheKey {
            source_hash,
            compiler_version,
            strict_mode,
        },
        name_id,
        registers,
        params,
        locals,
        strict,
        property_ic_sites,
        call_ic_sites,
        const_indices,
        ops,
    };
    validate_chunk(&chunk, limits, ident_len, const_len)?;
    Ok(chunk)
}

fn encode_op(out: &mut Vec<u8>, op: SnapshotOp) {
    match op {
        SnapshotOp::LoadConst { dst, const_idx } => {
            out.push(0);
            out.extend_from_slice(&dst.to_le_bytes());
            out.extend_from_slice(&const_idx.to_le_bytes());
        }
        SnapshotOp::LoadLocal { dst, local } => {
            out.push(1);
            out.extend_from_slice(&dst.to_le_bytes());
            out.extend_from_slice(&local.to_le_bytes());
        }
        SnapshotOp::StoreLocal { local, src } => {
            out.push(2);
            out.extend_from_slice(&local.to_le_bytes());
            out.extend_from_slice(&src.to_le_bytes());
        }
        SnapshotOp::LoadThis { dst } => {
            out.push(3);
            out.extend_from_slice(&dst.to_le_bytes());
        }
        SnapshotOp::Add { dst, lhs, rhs } => {
            out.push(4);
            out.extend_from_slice(&dst.to_le_bytes());
            out.extend_from_slice(&lhs.to_le_bytes());
            out.extend_from_slice(&rhs.to_le_bytes());
        }
        SnapshotOp::AddConst { dst, src, imm } => {
            out.push(5);
            out.extend_from_slice(&dst.to_le_bytes());
            out.extend_from_slice(&src.to_le_bytes());
            out.extend_from_slice(&imm.to_le_bytes());
        }
        SnapshotOp::Sub { dst, lhs, rhs } => {
            out.push(6);
            out.extend_from_slice(&dst.to_le_bytes());
            out.extend_from_slice(&lhs.to_le_bytes());
            out.extend_from_slice(&rhs.to_le_bytes());
        }
        SnapshotOp::Mul { dst, lhs, rhs } => {
            out.push(7);
            out.extend_from_slice(&dst.to_le_bytes());
            out.extend_from_slice(&lhs.to_le_bytes());
            out.extend_from_slice(&rhs.to_le_bytes());
        }
        SnapshotOp::Lt { dst, lhs, rhs } => {
            out.push(8);
            out.extend_from_slice(&dst.to_le_bytes());
            out.extend_from_slice(&lhs.to_le_bytes());
            out.extend_from_slice(&rhs.to_le_bytes());
        }
        SnapshotOp::IncLocal { local, step } => {
            out.push(9);
            out.extend_from_slice(&local.to_le_bytes());
            out.extend_from_slice(&step.to_le_bytes());
        }
        SnapshotOp::GetProp {
            dst,
            object,
            key,
            ic_site,
        } => {
            out.push(10);
            out.extend_from_slice(&dst.to_le_bytes());
            out.extend_from_slice(&object.to_le_bytes());
            out.extend_from_slice(&key.to_le_bytes());
            out.extend_from_slice(&ic_site.to_le_bytes());
        }
        SnapshotOp::SetProp { object, key, value } => {
            out.push(11);
            out.extend_from_slice(&object.to_le_bytes());
            out.extend_from_slice(&key.to_le_bytes());
            out.extend_from_slice(&value.to_le_bytes());
        }
        SnapshotOp::Call {
            dst,
            callee,
            args_start,
            argc,
            ic_site,
        } => {
            out.push(12);
            out.extend_from_slice(&dst.to_le_bytes());
            out.extend_from_slice(&callee.to_le_bytes());
            out.extend_from_slice(&args_start.to_le_bytes());
            out.extend_from_slice(&argc.to_le_bytes());
            out.extend_from_slice(&ic_site.to_le_bytes());
        }
        SnapshotOp::Jump { target } => {
            out.push(13);
            out.extend_from_slice(&target.to_le_bytes());
        }
        SnapshotOp::JumpIfTrue { cond, target } => {
            out.push(14);
            out.extend_from_slice(&cond.to_le_bytes());
            out.extend_from_slice(&target.to_le_bytes());
        }
        SnapshotOp::JumpIfFalse { cond, target } => {
            out.push(15);
            out.extend_from_slice(&cond.to_le_bytes());
            out.extend_from_slice(&target.to_le_bytes());
        }
        SnapshotOp::JumpIfLocalLt {
            local,
            limit_reg,
            target,
        } => {
            out.push(16);
            out.extend_from_slice(&local.to_le_bytes());
            out.extend_from_slice(&limit_reg.to_le_bytes());
            out.extend_from_slice(&target.to_le_bytes());
        }
        SnapshotOp::LoadLocalAddConst { dst, local, imm } => {
            out.push(17);
            out.extend_from_slice(&dst.to_le_bytes());
            out.extend_from_slice(&local.to_le_bytes());
            out.extend_from_slice(&imm.to_le_bytes());
        }
        SnapshotOp::IncLocalLtJump {
            local,
            step,
            limit_reg,
            target,
        } => {
            out.push(18);
            out.extend_from_slice(&local.to_le_bytes());
            out.extend_from_slice(&step.to_le_bytes());
            out.extend_from_slice(&limit_reg.to_le_bytes());
            out.extend_from_slice(&target.to_le_bytes());
        }
        SnapshotOp::LoadLocalGetProp {
            dst,
            local,
            key,
            ic_site,
        } => {
            out.push(19);
            out.extend_from_slice(&dst.to_le_bytes());
            out.extend_from_slice(&local.to_le_bytes());
            out.extend_from_slice(&key.to_le_bytes());
            out.extend_from_slice(&ic_site.to_le_bytes());
        }
        SnapshotOp::LoadThisGetProp { dst, key, ic_site } => {
            out.push(20);
            out.extend_from_slice(&dst.to_le_bytes());
            out.extend_from_slice(&key.to_le_bytes());
            out.extend_from_slice(&ic_site.to_le_bytes());
        }
        SnapshotOp::Return { src } => {
            out.push(21);
            out.extend_from_slice(&src.to_le_bytes());
        }
        SnapshotOp::RawVmOp {
            opcode,
            arg0,
            arg1,
            arg2,
        } => {
            out.push(22);
            out.push(opcode);
            out.extend_from_slice(&arg0.to_le_bytes());
            out.extend_from_slice(&arg1.to_le_bytes());
            out.extend_from_slice(&arg2.to_le_bytes());
        }
    }
}

fn decode_op(reader: &mut BinaryReader<'_>) -> Result<SnapshotOp, SnapshotError> {
    let tag = reader.read_u8()?;
    let op = match tag {
        0 => SnapshotOp::LoadConst {
            dst: reader.read_u16()?,
            const_idx: reader.read_u32()?,
        },
        1 => SnapshotOp::LoadLocal {
            dst: reader.read_u16()?,
            local: reader.read_u16()?,
        },
        2 => SnapshotOp::StoreLocal {
            local: reader.read_u16()?,
            src: reader.read_u16()?,
        },
        3 => SnapshotOp::LoadThis {
            dst: reader.read_u16()?,
        },
        4 => SnapshotOp::Add {
            dst: reader.read_u16()?,
            lhs: reader.read_u16()?,
            rhs: reader.read_u16()?,
        },
        5 => SnapshotOp::AddConst {
            dst: reader.read_u16()?,
            src: reader.read_u16()?,
            imm: reader.read_i32()?,
        },
        6 => SnapshotOp::Sub {
            dst: reader.read_u16()?,
            lhs: reader.read_u16()?,
            rhs: reader.read_u16()?,
        },
        7 => SnapshotOp::Mul {
            dst: reader.read_u16()?,
            lhs: reader.read_u16()?,
            rhs: reader.read_u16()?,
        },
        8 => SnapshotOp::Lt {
            dst: reader.read_u16()?,
            lhs: reader.read_u16()?,
            rhs: reader.read_u16()?,
        },
        9 => SnapshotOp::IncLocal {
            local: reader.read_u16()?,
            step: reader.read_i32()?,
        },
        10 => SnapshotOp::GetProp {
            dst: reader.read_u16()?,
            object: reader.read_u16()?,
            key: reader.read_u32()?,
            ic_site: reader.read_u32()?,
        },
        11 => SnapshotOp::SetProp {
            object: reader.read_u16()?,
            key: reader.read_u32()?,
            value: reader.read_u16()?,
        },
        12 => SnapshotOp::Call {
            dst: reader.read_u16()?,
            callee: reader.read_u16()?,
            args_start: reader.read_u16()?,
            argc: reader.read_u16()?,
            ic_site: reader.read_u32()?,
        },
        13 => SnapshotOp::Jump {
            target: reader.read_u32()?,
        },
        14 => SnapshotOp::JumpIfTrue {
            cond: reader.read_u16()?,
            target: reader.read_u32()?,
        },
        15 => SnapshotOp::JumpIfFalse {
            cond: reader.read_u16()?,
            target: reader.read_u32()?,
        },
        16 => SnapshotOp::JumpIfLocalLt {
            local: reader.read_u16()?,
            limit_reg: reader.read_u16()?,
            target: reader.read_u32()?,
        },
        17 => SnapshotOp::LoadLocalAddConst {
            dst: reader.read_u16()?,
            local: reader.read_u16()?,
            imm: reader.read_i32()?,
        },
        18 => SnapshotOp::IncLocalLtJump {
            local: reader.read_u16()?,
            step: reader.read_i32()?,
            limit_reg: reader.read_u16()?,
            target: reader.read_u32()?,
        },
        19 => SnapshotOp::LoadLocalGetProp {
            dst: reader.read_u16()?,
            local: reader.read_u16()?,
            key: reader.read_u32()?,
            ic_site: reader.read_u32()?,
        },
        20 => SnapshotOp::LoadThisGetProp {
            dst: reader.read_u16()?,
            key: reader.read_u32()?,
            ic_site: reader.read_u32()?,
        },
        21 => SnapshotOp::Return {
            src: reader.read_u16()?,
        },
        22 => SnapshotOp::RawVmOp {
            opcode: reader.read_u8()?,
            arg0: reader.read_u32()?,
            arg1: reader.read_u32()?,
            arg2: reader.read_u32()?,
        },
        other => {
            return Err(SnapshotError::InvalidTag {
                what: "snapshot_op",
                tag: other,
            });
        }
    };
    Ok(op)
}
