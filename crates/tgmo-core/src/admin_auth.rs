//! Opaque bearer-token helpers for the optional Admin Web.
//!
//! Tokens are generated from the operating system's random source, returned to
//! the caller once, and persisted only as SHA-256 hashes.

use rand::RngCore;
use sha2::{Digest, Sha256};

pub const ADMIN_TOKEN_BYTES: usize = 32;

/// Generate a URL-safe lowercase hexadecimal token with 256 bits of entropy.
pub fn generate_admin_token() -> String {
    let mut bytes = [0_u8; ADMIN_TOKEN_BYTES];
    rand::rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

/// Hash a token with SHA-256. Callers must not persist the original value.
pub fn hash_admin_token(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

/// Cheap structural check before hashing untrusted cookie/body values.
pub fn token_has_expected_shape(token: &str) -> bool {
    token.len() == ADMIN_TOKEN_BYTES * 2 && token.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_tokens_are_distinct_and_hash_to_32_bytes() {
        let first = generate_admin_token();
        let second = generate_admin_token();
        assert!(token_has_expected_shape(&first));
        assert!(token_has_expected_shape(&second));
        assert_ne!(first, second);
        assert_eq!(hash_admin_token(&first).len(), 32);
        assert_eq!(hash_admin_token(&first), hash_admin_token(&first));
    }

    #[test]
    fn token_shape_rejects_short_or_non_hex_values() {
        assert!(!token_has_expected_shape(""));
        assert!(!token_has_expected_shape("abc"));
        assert!(!token_has_expected_shape(&"g".repeat(64)));
        assert!(!token_has_expected_shape(&"a".repeat(63)));
    }
}
