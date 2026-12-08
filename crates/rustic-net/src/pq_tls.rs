//! Post-quantum TLS 1.3 hybrid key exchange (`web.pq_tls`, ADR 0123):
//! NIST **FIPS 203 ML-KEM-768** combined with classical **X25519** as the
//! standardized IANA named group **`X25519MLKEM768`** (`0x11EC`,
//! `draft-ietf-tls-ecdhe-mlkem`).
//!
//! All primitives (Keccak-f\[1600\] / SHA3-256 / SHA3-512 / SHAKE-128 /
//! SHAKE-256 and ML-KEM-768 KeyGen, Encaps, Decaps with FIPS 203 input
//! validation and implicit rejection) are implemented in safe Rust
//! (`unsafe_code = "forbid"`). Ephemeral entropy and X25519 come from
//! `ring` / `rustls::crypto::ring::kx_group::X25519`.

use std::fmt;

use ring::rand::{SecureRandom, SystemRandom};
use rustls::crypto::{
    ActiveKeyExchange, CompletedKeyExchange, CryptoProvider, SharedSecret, SupportedKxGroup,
};
use rustls::{Error, NamedGroup, PeerMisbehaved, ProtocolVersion};

/// ML-KEM-768 modulus $q = 3329$.
const Q: i32 = 3329;
/// ML-KEM-768 polynomial degree $n = 256$.
const N: usize = 256;
/// ML-KEM-768 module rank $k = 3$.
const K: usize = 3;
/// ML-KEM-768 encapsulation key length in bytes ($384k + 32 = 1184$).
pub const MLKEM768_EK_LEN: usize = 1184;
/// ML-KEM-768 decapsulation key length in bytes ($768k + 96 = 2400$).
pub const MLKEM768_DK_LEN: usize = 2400;
/// ML-KEM-768 ciphertext length in bytes ($32(10k + 4) = 1088$).
pub const MLKEM768_CT_LEN: usize = 1088;
/// ML-KEM-768 shared secret length in bytes.
pub const MLKEM768_SS_LEN: usize = 32;
/// Classical X25519 key share / shared secret length in bytes.
pub const X25519_LEN: usize = 32;
/// `X25519MLKEM768` client key share length (`1184 + 32 = 1216`).
pub const X25519MLKEM768_CLIENT_SHARE_LEN: usize = MLKEM768_EK_LEN + X25519_LEN;
/// `X25519MLKEM768` server key share length (`1088 + 32 = 1120`).
pub const X25519MLKEM768_SERVER_SHARE_LEN: usize = MLKEM768_CT_LEN + X25519_LEN;
/// `X25519MLKEM768` combined shared secret length (`32 + 32 = 64`).
pub const X25519MLKEM768_SHARED_SECRET_LEN: usize = MLKEM768_SS_LEN + X25519_LEN;

// ---------------------------------------------------------------------------
// Keccak-f[1600], SHA3-256, SHA3-512, SHAKE-128, SHAKE-256 (FIPS 202)
// ---------------------------------------------------------------------------

const KECCAK_RC: [u64; 24] = [
    0x0000_0000_0000_0001,
    0x0000_0000_0000_8082,
    0x8000_0000_0000_808a,
    0x8000_0000_8000_8000,
    0x0000_0000_0000_808b,
    0x0000_0000_8000_0001,
    0x8000_0000_8000_8081,
    0x8000_0000_0000_8009,
    0x0000_0000_0000_008a,
    0x0000_0000_0000_0088,
    0x0000_0000_8000_8009,
    0x0000_0000_8000_000a,
    0x0000_0000_8000_808b,
    0x8000_0000_0000_008b,
    0x8000_0000_0000_8089,
    0x8000_0000_0000_8003,
    0x8000_0000_0000_8002,
    0x8000_0000_0000_0080,
    0x0000_0000_0000_800a,
    0x8000_0000_8000_000a,
    0x8000_0000_8000_8081,
    0x8000_0000_0000_8080,
    0x0000_0000_8000_0001,
    0x8000_0000_8000_8008,
];

const KECCAK_ROT: [u32; 24] = [
    1, 3, 6, 10, 15, 21, 28, 36, 45, 55, 2, 14, 27, 41, 56, 8, 25, 43, 62, 18, 39, 61, 20, 44,
];

const KECCAK_PI: [usize; 24] = [
    10, 7, 11, 17, 18, 3, 5, 16, 8, 21, 24, 4, 15, 23, 19, 13, 12, 2, 20, 14, 22, 9, 6, 1,
];

