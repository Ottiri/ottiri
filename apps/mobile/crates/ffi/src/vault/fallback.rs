//! Which wrapping key a new identity gets: the Secure Enclave, and a software key only
//! where there is no Secure Enclave by design (the simulator). On a device a Secure Enclave
//! failure is an error; it never quietly becomes a software identity.

use super::VaultError;
use crate::types::KeyProtection;

/// `attempt(true)` makes a Secure Enclave key, `attempt(false)` a software one.
pub fn create_key<K>(
    attempt: &mut dyn FnMut(bool) -> Result<K, VaultError>,
    software_allowed: bool,
) -> Result<(K, KeyProtection), VaultError> {
    match attempt(true) {
        Ok(k) => Ok((k, KeyProtection::SecureEnclave)),
        Err(e) if !software_allowed => Err(e),
        Err(_) => attempt(false).map(|k| (k, KeyProtection::Software)),
    }
}

/// The simulator targets, which have no Secure Enclave.
pub const SIMULATOR: bool = cfg!(any(
    target_abi = "sim",
    all(target_os = "ios", target_arch = "x86_64")
));

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failing_enclave_never_makes_a_software_identity_on_a_device() {
        let mut calls = vec![];
        let r = create_key(
            &mut |enclave| {
                calls.push(enclave);
                if enclave {
                    Err(VaultError::Failed("no enclave".into()))
                } else {
                    Ok(())
                }
            },
            false,
        );
        assert_eq!(r, Err(VaultError::Failed("no enclave".into())));
        assert_eq!(calls, vec![true]);
    }

    #[test]
    fn the_simulator_falls_back_to_software() {
        let r = create_key(
            &mut |enclave| {
                if enclave {
                    Err(VaultError::Failed("no enclave".into()))
                } else {
                    Ok(7)
                }
            },
            true,
        );
        assert_eq!(r, Ok((7, KeyProtection::Software)));
        assert_eq!(
            create_key(&mut |_| Ok::<_, VaultError>(1), false),
            Ok((1, KeyProtection::SecureEnclave))
        );
    }
}
