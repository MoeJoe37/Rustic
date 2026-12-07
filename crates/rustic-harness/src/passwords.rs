//! Built-in password manager (`features.passwords`): encrypted vault,
//! exact-origin autofill, save/update prompt detection, strong password
//! generator, never-save list, and CSV import/export.
//!
//! All cryptography uses pure, safe Rust (`std` only, ADR 0095):
//! - Key derivation: PBKDF2-HMAC-SHA256 (100,000 iterations, 16-byte salt).
//! - Authenticated encryption: SHA-256 CTR stream cipher + Encrypt-then-MAC
//!   HMAC-SHA256 with constant-time tag verification (`RUSTIC-VAULT-1` format).
//! - Strict origin security: credentials saved for `https://bank.example` are
//!   NEVER suggested or filled on `http://bank.example` or another origin.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// Magic header for encrypted vault blobs.
pub const VAULT_MAGIC: &[u8; 14] = b"RUSTIC-VAULT-1";
/// PBKDF2 iteration count for master secret derivation.
pub const PBKDF2_ITERATIONS: u32 = 100_000;
/// Maximum stored credentials per profile vault.
pub const MAX_CREDENTIALS: usize = 4096;

/// One saved sign-in credential.
#[derive(Clone, Eq, PartialEq)]
pub struct SavedCredential {
    /// Canonical origin (`scheme://host[:port]`, lowercase).
    pub origin: String,
    /// Login username or email.
    pub username: String,
    /// Login password (redacted in `Debug`).
    pub password: String,
    /// Unix creation timestamp.
    pub created_unix: u64,
    /// Unix last-updated timestamp.
    pub updated_unix: u64,
    /// Number of times autofilled.
    pub use_count: u32,
}

impl fmt::Debug for SavedCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SavedCredential")
            .field("origin", &self.origin)
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .finish()
    }
}

/// Prompt decision when a user submits a sign-in form.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SavePromptAction {
    /// Offer to save a brand-new credential for `(origin, username)`.
    OfferSave,
    /// Offer to update an existing stored password for `(origin, username)`.
    OfferUpdate,
    /// No prompt needed (already saved identically, empty password, or
    /// origin is on the never-save list).
    NoPrompt,
}

/// Password generator policy.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PasswordPolicy {
    /// Desired password length (clamped to `8..=128`).
    pub length: usize,
    /// Include uppercase ASCII letters `A-Z`.
    pub uppercase: bool,
    /// Include lowercase ASCII letters `a-z`.
    pub lowercase: bool,
    /// Include ASCII digits `0-9`.
    pub digits: bool,
    /// Include punctuation symbols.
    pub symbols: bool,
}

impl Default for PasswordPolicy {
    fn default() -> Self {
        Self {
            length: 20,
            uppercase: true,
            lowercase: true,
            digits: true,
            symbols: true,
        }
    }
}

/// Errors returned by [`PasswordVault`] operations.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VaultError {
    /// The vault is locked; call `unlock` first.
    Locked,
    /// Vault ciphertext is truncated, corrupted, or the master password is wrong.
    InvalidCiphertextOrPassword,
    /// Vault entry limit reached.
    LimitReached,
    /// Invalid or non-web origin.
    InvalidOrigin,
}

/// Encrypted, lockable password manager vault.
pub struct PasswordVault {
    unlocked: bool,
    enc_key: [u8; 32],
    mac_key: [u8; 32],
    salt: [u8; 16],
    entries: BTreeMap<(String, String), SavedCredential>,
    never_save: BTreeSet<String>,
}

impl fmt::Debug for PasswordVault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PasswordVault")
            .field("unlocked", &self.unlocked)
            .field("entries", &self.entries.len())
            .field("never_save", &self.never_save.len())
            .finish()
    }
}