fn keccak_f1600(state: &mut [u64; 25]) {
    for &rc in &KECCAK_RC {
        // Theta
        let mut c = [0u64; 5];
        for x in 0..5 {
            c[x] = state[x] ^ state[x + 5] ^ state[x + 10] ^ state[x + 15] ^ state[x + 20];
        }
        for x in 0..5 {
            let d = c[(x + 4) % 5] ^ c[(x + 1) % 5].rotate_left(1);
            for y in 0..5 {
                state[x + 5 * y] ^= d;
            }
        }
        // Rho and Pi
        let mut current = state[1];
        for i in 0..24 {
            let j = KECCAK_PI[i];
            let next = state[j];
            state[j] = current.rotate_left(KECCAK_ROT[i]);
            current = next;
        }
        // Chi
        for y in 0..5 {
            let base = 5 * y;
            let row = [
                state[base],
                state[base + 1],
                state[base + 2],
                state[base + 3],
                state[base + 4],
            ];
            for x in 0..5 {
                state[base + x] = row[x] ^ ((!row[(x + 1) % 5]) & row[(x + 2) % 5]);
            }
        }
        // Iota
        state[0] ^= rc;
    }
}

#[derive(Clone)]
struct Sponge<const RATE: usize> {
    state: [u64; 25],
    buf: [u8; RATE],
    pos: usize,
    squeezing: bool,
}

impl<const RATE: usize> Sponge<RATE> {
    fn new() -> Self {
        Self {
            state: [0u64; 25],
            buf: [0u8; RATE],
            pos: 0,
            squeezing: false,
        }
    }

    fn absorb(&mut self, input: &[u8]) {
        debug_assert!(!self.squeezing);
        for &byte in input {
            self.buf[self.pos] = byte;
            self.pos += 1;
            if self.pos == RATE {
                self.xor_block();
                keccak_f1600(&mut self.state);
                self.pos = 0;
            }
        }
    }

    fn finalize(&mut self, domain_sep: u8) {
        debug_assert!(!self.squeezing);
        for b in &mut self.buf[self.pos..RATE] {
            *b = 0;
        }
        self.buf[self.pos] ^= domain_sep;
        self.buf[RATE - 1] ^= 0x80;
        self.xor_block();
        keccak_f1600(&mut self.state);
        self.load_block();
        self.pos = 0;
        self.squeezing = true;
    }

    fn squeeze(&mut self, out: &mut [u8]) {
        debug_assert!(self.squeezing);
        for byte in out.iter_mut() {
            if self.pos == RATE {
                keccak_f1600(&mut self.state);
                self.load_block();
                self.pos = 0;
            }
            *byte = self.buf[self.pos];
            self.pos += 1;
        }
    }

    fn xor_block(&mut self) {
        let words = RATE / 8;
        for i in 0..words {
            let chunk: [u8; 8] = self.buf[i * 8..(i + 1) * 8]
                .try_into()
                .expect("RATE is a multiple of 8");
            self.state[i] ^= u64::from_le_bytes(chunk);
        }
    }

    fn load_block(&mut self) {
        let words = RATE / 8;
        for i in 0..words {
            let bytes = self.state[i].to_le_bytes();
            self.buf[i * 8..(i + 1) * 8].copy_from_slice(&bytes);
        }
    }
}

/// FIPS 202 SHA3-256 (`H` in FIPS 203).
pub(crate) fn sha3_256(parts: &[&[u8]]) -> [u8; 32] {
    let mut s = Sponge::<136>::new();
    for part in parts {
        s.absorb(part);
    }
    s.finalize(0x06);
    let mut out = [0u8; 32];
    s.squeeze(&mut out);
    out
}

/// FIPS 202 SHA3-512 (`G` in FIPS 203).
pub(crate) fn sha3_512(parts: &[&[u8]]) -> [u8; 64] {
    let mut s = Sponge::<72>::new();
    for part in parts {
        s.absorb(part);
    }
    s.finalize(0x06);
    let mut out = [0u8; 64];
    s.squeeze(&mut out);
    out
}

/// FIPS 202 SHAKE-256 (`J` and `PRF` in FIPS 203).
pub(crate) fn shake256(parts: &[&[u8]], out: &mut [u8]) {
    let mut s = Sponge::<136>::new();
    for part in parts {
        s.absorb(part);
    }
    s.finalize(0x1f);
    s.squeeze(out);
}

/// FIPS 202 SHAKE-128 XOF (`XOF` in FIPS 203).
struct Shake128(Sponge<168>);

impl Shake128 {
    fn new(seed: &[u8; 32], i: u8, j: u8) -> Self {
        let mut s = Sponge::<168>::new();
        s.absorb(seed);
        s.absorb(&[i, j]);
        s.finalize(0x1f);
        Self(s)
    }

    fn squeeze(&mut self, out: &mut [u8]) {
        self.0.squeeze(out);
    }
}

// ---------------------------------------------------------------------------
// FIPS 203 ML-KEM-768 arithmetic over R_q = Z_3329[X]/(X^256 + 1)
// ---------------------------------------------------------------------------

