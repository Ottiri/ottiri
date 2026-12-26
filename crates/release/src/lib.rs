//! The signature on an Ottiri release: a minisign signature (prehashed, with a trusted
//! comment), and the public key that checks it, each written as base64 of its minisign text.

use base64::Engine;
use std::fmt;

/// Why a signature was not accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SigError {
    /// The public key is not one (never the signer's fault).
    Key(String),
    /// There is no signature.
    Missing,
    /// The signature is not one: bad base64, not UTF-8, not a minisign signature.
    Malformed(String),
    /// The signature was made with another key.
    WrongKey,
    /// The signature does not match the bytes, or its trusted comment was changed.
    Invalid,
}

impl fmt::Display for SigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SigError::Key(e) => write!(f, "the release key is unusable: {e}"),
            SigError::Missing => f.write_str("the build is not signed"),
            SigError::Malformed(e) => write!(f, "the signature is malformed: {e}"),
            SigError::WrongKey => f.write_str("the build is signed with another key"),
            SigError::Invalid => f.write_str("the signature does not match the build"),
        }
    }
}

impl std::error::Error for SigError {}

fn b64_text(s: &str) -> Result<String, String> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(s.trim())
        .map_err(|e| format!("not base64: {e}"))?;
    String::from_utf8(bytes).map_err(|_| "not UTF-8 text".to_string())
}

/// Check `sig_b64` (the contents of a `.sig` file) over `data` with public key `key_b64`
/// (base64 of the minisign public key text). The trusted comment is covered.
pub fn verify(key_b64: &str, data: &[u8], sig_b64: &str) -> Result<(), SigError> {
    let key = b64_text(key_b64)
        .and_then(|t| minisign_verify::PublicKey::decode(&t).map_err(|e| e.to_string()))
        .map_err(SigError::Key)?;
    if sig_b64.trim().is_empty() {
        return Err(SigError::Missing);
    }
    let sig = b64_text(sig_b64)
        .and_then(|t| minisign_verify::Signature::decode(&t).map_err(|e| e.to_string()))
        .map_err(SigError::Malformed)?;
    match key.verify(data, &sig, false) {
        Ok(()) => Ok(()),
        Err(minisign_verify::Error::UnexpectedKeyId) => Err(SigError::WrongKey),
        Err(_) => Err(SigError::Invalid),
    }
}

#[cfg(feature = "test-sign")]
pub mod test_sign;

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE_PUB: &str = include_str!("../tests/fixtures/fixture.key.pub");
    const FIXTURE_DATA: &[u8] = include_bytes!("../tests/fixtures/payload.txt");
    const FIXTURE_SIG: &str = include_str!("../tests/fixtures/payload.txt.sig");

    /// A signature that another implementation made with a throwaway key verifies.
    #[test]
    fn a_foreign_signature_verifies() {
        assert_eq!(verify(FIXTURE_PUB, FIXTURE_DATA, FIXTURE_SIG), Ok(()));
    }

    /// A valid key that signed none of the fixtures.
    const OTHER_PUB: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IEE3MTg4QTIzOTgwNTJBNzAKUldSd0tnV1lJNG9ZcDRidXZKU2hFWm9TUGdneXFkWnRlTTlFc1BpaW5oUnZqRExodFhUeS9jWUwK";

    #[test]
    fn a_build_without_a_key_accepts_nothing() {
        assert!(matches!(
            verify("", FIXTURE_DATA, FIXTURE_SIG),
            Err(SigError::Key(_))
        ));
    }

    #[test]
    fn fixture_tampered_or_foreign_refused() {
        let mut data = FIXTURE_DATA.to_vec();
        data[0] ^= 1;
        assert_eq!(
            verify(FIXTURE_PUB, &data, FIXTURE_SIG),
            Err(SigError::Invalid)
        );
        assert_eq!(
            verify(OTHER_PUB, FIXTURE_DATA, FIXTURE_SIG),
            Err(SigError::WrongKey)
        );
        assert_eq!(
            verify(FIXTURE_PUB, FIXTURE_DATA, ""),
            Err(SigError::Missing)
        );
        assert!(matches!(
            verify(FIXTURE_PUB, FIXTURE_DATA, "%%%"),
            Err(SigError::Malformed(_))
        ));
        let not_utf8 = base64::engine::general_purpose::STANDARD.encode([0xff, 0xfe, 0x00]);
        assert!(matches!(
            verify(FIXTURE_PUB, FIXTURE_DATA, &not_utf8),
            Err(SigError::Malformed(_))
        ));
        let not_minisign = base64::engine::general_purpose::STANDARD.encode("hello\nworld\n");
        assert!(matches!(
            verify(FIXTURE_PUB, FIXTURE_DATA, &not_minisign),
            Err(SigError::Malformed(_))
        ));
        assert!(matches!(
            verify("not a key", FIXTURE_DATA, FIXTURE_SIG),
            Err(SigError::Key(_))
        ));
    }

    /// The trusted comment is signed too: changing it fails.
    #[test]
    fn fixture_trusted_comment_altered_refused() {
        let text = b64_text(FIXTURE_SIG).unwrap();
        let altered = text.replace("file:payload.txt", "file:payload.bin");
        assert_ne!(altered, text);
        let sig = base64::engine::general_purpose::STANDARD.encode(altered);
        assert_eq!(
            verify(FIXTURE_PUB, FIXTURE_DATA, &sig),
            Err(SigError::Invalid)
        );
    }
}