impl PasswordVault {
    /// Create a newly initialized, unlocked vault protected by `master_secret`
    /// and a 16-byte caller-supplied (or OS-generated) `salt`.
    pub fn create(master_secret: &str, salt: [u8; 16]) -> Self {
        let (enc_key, mac_key) =
            derive_vault_keys(master_secret.as_bytes(), &salt, PBKDF2_ITERATIONS);
        Self {
            unlocked: true,
            enc_key,
            mac_key,
            salt,
            entries: BTreeMap::new(),
            never_save: BTreeSet::new(),
        }
    }

    /// Whether the vault is currently unlocked.
    pub fn is_unlocked(&self) -> bool {
        self.unlocked
    }

    /// Lock the vault, zeroing its derived keys in memory.
    pub fn lock(&mut self) {
        self.unlocked = false;
        self.enc_key.fill(0);
        self.mac_key.fill(0);
    }

    /// Re-unlock a locked vault by verifying `master_secret` against a sealed
    /// snapshot (`sealed`).
    pub fn unlock_from_sealed(master_secret: &str, sealed: &[u8]) -> Result<Self, VaultError> {
        if sealed.len() < VAULT_MAGIC.len() + 4 + 16 + 16 + 32 {
            return Err(VaultError::InvalidCiphertextOrPassword);
        }
        if &sealed[..VAULT_MAGIC.len()] != VAULT_MAGIC {
            return Err(VaultError::InvalidCiphertextOrPassword);
        }
        let mut off = VAULT_MAGIC.len();
        let iterations = u32::from_be_bytes(sealed[off..off + 4].try_into().expect("4 bytes"));
        off += 4;
        if iterations == 0 || iterations > 2_000_000 {
            return Err(VaultError::InvalidCiphertextOrPassword);
        }
        let salt: [u8; 16] = sealed[off..off + 16].try_into().expect("16 bytes");
        off += 16;
        let nonce: [u8; 16] = sealed[off..off + 16].try_into().expect("16 bytes");
        off += 16;
        let mac_start = sealed.len() - 32;
        let ciphertext = &sealed[off..mac_start];
        let tag = &sealed[mac_start..];

        let (enc_key, mac_key) = derive_vault_keys(master_secret.as_bytes(), &salt, iterations);
        let expected_tag = hmac_sha256(&mac_key, &sealed[..mac_start]);
        if !ct_eq(&expected_tag, tag) {
            return Err(VaultError::InvalidCiphertextOrPassword);
        }
        let plaintext = sha256_ctr_xor(&enc_key, &nonce, ciphertext);
        let text =
            std::str::from_utf8(&plaintext).map_err(|_| VaultError::InvalidCiphertextOrPassword)?;

        let mut vault = Self {
            unlocked: true,
            enc_key,
            mac_key,
            salt,
            entries: BTreeMap::new(),
            never_save: BTreeSet::new(),
        };
        for line in text.lines() {
            if let Some(origin) = line.strip_prefix("NEVER\t") {
                vault.never_save.insert(origin.to_owned());
            } else if let Some(rest) = line.strip_prefix("CRED\t") {
                let parts: Vec<&str> = rest.split('\t').collect();
                if parts.len() == 6 {
                    let origin = unescape_field(parts[0]);
                    let username = unescape_field(parts[1]);
                    let password = unescape_field(parts[2]);
                    let created_unix = parts[3].parse().unwrap_or(0);
                    let updated_unix = parts[4].parse().unwrap_or(0);
                    let use_count = parts[5].parse().unwrap_or(0);
                    vault.entries.insert(
                        (origin.clone(), username.clone()),
                        SavedCredential {
                            origin,
                            username,
                            password,
                            created_unix,
                            updated_unix,
                            use_count,
                        },
                    );
                }
            }
        }
        Ok(vault)
    }