/// Precomputed bit-reversed powers of $\zeta = 17 \pmod{3329}$ (FIPS 203 §4.3).
const ZETAS: [i32; 128] = [
    1, 1729, 2580, 3289, 2642, 630, 1897, 848, 1062, 1919, 193, 797, 2786, 3260, 569, 1746, 296,
    2447, 1339, 1476, 3046, 56, 2240, 1333, 1426, 2094, 535, 2882, 2393, 2879, 1974, 821, 289, 331,
    3253, 1756, 1197, 2304, 2277, 2055, 650, 1977, 2513, 632, 2865, 33, 1320, 1915, 2319, 1435,
    807, 452, 1438, 2868, 1534, 2402, 2647, 2617, 1481, 648, 2474, 3110, 1227, 910, 17, 2761, 583,
    2649, 1637, 723, 2288, 1100, 1409, 2662, 3281, 233, 756, 2156, 3015, 3050, 1703, 1651, 2789,
    1789, 1847, 952, 1461, 2687, 939, 2308, 2437, 2388, 733, 2337, 268, 641, 1584, 2298, 2037,
    3220, 375, 2549, 2090, 1645, 1063, 319, 2773, 757, 2099, 561, 2466, 2594, 2804, 1092, 403,
    1026, 1143, 2150, 2775, 886, 1722, 1212, 1874, 1029, 2110, 2935, 885, 2154,
];

/// $128^{-1} \bmod 3329 = 3303$ (FIPS 203 Algorithm 10).
const INV_128: i32 = 3303;

#[inline]
fn mod_q(x: i32) -> i32 {
    x.rem_euclid(Q)
}

#[derive(Clone, Copy)]
struct Poly {
    c: [i32; N],
}

impl Poly {
    const ZERO: Self = Self { c: [0; N] };

    fn add(&self, other: &Self) -> Self {
        let mut out = Self::ZERO;
        for i in 0..N {
            out.c[i] = mod_q(self.c[i] + other.c[i]);
        }
        out
    }

    fn sub(&self, other: &Self) -> Self {
        let mut out = Self::ZERO;
        for i in 0..N {
            out.c[i] = mod_q(self.c[i] - other.c[i]);
        }
        out
    }

    /// FIPS 203 Algorithm 9 (`NTT`).
    fn ntt(&self) -> Self {
        let mut f = self.c;
        let mut i = 1usize;
        let mut len = 128usize;
        while len >= 2 {
            let mut start = 0usize;
            while start < N {
                let zeta = ZETAS[i];
                i += 1;
                for j in start..start + len {
                    let t = (zeta * f[j + len]) % Q;
                    f[j + len] = mod_q(f[j] - t);
                    f[j] = mod_q(f[j] + t);
                }
                start += 2 * len;
            }
            len >>= 1;
        }
        Self { c: f }
    }

    /// FIPS 203 Algorithm 10 (`NTT^-1`).
    fn inv_ntt(&self) -> Self {
        let mut f = self.c;
        let mut i = 127usize;
        let mut len = 2usize;
        while len <= 128 {
            let mut start = 0usize;
            while start < N {
                let zeta = ZETAS[i];
                i -= 1;
                for j in start..start + len {
                    let t = f[j];
                    f[j] = mod_q(t + f[j + len]);
                    f[j + len] = mod_q(zeta * (f[j + len] - t));
                }
                start += 2 * len;
            }
            len <<= 1;
        }
        for coeff in &mut f {
            *coeff = mod_q(*coeff * INV_128);
        }
        Self { c: f }
    }

    /// FIPS 203 Algorithm 11 (`MultiplyNTTs`) & Algorithm 12 (`BaseCaseMultiply`).
    fn mul_ntt(&self, other: &Self) -> Self {
        let mut h = [0i32; N];
        for i in 0..128 {
            let gamma = if i & 1 == 0 {
                ZETAS[64 + (i >> 1)]
            } else {
                mod_q(-ZETAS[64 + (i >> 1)])
            };
            let a0 = self.c[2 * i];
            let a1 = self.c[2 * i + 1];
            let b0 = other.c[2 * i];
            let b1 = other.c[2 * i + 1];
            h[2 * i] = mod_q(a0 * b0 + mod_q(a1 * b1) * gamma);
            h[2 * i + 1] = mod_q(a0 * b1 + a1 * b0);
        }
        Self { c: h }
    }
}

/// FIPS 203 Algorithm 7 (`SampleNTT`).
fn sample_ntt(seed: &[u8; 32], i: u8, j: u8) -> Poly {
    let mut xof = Shake128::new(seed, i, j);
    let mut a = [0i32; N];
    let mut idx = 0usize;
    let mut buf = [0u8; 3];
    while idx < N {
        xof.squeeze(&mut buf);
        let d1 = i32::from(buf[0]) + 256 * i32::from(buf[1] & 0x0f);
        let d2 = i32::from(buf[1] >> 4) + 16 * i32::from(buf[2]);
        if d1 < Q {
            a[idx] = d1;
            idx += 1;
        }
        if d2 < Q && idx < N {
            a[idx] = d2;
            idx += 1;
        }
    }
    Poly { c: a }
}

