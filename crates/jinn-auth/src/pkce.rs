//! The per-attempt values a sign-in is bound to: PKCE, `state`, and `nonce`.
//!
//! Every sign-in mints a fresh set. The verifier proves to the token endpoint
//! that the caller is the one that started the flow; `state` proves to the
//! loopback listener that a callback belongs to the attempt it is waiting
//! on; `nonce` proves that the identity token was issued for this attempt.

use base64::Engine as _;
use rand::RngCore as _;
use sha2::{Digest, Sha256};

/// The number of random bytes behind each value. 32 is 256 bits.
const BYTES: usize = 32;

/// A fresh set of sign-in bindings.
#[derive(Debug, Clone)]
pub struct Pkce {
    /// Sent in the authorize URL; the callback must return it unchanged.
    pub state: String,
    /// Sent in the authorize URL; the identity token must carry it.
    pub nonce: String,
    /// Kept in memory, sent only to the token endpoint.
    pub verifier: String,
    /// The base64url SHA-256 of `verifier`, sent in the authorize URL.
    pub challenge: String,
}

impl Pkce {
    /// Mints a fresh set.
    #[must_use]
    pub fn generate() -> Self {
        let verifier = random();
        let digest = Sha256::digest(verifier.as_bytes());
        Self {
            state: random(),
            nonce: random(),
            challenge: base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest),
            verifier,
        }
    }
}

/// A base64url string of `BYTES` random bytes, unpadded.
fn random() -> String {
    let mut bytes = [0u8; BYTES];
    rand::rng().fill_bytes(&mut bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, reason = "test code")]

    use super::*;

    #[rstest::rstest]
    fn challenge_is_the_base64url_sha256_of_the_verifier() {
        // Given a fresh set.
        let pkce = Pkce::generate();

        // When recomputing the challenge from the verifier.
        let digest = Sha256::digest(pkce.verifier.as_bytes());
        let expected = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest);

        // Then it matches.
        assert_eq!(pkce.challenge, expected);
    }

    #[rstest::rstest]
    fn two_sets_share_no_value() {
        // Given two fresh sets.
        let a = Pkce::generate();
        let b = Pkce::generate();

        // Then every value differs.
        assert_ne!(a.state, b.state);
        assert_ne!(a.nonce, b.nonce);
        assert_ne!(a.verifier, b.verifier);
    }

    #[rstest::rstest]
    fn no_value_carries_url_unsafe_characters() {
        // Given a fresh set.
        let pkce = Pkce::generate();

        // Then each value is base64url without padding.
        for value in [&pkce.state, &pkce.nonce, &pkce.verifier, &pkce.challenge] {
            assert!(!value.contains(['+', '/', '=']), "{value}");
        }
    }
}
