//! The plaintext the iOS vault encrypts. ECIES in the Secure Enclave takes no associated
//! data, so the binding travels inside the ciphertext and is checked after decryption:
//! `v (1) ‖ len(binding) (u16 BE) ‖ binding ‖ seeds`.

use super::VaultError;
use zeroize::Zeroizing;

const V: u8 = 1;

pub fn seal(binding: &[u8], seeds: &[u8]) -> Zeroizing<Vec<u8>> {
    let len = u16::try_from(binding.len()).unwrap_or(u16::MAX);
    let mut v = Zeroizing::new(Vec::with_capacity(3 + binding.len() + seeds.len()));
    v.push(V);
    v.extend_from_slice(&len.to_be_bytes());
    v.extend_from_slice(&binding[..usize::from(len)]);
    v.extend_from_slice(seeds);
    v
}

/// The seeds, if `envelope` is version 1 and bound to `binding`.
pub fn open(envelope: &[u8], binding: &[u8]) -> Result<Zeroizing<Vec<u8>>, VaultError> {
    let bad = |m: &str| VaultError::Unavailable(m.to_string());
    let (&v, rest) = envelope
        .split_first()
        .ok_or_else(|| bad("empty envelope"))?;
    if v != V {
        return Err(bad("unknown envelope version"));
    }
    if rest.len() < 2 {
        return Err(bad("short envelope"));
    }
    let n = usize::from(u16::from_be_bytes([rest[0], rest[1]]));
    let rest = &rest[2..];
    if rest.len() < n {
        return Err(bad("short envelope"));
    }
    let (b, seeds) = rest.split_at(n);
    if b != binding {
        return Err(bad("the blob is bound to other keys"));
    }
    Ok(Zeroizing::new(seeds.to_vec()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_binding() {
        let env = seal(b"ottiri-mobile-seeds-v1\nAAAA", &[7u8; 64]);
        assert_eq!(
            &open(&env, b"ottiri-mobile-seeds-v1\nAAAA").unwrap()[..],
            &[7u8; 64][..]
        );
        assert!(matches!(
            open(&env, b"ottiri-mobile-seeds-v1\nBBBB"),
            Err(VaultError::Unavailable(_))
        ));
        let mut v2 = env.to_vec();
        v2[0] = 2;
        assert!(open(&v2, b"ottiri-mobile-seeds-v1\nAAAA").is_err());
        assert!(open(&env[..10], b"ottiri-mobile-seeds-v1\nAAAA").is_err());
        assert!(open(&[], b"").is_err());
    }
}