/// FIPS 203 Algorithm 8 (`SamplePolyCBD_2`, $\eta = 2$).
fn sample_poly_cbd2(seed: &[u8; 32], nonce: u8) -> Poly {
    let mut bytes = [0u8; 64 * 2];
    shake256(&[seed, &[nonce]], &mut bytes);
    let mut f = [0i32; N];
    for (i, slot) in f.iter_mut().enumerate() {
        let bit_base = 4 * i;
        let bit = |offset: usize| -> i32 {
            let b = bit_base + offset;
            i32::from((bytes[b >> 3] >> (b & 7)) & 1)
        };
        let x = bit(0) + bit(1);
        let y = bit(2) + bit(3);
        *slot = mod_q(x - y);
    }
    Poly { c: f }
}

/// FIPS 203 `Compress_d(x) = round((2^d / q) * x) mod 2^d`.
#[inline]
fn compress(x: i32, d: u32) -> u16 {
    let x = mod_q(x) as u64;
    let shifted = (x << d) + (Q as u64 / 2);
    let mask = (1u64 << d) - 1;
    ((shifted / Q as u64) & mask) as u16
}

/// FIPS 203 `Decompress_d(y) = round((q / 2^d) * y)`.
#[inline]
fn decompress(y: u16, d: u32) -> i32 {
    let y = u64::from(y);
    let num = y * Q as u64 + (1u64 << (d - 1));
    (num >> d) as i32
}

/// FIPS 203 Algorithm 5 (`ByteEncode_d`) for $d \in \{1, 4, 10, 12\}$.
fn byte_encode(vals: &[u16; N], d: usize, out: &mut [u8]) {
    debug_assert_eq!(out.len(), 32 * d);
    out.fill(0);
    let mut bit_pos = 0usize;
    for &v in vals {
        for bit in 0..d {
            if ((v >> bit) & 1) != 0 {
                out[bit_pos >> 3] |= 1u8 << (bit_pos & 7);
            }
            bit_pos += 1;
        }
    }
}

/// FIPS 203 Algorithm 6 (`ByteDecode_d`) for $d \in \{1, 4, 10, 12\}$.
fn byte_decode(input: &[u8], d: usize) -> [u16; N] {
    debug_assert_eq!(input.len(), 32 * d);
    let mut vals = [0u16; N];
    let mut bit_pos = 0usize;
    for slot in &mut vals {
        let mut acc = 0u16;
        for bit in 0..d {
            let b = (input[bit_pos >> 3] >> (bit_pos & 7)) & 1;
            acc |= u16::from(b) << bit;
            bit_pos += 1;
        }
        *slot = acc;
    }
    vals
}

fn encode_poly_12(p: &Poly, out: &mut [u8]) {
    let mut vals = [0u16; N];
    for (slot, &coeff) in vals.iter_mut().zip(p.c.iter()) {
        *slot = mod_q(coeff) as u16;
    }
    byte_encode(&vals, 12, out);
}

/// Strict FIPS 203 §7.2 `ByteDecode_12` modulus check: rejects any coefficient $\ge q$.
fn decode_poly_12_checked(input: &[u8]) -> Option<Poly> {
    let vals = byte_decode(input, 12);
    let mut c = [0i32; N];
    for (slot, &v) in c.iter_mut().zip(vals.iter()) {
        if i32::from(v) >= Q {
            return None;
        }
        *slot = i32::from(v);
    }
    Some(Poly { c })
}

fn encode_poly_compressed(p: &Poly, d: usize, out: &mut [u8]) {
    let mut vals = [0u16; N];
    for (slot, &coeff) in vals.iter_mut().zip(p.c.iter()) {
        *slot = compress(coeff, d as u32);
    }
    byte_encode(&vals, d, out);
}

fn decode_poly_decompressed(input: &[u8], d: usize) -> Poly {
    let vals = byte_decode(input, d);
    let mut c = [0i32; N];
    for i in 0..N {
        c[i] = decompress(vals[i], d as u32);
    }
    Poly { c }
}

fn mat_vec_mul_ntt(a: &[[Poly; K]; K], v: &[Poly; K], transpose: bool) -> [Poly; K] {
    let mut out = [Poly::ZERO; K];
    for (i, out_slot) in out.iter_mut().enumerate() {
        let mut acc = Poly::ZERO;
        for (j, vj) in v.iter().enumerate() {
            let mat = if transpose { &a[j][i] } else { &a[i][j] };
            acc = acc.add(&mat.mul_ntt(vj));
        }
        *out_slot = acc;
    }
    out
}

