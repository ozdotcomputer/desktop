//! PKCE (RFC 7636, S256 only) and the OAuth `state` value.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};

/// A PKCE pair for one authorization request.
pub struct Pkce {
    /// Sent only to the token endpoint.
    pub verifier: String,
    /// `BASE64URL(SHA256(verifier))`, sent to the authorize endpoint.
    pub challenge: String,
}

impl Pkce {
    /// A fresh pair. The verifier is 32 random bytes, base64url without
    /// padding: 43 characters from the unreserved set.
    pub fn new() -> Pkce {
        let verifier = URL_SAFE_NO_PAD.encode(random_bytes::<32>());
        let challenge = challenge_for(&verifier);
        Pkce {
            verifier,
            challenge,
        }
    }
}

impl Default for Pkce {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for Pkce {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pkce")
            .field("verifier", &"<redacted>")
            .field("challenge", &self.challenge)
            .finish()
    }
}

/// The S256 challenge for `verifier`.
pub fn challenge_for(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// A fresh, unguessable `state` for one authorization request.
pub fn random_state() -> String {
    URL_SAFE_NO_PAD.encode(random_bytes::<32>())
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut buf = [0u8; N];
    // Without an OS random source there is no safe way to sign in at all.
    getrandom::fill(&mut buf).expect("OS random source");
    buf
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc7636_appendix_b_vector() {
        assert_eq!(
            challenge_for("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn verifier_is_valid_and_matches_challenge() {
        let p = Pkce::new();
        assert_eq!(p.verifier.len(), 43);
        assert!(
            p.verifier
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-._~".contains(c))
        );
        assert_eq!(p.challenge, challenge_for(&p.verifier));
    }

    #[test]
    fn pairs_and_states_are_fresh() {
        assert_ne!(Pkce::new().verifier, Pkce::new().verifier);
        let s = random_state();
        assert_eq!(s.len(), 43);
        assert_ne!(s, random_state());
    }

    #[test]
    fn debug_hides_the_verifier() {
        let p = Pkce::new();
        assert!(!format!("{p:?}").contains(&p.verifier));
    }
}
