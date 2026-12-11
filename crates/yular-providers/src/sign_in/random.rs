//! Random values for the sign-in: OAuth `state` and `nonce`, the PKCE
//! verifier and challenge, and the host ID.
//!
//! All of them come from the operating system's secure random number
//! generator, through the `getrandom` crate.

use std::io;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};

/// Fills `buffer` with secure random bytes.
fn fill(buffer: &mut [u8]) -> io::Result<()> {
    getrandom::fill(buffer).map_err(|err| io::Error::other(err.to_string()))
}

/// A fresh random value for OAuth `state`, `nonce` or a PKCE verifier:
/// 32 random bytes written as base64url without padding (43 characters).
///
/// 32 bytes are far more than anyone can guess, and 43 characters is the
/// shortest PKCE verifier RFC 7636 allows, so the same value suits all three.
pub(crate) fn url_safe_token() -> io::Result<String> {
    let mut bytes = [0u8; 32];
    fill(&mut bytes)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

/// The PKCE `code_challenge` for a verifier: the base64url-encoded SHA-256
/// digest of the verifier, without padding, as the sign-in docs require for
/// `code_challenge_method=S256`.
pub(crate) fn pkce_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// A new host ID in the `urn:uuid:` form the docs accept, built from a
/// random (version 4) UUID.
///
/// A version 4 UUID is 16 random bytes with six bits fixed to say "this is
/// a random UUID" (RFC 9562, section 5.4). Building it here takes a few lines
/// and saves a dependency.
pub(crate) fn uuid_v4_urn() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    fill(&mut bytes)?;
    // The high four bits of byte 6 hold the version: 4.
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    // The high two bits of byte 8 hold the variant: binary 10.
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(format!(
        "urn:uuid:{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_43_url_safe_characters_and_differ() {
        let one = url_safe_token().unwrap();
        let two = url_safe_token().unwrap();
        assert_eq!(one.len(), 43);
        assert!(
            one.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        );
        assert_ne!(one, two);
    }

    #[test]
    fn the_challenge_matches_the_rfc_7636_example() {
        // Appendix B of RFC 7636.
        assert_eq!(
            pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn host_ids_are_version_4_uuid_urns() {
        let id = uuid_v4_urn().unwrap();
        let uuid = id.strip_prefix("urn:uuid:").unwrap();
        let groups: Vec<&str> = uuid.split('-').collect();
        assert_eq!(
            groups.iter().map(|g| g.len()).collect::<Vec<_>>(),
            [8, 4, 4, 4, 12]
        );
        assert!(groups[2].starts_with('4'));
        assert!(matches!(&groups[3][..1], "8" | "9" | "a" | "b"));
        assert_ne!(id, uuid_v4_urn().unwrap());
    }
}