fn vec_dot_ntt(u: &[Poly; K], v: &[Poly; K]) -> Poly {
    let mut acc = Poly::ZERO;
    for i in 0..K {
        acc = acc.add(&u[i].mul_ntt(&v[i]));
    }
    acc
}

fn gen_matrix(rho: &[u8; 32]) -> [[Poly; K]; K] {
    let mut a = [[Poly::ZERO; K]; K];
    for (i, row) in a.iter_mut().enumerate() {
        for (j, cell) in row.iter_mut().enumerate() {
            *cell = sample_ntt(rho, j as u8, i as u8);
        }
    }
    a
}

/// FIPS 203 Algorithm 13 (`K-PKE.KeyGen`).
fn k_pke_keygen(d: &[u8; 32]) -> ([u8; MLKEM768_EK_LEN], [u8; 384 * K]) {
    let expanded = sha3_512(&[d, &[K as u8]]);
    let rho: [u8; 32] = expanded[0..32].try_into().expect("32 bytes");
    let sigma: [u8; 32] = expanded[32..64].try_into().expect("32 bytes");

    let a_hat = gen_matrix(&rho);
    let mut s_hat = [Poly::ZERO; K];
    let mut e_hat = [Poly::ZERO; K];
    for (idx, slot) in s_hat.iter_mut().enumerate() {
        *slot = sample_poly_cbd2(&sigma, idx as u8).ntt();
    }
    for (idx, slot) in e_hat.iter_mut().enumerate() {
        *slot = sample_poly_cbd2(&sigma, (K + idx) as u8).ntt();
    }

    let prod = mat_vec_mul_ntt(&a_hat, &s_hat, false);
    let mut ek_pke = [0u8; MLKEM768_EK_LEN];
    let mut dk_pke = [0u8; 384 * K];
    for i in 0..K {
        let t_hat = prod[i].add(&e_hat[i]);
        encode_poly_12(&t_hat, &mut ek_pke[i * 384..(i + 1) * 384]);
        encode_poly_12(&s_hat[i], &mut dk_pke[i * 384..(i + 1) * 384]);
    }
    ek_pke[384 * K..].copy_from_slice(&rho);
    (ek_pke, dk_pke)
}

/// FIPS 203 Algorithm 14 (`K-PKE.Encrypt`). Returns `None` if `ek_pke` fails
/// FIPS 203 §7.2 encapsulation key modulus validation.
fn k_pke_encrypt(
    ek_pke: &[u8; MLKEM768_EK_LEN],
    m: &[u8; 32],
    r: &[u8; 32],
) -> Option<[u8; MLKEM768_CT_LEN]> {
    let mut t_hat = [Poly::ZERO; K];
    for (i, slot) in t_hat.iter_mut().enumerate() {
        *slot = decode_poly_12_checked(&ek_pke[i * 384..(i + 1) * 384])?;
    }
    let rho: [u8; 32] = ek_pke[384 * K..].try_into().expect("32 bytes");
    let a_hat = gen_matrix(&rho);

    let mut y_hat = [Poly::ZERO; K];
    let mut e1 = [Poly::ZERO; K];
    for (idx, slot) in y_hat.iter_mut().enumerate() {
        *slot = sample_poly_cbd2(r, idx as u8).ntt();
    }
    for (idx, slot) in e1.iter_mut().enumerate() {
        *slot = sample_poly_cbd2(r, (K + idx) as u8);
    }
    let e2 = sample_poly_cbd2(r, (2 * K) as u8);

    let a_t_y = mat_vec_mul_ntt(&a_hat, &y_hat, true);
    let mu = decode_poly_decompressed(m, 1);

    let mut ct = [0u8; MLKEM768_CT_LEN];
    for i in 0..K {
        let u_i = a_t_y[i].inv_ntt().add(&e1[i]);
        encode_poly_compressed(&u_i, 10, &mut ct[i * 320..(i + 1) * 320]);
    }
    let v = vec_dot_ntt(&t_hat, &y_hat).inv_ntt().add(&e2).add(&mu);
    encode_poly_compressed(&v, 4, &mut ct[K * 320..]);
    Some(ct)
}

/// FIPS 203 Algorithm 15 (`K-PKE.Decrypt`).
fn k_pke_decrypt(dk_pke: &[u8; 384 * K], ct: &[u8; MLKEM768_CT_LEN]) -> [u8; 32] {
    let mut u_hat = [Poly::ZERO; K];
    let mut s_hat = [Poly::ZERO; K];
    for i in 0..K {
        u_hat[i] = decode_poly_decompressed(&ct[i * 320..(i + 1) * 320], 10).ntt();
        s_hat[i] = decode_poly_12_checked(&dk_pke[i * 384..(i + 1) * 384])
            .expect("internally generated dk_pke is canonical");
    }
    let v = decode_poly_decompressed(&ct[K * 320..], 4);
    let w = v.sub(&vec_dot_ntt(&s_hat, &u_hat).inv_ntt());
    let mut m = [0u8; 32];
    encode_poly_compressed(&w, 1, &mut m);
    m
}

