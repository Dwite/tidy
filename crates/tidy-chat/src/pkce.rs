//! PKCE (RFC 7636) with the S256 method, and the OAuth `state` value.
//!
//! Same recipe as Codex CLI (`codex-rs/login/src/oauth/pkce.rs`): 64 random bytes, base64url
//! without padding, make the verifier (86 characters, inside the 43 to 128 the RFC allows); the
//! challenge is `BASE64URL(SHA256(verifier))`.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};

use crate::secret::Secret;

/// A verifier and its S256 challenge.
#[derive(Clone)]
pub struct Pkce {
    verifier: Secret,
    challenge: String,
}

/// The verifier is not one RFC 7636 allows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("not a PKCE verifier: 43 to 128 characters from A-Z a-z 0-9 - . _ ~")]
pub struct BadVerifier;

impl std::fmt::Debug for Pkce {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Pkce(<redacted>)")
    }
}

impl Pkce {
    /// A fresh pair from the system's random source.
    pub fn generate() -> Result<Self, getrandom::Error> {
        let mut bytes = [0u8; 64];
        getrandom::fill(&mut bytes)?;
        let verifier = URL_SAFE_NO_PAD.encode(bytes);
        // 64 bytes make 86 base64url characters: always a valid verifier.
        Ok(Self::of(verifier))
    }

    /// The pair for a given verifier. For tests against the RFC's vector.
    pub fn from_verifier(verifier: &str) -> Result<Self, BadVerifier> {
        let ok = (43..=128).contains(&verifier.len())
            && verifier
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~'));
        if ok {
            Ok(Self::of(verifier.to_owned()))
        } else {
            Err(BadVerifier)
        }
    }

    fn of(verifier: String) -> Self {
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        Self {
            verifier: Secret::new(verifier),
            challenge,
        }
    }

    /// For the token request only.
    pub fn verifier(&self) -> &str {
        self.verifier.expose()
    }

    /// For the authorization URL.
    pub fn challenge(&self) -> &str {
        &self.challenge
    }
}

/// A random `state` value: 32 bytes, base64url without padding.
pub fn random_state() -> Result<String, getrandom::Error> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RFC 7636, Appendix B.
    const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    const CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";

    #[test]
    fn rfc_7636_appendix_b_vector() {
        let p = Pkce::from_verifier(VERIFIER).expect("a valid verifier");
        assert_eq!(p.challenge(), CHALLENGE);
        assert_eq!(p.verifier(), VERIFIER);
    }

    #[test]
    fn a_fresh_pair_is_valid_and_matches_its_own_verifier() {
        let p = Pkce::generate().expect("random");
        assert_eq!(p.verifier().len(), 86);
        let again = Pkce::from_verifier(p.verifier()).expect("valid");
        assert_eq!(again.challenge(), p.challenge());
        assert_eq!(p.challenge().len(), 43, "SHA-256 in base64url, no padding");
    }

    #[test]
    fn fresh_pairs_differ() {
        let a = Pkce::generate().expect("random");
        let b = Pkce::generate().expect("random");
        assert_ne!(a.verifier(), b.verifier());
        assert_ne!(random_state().unwrap(), random_state().unwrap());
    }

    #[test]
    fn verifier_length_and_alphabet_are_checked() {
        assert_eq!(
            Pkce::from_verifier(&"a".repeat(42)).unwrap_err(),
            BadVerifier
        );
        assert!(Pkce::from_verifier(&"a".repeat(43)).is_ok());
        assert!(Pkce::from_verifier(&"a".repeat(128)).is_ok());
        assert_eq!(
            Pkce::from_verifier(&"a".repeat(129)).unwrap_err(),
            BadVerifier
        );
        let bad = format!("{}+", "a".repeat(50));
        assert_eq!(Pkce::from_verifier(&bad).unwrap_err(), BadVerifier);
    }

    #[test]
    fn debug_shows_neither_half() {
        let p = Pkce::from_verifier(VERIFIER).unwrap();
        let s = format!("{p:?}");
        assert!(!s.contains(VERIFIER) && !s.contains(CHALLENGE), "{s}");
    }
}
