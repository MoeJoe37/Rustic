//! Shared fixtures: deterministic keys and package builders.

#![allow(dead_code, reason = "each test binary uses a subset")]

use rustic_extensions::package::{ExtensionId, pack};
use rustic_net::crypto::SigningKey;

pub fn key(seed: u8) -> SigningKey {
    SigningKey::from_seed(&[seed; 32]).unwrap()
}

pub fn id_of(seed: u8) -> ExtensionId {
    ExtensionId::from_public_key(&key(seed).public_key())
}

pub fn package(seed: u8, manifest: &str, files: &[(&str, &str)]) -> Vec<u8> {
    let mut all: Vec<(&str, &[u8])> = vec![("manifest.json", manifest.as_bytes())];
    for (path, text) in files {
        all.push((path, text.as_bytes()));
    }
    pack(&all, &key(seed)).unwrap()
}

pub fn manifest(extra: &str) -> String {
    format!(
        r#"{{"manifest_version": 2, "name": "Test", "version": "1.0",
            "rustic": {{"api_version": 1, "min_host_version": "0.9"}}{extra}}}"#
    )
}
