//! The lowercase hex SHA-256 used for EPUB checks and resource ids.

use sha2::{Digest, Sha256};

/// The lowercase hex SHA-256 of `bytes`, the form stored with a copy and used as a resource id.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(64);
    for byte in Sha256::digest(bytes) {
        out.extend(char::from_digit(u32::from(byte >> 4), 16));
        out.extend(char::from_digit(u32::from(byte & 15), 16));
    }
    out
}