    /// Encrypt and authenticate the vault into a portable binary blob using
    /// caller-provided 16-byte `nonce`.
    pub fn seal(&self, nonce: [u8; 16]) -> Result<Vec<u8>, VaultError> {
        if !self.unlocked {
            return Err(VaultError::Locked);
        }
        let mut plain = String::new();
        for origin in &self.never_save {
            plain.push_str("NEVER\t");
            plain.push_str(&escape_field(origin));
            plain.push('\n');
        }
        for cred in self.entries.values() {
            plain.push_str(&format!(
                "CRED\t{}\t{}\t{}\t{}\t{}\t{}\n",
                escape_field(&cred.origin),
                escape_field(&cred.username),
                escape_field(&cred.password),
                cred.created_unix,
                cred.updated_unix,
                cred.use_count,
            ));
        }
        let ciphertext = sha256_ctr_xor(&self.enc_key, &nonce, plain.as_bytes());
        let mut out = Vec::with_capacity(VAULT_MAGIC.len() + 4 + 16 + 16 + ciphertext.len() + 32);
        out.extend_from_slice(VAULT_MAGIC);
        out.extend_from_slice(&PBKDF2_ITERATIONS.to_be_bytes());
        out.extend_from_slice(&self.salt);
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&ciphertext);
        let tag = hmac_sha256(&self.mac_key, &out);
        out.extend_from_slice(&tag);
        Ok(out)
    }

    /// Normalize a web origin (`scheme://host[:port]`), rejecting non-http(s)
    /// or malformed inputs.
    pub fn normalize_origin(raw: &str) -> Result<String, VaultError> {
        let trimmed = raw.trim();
        let (scheme, rest) = trimmed.split_once("://").ok_or(VaultError::InvalidOrigin)?;
        let scheme = scheme.to_ascii_lowercase();
        if scheme != "https" && scheme != "http" {
            return Err(VaultError::InvalidOrigin);
        }
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        if authority.is_empty() || authority.contains('@') {
            return Err(VaultError::InvalidOrigin);
        }
        Ok(format!("{scheme}://{}", authority.to_ascii_lowercase()))
    }

    /// Save or update a credential.
    pub fn save(
        &mut self,
        origin: &str,
        username: &str,
        password: &str,
        now: u64,
    ) -> Result<(), VaultError> {
        if !self.unlocked {
            return Err(VaultError::Locked);
        }
        let norm = Self::normalize_origin(origin)?;
        let key = (norm.clone(), username.to_owned());
        if !self.entries.contains_key(&key) && self.entries.len() >= MAX_CREDENTIALS {
            return Err(VaultError::LimitReached);
        }
        self.never_save.remove(&norm);
        self.entries
            .entry(key)
            .and_modify(|existing| {
                existing.password = password.to_owned();
                existing.updated_unix = now;
            })
            .or_insert_with(|| SavedCredential {
                origin: norm,
                username: username.to_owned(),
                password: password.to_owned(),
                created_unix: now,
                updated_unix: now,
                use_count: 0,
            });
        Ok(())
    }

    /// Decide whether a submitted login form should prompt to save or update.
    pub fn detect_save_or_update(
        &self,
        origin: &str,
        username: &str,
        password: &str,
    ) -> Result<SavePromptAction, VaultError> {
        if !self.unlocked {
            return Err(VaultError::Locked);
        }
        if password.is_empty() {
            return Ok(SavePromptAction::NoPrompt);
        }
        let norm = Self::normalize_origin(origin)?;
        if self.never_save.contains(&norm) {
            return Ok(SavePromptAction::NoPrompt);
        }
        match self.entries.get(&(norm, username.to_owned())) {
            None => Ok(SavePromptAction::OfferSave),
            Some(existing) if existing.password == password => Ok(SavePromptAction::NoPrompt),
            Some(_) => Ok(SavePromptAction::OfferUpdate),
        }
    }

    /// Mark an origin as "Never save passwords for this site".
    pub fn add_never_save(&mut self, origin: &str) -> Result<(), VaultError> {
        if !self.unlocked {
            return Err(VaultError::Locked);
        }
        let norm = Self::normalize_origin(origin)?;
        self.never_save.insert(norm);
        Ok(())
    }

    /// Look up credentials eligible to autofill on `page_origin`.
    /// Enforces exact-origin matching: `https://` credentials are NEVER
    /// returned for `http://` or different hosts/ports.
    pub fn matches_for_origin(
        &self,
        page_origin: &str,
    ) -> Result<Vec<&SavedCredential>, VaultError> {
        if !self.unlocked {
            return Err(VaultError::Locked);
        }
        let norm = Self::normalize_origin(page_origin)?;
        Ok(self.entries.values().filter(|c| c.origin == norm).collect())
    }

    /// Delete a stored credential.
    pub fn remove(&mut self, origin: &str, username: &str) -> Result<bool, VaultError> {
        if !self.unlocked {
            return Err(VaultError::Locked);
        }
        let norm = Self::normalize_origin(origin)?;
        Ok(self.entries.remove(&(norm, username.to_owned())).is_some())
    }

    /// Export saved credentials in standard browser CSV (`name,url,username,password`).
    pub fn export_csv(&self) -> Result<String, VaultError> {
        if !self.unlocked {
            return Err(VaultError::Locked);
        }
        let mut out = String::from("name,url,username,password\n");
        for cred in self.entries.values() {
            let host = cred.origin.split("://").nth(1).unwrap_or(&cred.origin);
            out.push_str(&format!(
                "{},{},{},{}\n",
                csv_quote(host),
                csv_quote(&cred.origin),
                csv_quote(&cred.username),
                csv_quote(&cred.password),
            ));
        }
        Ok(out)
    }

    /// Import credentials from browser CSV (`url,username,password` or
    /// `name,url,username,password`). Returns `(imported_count, skipped_count)`.
    pub fn import_csv(&mut self, csv: &str, now: u64) -> Result<(usize, usize), VaultError> {
        if !self.unlocked {
            return Err(VaultError::Locked);
        }
        let mut lines = csv.lines();
        let Some(header) = lines.next() else {
            return Ok((0, 0));
        };
        let cols: Vec<String> = parse_csv_row(header)
            .into_iter()
            .map(|c| c.trim().to_ascii_lowercase())
            .collect();
        let url_idx = cols.iter().position(|c| c == "url" || c == "origin");
        let user_idx = cols.iter().position(|c| c == "username");
        let pass_idx = cols.iter().position(|c| c == "password");
        let (Some(ui), Some(ni), Some(pi)) = (url_idx, user_idx, pass_idx) else {
            return Ok((0, 1));
        };
        let mut imported = 0;
        let mut skipped = 0;
        for line in lines.filter(|l| !l.trim().is_empty()) {
            let fields = parse_csv_row(line);
            let (Some(u), Some(n), Some(p)) = (fields.get(ui), fields.get(ni), fields.get(pi))
            else {
                skipped += 1;
                continue;
            };
            if self.save(u, n, p, now).is_ok() {
                imported += 1;
            } else {
                skipped += 1;
            }
        }
        Ok((imported, skipped))
    }

    /// Generate a strong random password using caller-provided random bytes
    /// (`entropy`, at least 32 bytes) following `policy`, guaranteeing at
    /// least one character from every enabled class.
    pub fn generate_password(policy: PasswordPolicy, entropy: &[u8]) -> String {
        const UPPER: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ";
        const LOWER: &[u8] = b"abcdefghijkmnopqrstuvwxyz";
        const DIGITS: &[u8] = b"23456789";
        const SYMBOLS: &[u8] = b"!@#$%^&*-_=+?";

        let len = policy.length.clamp(8, 128);
        let mut classes: Vec<&[u8]> = Vec::new();
        if policy.uppercase {
            classes.push(UPPER);
        }
        if policy.lowercase {
            classes.push(LOWER);
        }
        if policy.digits {
            classes.push(DIGITS);
        }
        if policy.symbols {
            classes.push(SYMBOLS);
        }
        if classes.is_empty() {
            classes.push(LOWER);
            classes.push(DIGITS);
        }
        let mut combined = Vec::new();
        for c in &classes {
            combined.extend_from_slice(c);
        }

        // Expand entropy with SHA-256 counter mode so any length up to 128 has uniform bytes.
        let seed = sha256(entropy);
        let mut stream = Vec::with_capacity(len * 2);
        let mut ctr = 0u32;
        while stream.len() < len * 2 {
            let mut block = Vec::with_capacity(36);
            block.extend_from_slice(&seed);
            block.extend_from_slice(&ctr.to_be_bytes());
            stream.extend_from_slice(&sha256(&block));
            ctr += 1;
        }

        let mut chars = Vec::with_capacity(len);
        for (idx, class) in classes.iter().enumerate() {
            let b = usize::from(stream[idx]);
            chars.push(class[b % class.len()] as char);
        }
        for &byte in &stream[classes.len()..len] {
            let b = usize::from(byte);
            chars.push(combined[b % combined.len()] as char);
        }
        // Fisher-Yates shuffle using remaining stream bytes.
        for i in (1..chars.len()).rev() {
            let j = usize::from(stream[len + i]) % (i + 1);
            chars.swap(i, j);
        }
        chars.into_iter().collect()
    }
}