/// Constant-time byte-slice equality (no early exit).
fn ct_eq(a: &[u8], b: &[u8]) -> u8 {
    if a.len() != b.len() {
        return 0;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    // Returns 0xff if diff == 0, else 0x00.
    (u16::from(diff).wrapping_sub(1) >> 8) as u8
}

/// FIPS 203 Algorithm 16 (`ML-KEM.KeyGen_internal`).
pub fn mlkem768_keygen_internal(
    d: &[u8; 32],
    z: &[u8; 32],
) -> ([u8; MLKEM768_EK_LEN], [u8; MLKEM768_DK_LEN]) {
    let (ek, dk_pke) = k_pke_keygen(d);
    let h_ek = sha3_256(&[&ek]);
    let mut dk = [0u8; MLKEM768_DK_LEN];
    dk[0..384 * K].copy_from_slice(&dk_pke);
    dk[384 * K..384 * K + MLKEM768_EK_LEN].copy_from_slice(&ek);
    dk[384 * K + MLKEM768_EK_LEN..384 * K + MLKEM768_EK_LEN + 32].copy_from_slice(&h_ek);
    dk[384 * K + MLKEM768_EK_LEN + 32..].copy_from_slice(z);
    (ek, dk)
}

/// FIPS 203 Algorithm 19 (`ML-KEM.KeyGen`) using `ring::rand::SystemRandom`.
pub fn mlkem768_keygen() -> Result<([u8; MLKEM768_EK_LEN], [u8; MLKEM768_DK_LEN]), Error> {
    let rng = SystemRandom::new();
    let mut d = [0u8; 32];
    let mut z = [0u8; 32];
    rng.fill(&mut d)
        .map_err(|_| Error::General("CSPRNG failure during ML-KEM-768 keygen".into()))?;
    rng.fill(&mut z)
        .map_err(|_| Error::General("CSPRNG failure during ML-KEM-768 keygen".into()))?;
    Ok(mlkem768_keygen_internal(&d, &z))
}

/// FIPS 203 Algorithm 17 (`ML-KEM.Encaps_internal`). Returns `None` if `ek`
/// fails the FIPS 203 §7.2 encapsulation key modulus check.
pub fn mlkem768_encaps_internal(
    ek: &[u8; MLKEM768_EK_LEN],
    m: &[u8; 32],
) -> Option<([u8; MLKEM768_SS_LEN], [u8; MLKEM768_CT_LEN])> {
    let h_ek = sha3_256(&[ek]);
    let kr = sha3_512(&[m, &h_ek]);
    let k: [u8; 32] = kr[0..32].try_into().expect("32 bytes");
    let r: [u8; 32] = kr[32..64].try_into().expect("32 bytes");
    let ct = k_pke_encrypt(ek, m, &r)?;
    Some((k, ct))
}

/// FIPS 203 Algorithm 20 (`ML-KEM.Encaps`) using `ring::rand::SystemRandom`.
pub fn mlkem768_encaps(
    ek: &[u8; MLKEM768_EK_LEN],
) -> Result<([u8; MLKEM768_SS_LEN], [u8; MLKEM768_CT_LEN]), Error> {
    let rng = SystemRandom::new();
    let mut m = [0u8; 32];
    rng.fill(&mut m)
        .map_err(|_| Error::General("CSPRNG failure during ML-KEM-768 encaps".into()))?;
    mlkem768_encaps_internal(ek, &m).ok_or(Error::PeerMisbehaved(PeerMisbehaved::InvalidKeyShare))
}

/// FIPS 203 Algorithm 18 / 21 (`ML-KEM.Decaps`) with constant-time implicit
/// rejection ($\bar{K} = \mathrm{SHAKE256}(z \| c)$).
pub fn mlkem768_decaps(
    dk: &[u8; MLKEM768_DK_LEN],
    ct: &[u8; MLKEM768_CT_LEN],
) -> [u8; MLKEM768_SS_LEN] {
    let dk_pke: &[u8; 384 * K] = dk[0..384 * K].try_into().expect("dk_pke slice");
    let ek_pke: &[u8; MLKEM768_EK_LEN] = dk[384 * K..384 * K + MLKEM768_EK_LEN]
        .try_into()
        .expect("ek_pke slice");
    let h_ek = &dk[384 * K + MLKEM768_EK_LEN..384 * K + MLKEM768_EK_LEN + 32];
    let z = &dk[384 * K + MLKEM768_EK_LEN + 32..];

    let m_prime = k_pke_decrypt(dk_pke, ct);
    let kr_prime = sha3_512(&[&m_prime, h_ek]);
    let k_prime = &kr_prime[0..32];
    let r_prime: [u8; 32] = kr_prime[32..64].try_into().expect("32 bytes");

    let mut k_bar = [0u8; 32];
    shake256(&[z, ct], &mut k_bar);

    let ct_prime =
        k_pke_encrypt(ek_pke, &m_prime, &r_prime).expect("internally generated ek_pke is valid");
    let mask = ct_eq(ct, &ct_prime);
    let mut ss = [0u8; 32];
    for i in 0..32 {
        ss[i] = (k_prime[i] & mask) | (k_bar[i] & !mask);
    }
    ss
}

// ---------------------------------------------------------------------------
// rustls SupportedKxGroup & ActiveKeyExchange for X25519MLKEM768 (0x11EC)
// ---------------------------------------------------------------------------

/// `rustls` key-exchange group implementing standardized `X25519MLKEM768`
/// (`NamedGroup::X25519MLKEM768`, IANA `0x11EC`, `draft-ietf-tls-ecdhe-mlkem`).
#[derive(Debug)]
struct X25519MlKem768Group;

/// Static [`SupportedKxGroup`] handle for `X25519MLKEM768` (`0x11EC`).
pub static X25519MLKEM768: &dyn SupportedKxGroup = &X25519MlKem768Group;

struct ActiveX25519MlKem768 {
    combined_pub_key: Vec<u8>,
    mlkem_dk: Box<[u8; MLKEM768_DK_LEN]>,
    classical: Box<dyn ActiveKeyExchange>,
}

impl fmt::Debug for ActiveX25519MlKem768 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ActiveX25519MlKem768")
            .field("group", &NamedGroup::X25519MLKEM768)
            .finish()
    }
}