// ---------------------------------------------------------------------------
// Pure-Rust FIPS 180-4 SHA-256, RFC 2104 HMAC-SHA256, RFC 2898 PBKDF2, CTR
// ---------------------------------------------------------------------------

fn derive_vault_keys(password: &[u8], salt: &[u8], iterations: u32) -> ([u8; 32], [u8; 32]) {
    let dk = pbkdf2_hmac_sha256(password, salt, iterations);
    let enc_key = hmac_sha256(&dk, b"rustic-vault-enc-v1");
    let mac_key = hmac_sha256(&dk, b"rustic-vault-mac-v1");
    (enc_key, mac_key)
}

fn pbkdf2_hmac_sha256(password: &[u8], salt: &[u8], iterations: u32) -> [u8; 32] {
    let mut salt_block = Vec::with_capacity(salt.len() + 4);
    salt_block.extend_from_slice(salt);
    salt_block.extend_from_slice(&1u32.to_be_bytes());
    let mut u = hmac_sha256(password, &salt_block);
    let mut out = u;
    for _ in 1..iterations {
        u = hmac_sha256(password, &u);
        for (o, &b) in out.iter_mut().zip(u.iter()) {
            *o ^= b;
        }
    }
    out
}

fn sha256_ctr_xor(key: &[u8; 32], nonce: &[u8; 16], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut block_in = [0u8; 32 + 16 + 4];
    block_in[0..32].copy_from_slice(key);
    block_in[32..48].copy_from_slice(nonce);
    for (ctr, chunk) in data.chunks(32).enumerate() {
        block_in[48..52].copy_from_slice(&(ctr as u32).to_be_bytes());
        let ks = sha256(&block_in);
        for (&p, &k) in chunk.iter().zip(ks.iter()) {
            out.push(p ^ k);
        }
    }
    out
}

fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut k_block = [0u8; 64];
    if key.len() > 64 {
        let h = sha256(key);
        k_block[..32].copy_from_slice(&h);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= k_block[i];
        opad[i] ^= k_block[i];
    }
    let mut inner = Vec::with_capacity(64 + msg.len());
    inner.extend_from_slice(&ipad);
    inner.extend_from_slice(msg);
    let inner_hash = sha256(&inner);
    let mut outer = [0u8; 96];
    outer[..64].copy_from_slice(&opad);
    outer[64..].copy_from_slice(&inner_hash);
    sha256(&outer)
}

fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes(word.try_into().expect("4 bytes"));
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
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, delta) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(delta);
        }
    }
    let mut out = [0u8; 32];
    for (i, &word) in h.iter().enumerate() {
        out[i * 4..(i + 1) * 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn escape_field(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            other => out.push(other),
        }
    }
    out
}

fn unescape_field(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('t') => out.push('\t'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('\\') => out.push('\\'),
                Some(other) => out.push(other),
                None => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn csv_quote(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_owned()
    }
}

fn parse_csv_row(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if in_quotes {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    cur.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                cur.push(c);
            }
        } else if c == '"' {
            in_quotes = true;
        } else if c == ',' {
            out.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    out.push(cur);
    out
}