impl SupportedKxGroup for X25519MlKem768Group {
    fn start(&self) -> Result<Box<dyn ActiveKeyExchange>, Error> {
        let (ek, dk) = mlkem768_keygen()?;
        let classical = rustls::crypto::ring::kx_group::X25519.start()?;
        let mut combined_pub_key = Vec::with_capacity(X25519MLKEM768_CLIENT_SHARE_LEN);
        combined_pub_key.extend_from_slice(&ek);
        combined_pub_key.extend_from_slice(classical.pub_key());
        Ok(Box::new(ActiveX25519MlKem768 {
            combined_pub_key,
            mlkem_dk: Box::new(dk),
            classical,
        }))
    }

    fn start_and_complete(&self, peer_pub_key: &[u8]) -> Result<CompletedKeyExchange, Error> {
        if peer_pub_key.len() != X25519MLKEM768_CLIENT_SHARE_LEN {
            return Err(Error::PeerMisbehaved(PeerMisbehaved::InvalidKeyShare));
        }
        let ek: &[u8; MLKEM768_EK_LEN] = peer_pub_key[..MLKEM768_EK_LEN]
            .try_into()
            .expect("length checked");
        let peer_x25519 = &peer_pub_key[MLKEM768_EK_LEN..];

        let (mlkem_ss, mlkem_ct) = mlkem768_encaps(ek)?;
        let classical = rustls::crypto::ring::kx_group::X25519.start_and_complete(peer_x25519)?;

        let mut pub_key = Vec::with_capacity(X25519MLKEM768_SERVER_SHARE_LEN);
        pub_key.extend_from_slice(&mlkem_ct);
        pub_key.extend_from_slice(&classical.pub_key);

        let mut combined_secret = Vec::with_capacity(X25519MLKEM768_SHARED_SECRET_LEN);
        combined_secret.extend_from_slice(&mlkem_ss);
        combined_secret.extend_from_slice(classical.secret.secret_bytes());

        Ok(CompletedKeyExchange {
            group: NamedGroup::X25519MLKEM768,
            pub_key,
            secret: SharedSecret::from(combined_secret.as_slice()),
        })
    }

    fn ffdhe_group(&self) -> Option<rustls::ffdhe_groups::FfdheGroup<'static>> {
        None
    }

    fn name(&self) -> NamedGroup {
        NamedGroup::X25519MLKEM768
    }

    fn usable_for_version(&self, version: ProtocolVersion) -> bool {
        version == ProtocolVersion::TLSv1_3
    }
}

impl ActiveKeyExchange for ActiveX25519MlKem768 {
    fn complete(self: Box<Self>, peer_pub_key: &[u8]) -> Result<SharedSecret, Error> {
        if peer_pub_key.len() != X25519MLKEM768_SERVER_SHARE_LEN {
            return Err(Error::PeerMisbehaved(PeerMisbehaved::InvalidKeyShare));
        }
        let ct: &[u8; MLKEM768_CT_LEN] = peer_pub_key[..MLKEM768_CT_LEN]
            .try_into()
            .expect("length checked");
        let peer_x25519 = &peer_pub_key[MLKEM768_CT_LEN..];

        let mlkem_ss = mlkem768_decaps(&self.mlkem_dk, ct);
        let classical_ss = self.classical.complete(peer_x25519)?;

        let mut combined = Vec::with_capacity(X25519MLKEM768_SHARED_SECRET_LEN);
        combined.extend_from_slice(&mlkem_ss);
        combined.extend_from_slice(classical_ss.secret_bytes());
        Ok(SharedSecret::from(combined.as_slice()))
    }

    fn hybrid_component(&self) -> Option<(NamedGroup, &[u8])> {
        Some((
            NamedGroup::X25519,
            &self.combined_pub_key[MLKEM768_EK_LEN..],
        ))
    }

    fn complete_hybrid_component(
        self: Box<Self>,
        peer_pub_key: &[u8],
    ) -> Result<SharedSecret, Error> {
        self.classical.complete(peer_pub_key)
    }

    fn pub_key(&self) -> &[u8] {
        &self.combined_pub_key
    }

    fn ffdhe_group(&self) -> Option<rustls::ffdhe_groups::FfdheGroup<'static>> {
        None
    }

    fn group(&self) -> NamedGroup {
        NamedGroup::X25519MLKEM768
    }
}

/// Build Rustic's `rustls` [`CryptoProvider`].
///
/// When `post_quantum` is `true` (Rustic's default per ADR 0123), the provider
/// prefers [`X25519MLKEM768`] (`0x11EC`) ahead of classical `X25519`,
/// `secp256r1`, and `secp384r1` so TLS 1.3 connections negotiate post-quantum
/// hybrid key exchange with zero-HRR classical fallback.
pub fn crypto_provider(post_quantum: bool) -> CryptoProvider {
    let mut provider = rustls::crypto::ring::default_provider();
    if post_quantum {
        let mut groups: Vec<&'static dyn SupportedKxGroup> =
            Vec::with_capacity(provider.kx_groups.len() + 1);
        groups.push(X25519MLKEM768);
        groups.extend(provider.kx_groups);
        provider.kx_groups = groups;
    }
    provider
}

/// Whether `group` is a standardized post-quantum or hybrid post-quantum key
/// exchange group.
pub fn is_post_quantum_group(group: NamedGroup) -> bool {
    matches!(
        group,
        NamedGroup::X25519MLKEM768
            | NamedGroup::secp256r1MLKEM768
            | NamedGroup::MLKEM768
            | NamedGroup::MLKEM1024
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha3_and_shake_match_nist_fips202_empty_vectors() {
        // NIST FIPS 202 empty-string KATs.
        assert_eq!(
            sha3_256(&[b""]),
            [
                0xa7, 0xff, 0xc6, 0xf8, 0xbf, 0x1e, 0xd7, 0x66, 0x51, 0xc1, 0x47, 0x56, 0xa0, 0x61,
                0xd6, 0x62, 0xf5, 0x80, 0xff, 0x4d, 0xe4, 0x3b, 0x49, 0xfa, 0x82, 0xd8, 0x0a, 0x4b,
                0x80, 0xf8, 0x43, 0x4a,
            ]
        );
        assert_eq!(
            sha3_512(&[b""])[..8],
            [0xa6, 0x9f, 0x73, 0xcc, 0xa2, 0x3a, 0x9a, 0xc5]
        );
        let mut shake = [0u8; 32];
        shake256(&[b""], &mut shake);
        assert_eq!(shake[..8], [0x46, 0xb9, 0xdd, 0x2b, 0x0b, 0xa8, 0x8d, 0x13]);
    }

    #[test]
    fn mlkem768_round_trips_and_implicitly_rejects_tampered_ciphertext() {
        let (ek, dk) = mlkem768_keygen().expect("keygen");
        let (ss_enc, ct) = mlkem768_encaps(&ek).expect("encaps");
        let ss_dec = mlkem768_decaps(&dk, &ct);
        assert_eq!(ss_enc, ss_dec);

        // Tampering with ciphertext must trigger FIPS 203 implicit rejection
        // (deterministic pseudorandom key distinct from ss_enc).
        let mut bad_ct = ct;
        bad_ct[0] ^= 0x01;
        let ss_bad_1 = mlkem768_decaps(&dk, &bad_ct);
        let ss_bad_2 = mlkem768_decaps(&dk, &bad_ct);
        assert_ne!(ss_bad_1, ss_enc);
        assert_eq!(ss_bad_1, ss_bad_2);
    }

    #[test]
    fn mlkem768_rejects_non_canonical_encapsulation_key_coefficients() {
        let (mut ek, _) = mlkem768_keygen().expect("keygen");
        // Set first 12-bit coefficient to 0xfff = 4095 >= 3329.
        ek[0] = 0xff;
        ek[1] |= 0x0f;
        assert!(mlkem768_encaps_internal(&ek, &[0x42; 32]).is_none());
    }
}
