//! The iOS vault: a P-256 key in the Secure Enclave (`kSecAttrTokenIDSecureEnclave`,
//! accessible after first unlock, this device only) wraps the seeds with
//! `ECIESEncryptionCofactorVariableIVX963SHA256AESGCM`. ECIES takes no associated data, so
//! the binding goes inside the ciphertext ([`super::envelope`]). The simulator has no Secure
//! Enclave: there, and only there, the key is an ordinary keychain key and the protection is
//! `Software`.
//!
//! Two keys, never the same one: the seed vault ([`LABEL`], the app's default keychain
//! group) and the seal vault ([`LABEL_SEAL`], in the keychain group the Notification Service
//! Extension shares, read from the bundle's `OttiriKeychainGroup` Info.plist key). The
//! extension can use the seal key and never sees the seed key.
//!
//! Compiled only for iOS, and built and tested only in CI (no Mac on the dev box).

use super::{envelope, SeedVault, VaultError, Wrapped};
use crate::types::KeyProtection;
use core_foundation::base::{CFType, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::dictionary::CFDictionary;
use core_foundation::number::CFNumber;
use core_foundation::string::CFString;
use security_framework::access_control::{ProtectionMode, SecAccessControl};
use security_framework::item::{ItemClass, ItemSearchOptions, KeyClass, Reference, SearchResult};
use security_framework::key::{Algorithm, SecKey};
use security_framework_sys::access_control::kSecAccessControlPrivateKeyUsage;
use security_framework_sys::item::{
    kSecAttrAccessControl, kSecAttrAccessGroup, kSecAttrIsPermanent, kSecAttrKeySizeInBits,
    kSecAttrKeyType, kSecAttrKeyTypeECSECPrimeRandom, kSecAttrLabel, kSecAttrTokenID,
    kSecAttrTokenIDSecureEnclave, kSecPrivateKeyAttrs,
};
use std::sync::Mutex;
use zeroize::Zeroizing;

pub const ALG: &str = "ios-p256-ecies-v1";
/// The seed vault's keychain label (the app's default access group: the extension never
/// sees it).
pub const LABEL: &str = "com.ottiri.app.vault.v1";
/// The seal vault's keychain label, in the shared access group.
pub const LABEL_SEAL: &str = "com.ottiri.app.seal.v1";
/// The Info.plist key that names the shared keychain group (`$(AppIdentifierPrefix)
/// com.ottiri.app.shared`, in the app's and the extension's plist).
pub const GROUP_INFO_KEY: &str = "OttiriKeychainGroup";
const ECIES: Algorithm = Algorithm::ECIESEncryptionCofactorVariableIVX963SHA256AESGCM;

pub struct EnclaveVault {
    /// Serializes create-or-find, so two wraps never make two keys.
    lock: Mutex<()>,
    label: &'static str,
    /// `None`: the default group (and the only one on the simulator's unit tests, which
    /// have no entitlements).
    access_group: Option<String>,
}

impl Default for EnclaveVault {
    /// The seed vault, in the app's default group.
    fn default() -> Self {
        EnclaveVault {
            lock: Mutex::new(()),
            label: LABEL,
            access_group: None,
        }
    }
}

impl EnclaveVault {
    /// The seal vault: its own key, in the group the bundle names (none without one).
    pub fn seal() -> Self {
        EnclaveVault {
            lock: Mutex::new(()),
            label: LABEL_SEAL,
            access_group: access_group_from_bundle(),
        }
    }
}

/// The bundle's `OttiriKeychainGroup` (expanded at build time), if it has one.
fn access_group_from_bundle() -> Option<String> {
    use core_foundation::bundle::CFBundle;
    let info = CFBundle::main_bundle().info_dictionary();
    let v = info.find(CFString::new(GROUP_INFO_KEY))?;
    let s = v.downcast::<CFString>()?.to_string();
    (!s.is_empty() && !s.contains("$(")).then_some(s)
}

fn failed(e: impl std::fmt::Display) -> VaultError {
    VaultError::Failed(e.to_string())
}

fn find(label: &str, group: Option<&str>) -> Result<Option<SecKey>, VaultError> {
    let mut o = ItemSearchOptions::new();
    o.class(ItemClass::key())
        .key_class(KeyClass::private())
        .label(label)
        .load_refs(true)
        .limit(1);
    if let Some(g) = group {
        o.access_group(g);
    }
    let found = o.search();
    match found {
        Ok(items) => Ok(items.into_iter().find_map(|r| match r {
            SearchResult::Ref(Reference::Key(k)) => Some(k),
            _ => None,
        })),
        // errSecItemNotFound
        Err(e) if e.code() == -25300 => Ok(None),
        Err(e) => Err(failed(e)),
    }
}

/// A permanent P-256 private key labelled `label` (in `group` when set), in the Secure
/// Enclave (a keychain key on the simulator only).
fn create(label: &str, group: Option<&str>) -> Result<(SecKey, KeyProtection), VaultError> {
    let attempt = |enclave: bool| -> Result<SecKey, VaultError> {
        let flags = if enclave {
            kSecAccessControlPrivateKeyUsage
        } else {
            0
        };
        let ac = SecAccessControl::create_with_protection(
            Some(ProtectionMode::AccessibleAfterFirstUnlockThisDeviceOnly),
            flags,
        )
        .map_err(failed)?;
        let mut private_pairs: Vec<(CFString, CFType)> = vec![
            (
                unsafe { CFString::wrap_under_get_rule(kSecAttrIsPermanent) },
                CFBoolean::true_value().as_CFType(),
            ),
            (
                unsafe { CFString::wrap_under_get_rule(kSecAttrLabel) },
                CFString::new(label).as_CFType(),
            ),
            (
                unsafe { CFString::wrap_under_get_rule(kSecAttrAccessControl) },
                ac.as_CFType(),
            ),
        ];
        if let Some(g) = group {
            private_pairs.push((
                unsafe { CFString::wrap_under_get_rule(kSecAttrAccessGroup) },
                CFString::new(g).as_CFType(),
            ));
        }
        let private: CFDictionary<CFString, CFType> =
            CFDictionary::from_CFType_pairs(&private_pairs);
        let mut pairs: Vec<(CFString, CFType)> = vec![
            (
                unsafe { CFString::wrap_under_get_rule(kSecAttrKeyType) },
                unsafe { CFString::wrap_under_get_rule(kSecAttrKeyTypeECSECPrimeRandom) }
                    .as_CFType(),
            ),
            (
                unsafe { CFString::wrap_under_get_rule(kSecAttrKeySizeInBits) },
                CFNumber::from(256i32).as_CFType(),
            ),
            (
                unsafe { CFString::wrap_under_get_rule(kSecPrivateKeyAttrs) },
                private.as_CFType(),
            ),
        ];
        if enclave {
            pairs.push((
                unsafe { CFString::wrap_under_get_rule(kSecAttrTokenID) },
                unsafe { CFString::wrap_under_get_rule(kSecAttrTokenIDSecureEnclave) }.as_CFType(),
            ));
        }
        let attrs = CFDictionary::from_CFType_pairs(&pairs);
        #[allow(deprecated)]
        SecKey::generate(attrs.to_untyped()).map_err(|e| failed(e.description()))
    };
    // A software key only on the simulator; on a device a Secure Enclave failure is an
    // error.
    super::fallback::create_key(&mut |enclave| attempt(enclave), super::fallback::SIMULATOR)
}

fn protection_of(key: &SecKey) -> KeyProtection {
    let token = key
        .attributes()
        .find(unsafe { kSecAttrTokenID } as *const _)
        .map(|v| unsafe { CFString::wrap_under_get_rule(v.cast()) }.to_string());
    let enclave =
        unsafe { CFString::wrap_under_get_rule(kSecAttrTokenIDSecureEnclave) }.to_string();
    if token.as_deref() == Some(enclave.as_str()) {
        KeyProtection::SecureEnclave
    } else {
        KeyProtection::Software
    }
}

/// ECIES with `key`'s public half over a binding envelope.
pub(crate) fn seal_with(key: &SecKey, plain: &[u8], aad: &[u8]) -> Result<Vec<u8>, VaultError> {
    let public = key
        .public_key()
        .ok_or_else(|| VaultError::Failed("no public key".into()))?;
    let env = envelope::seal(aad, plain);
    public
        .encrypt_data(ECIES, &env)
        .map_err(|e| failed(e.description()))
}

pub(crate) fn open_with(
    key: &SecKey,
    blob: &[u8],
    aad: &[u8],
) -> Result<Zeroizing<Vec<u8>>, VaultError> {
    let env = Zeroizing::new(
        key.decrypt_data(ECIES, blob)
            .map_err(|_| VaultError::Unavailable("the blob does not open".into()))?,
    );
    envelope::open(&env, aad)
}

impl SeedVault for EnclaveVault {
    fn wrap(&self, plain: &[u8], aad: &[u8]) -> Result<Wrapped, VaultError> {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let group = self.access_group.as_deref();
        let (key, protection) = match find(self.label, group)? {
            Some(k) => {
                let p = protection_of(&k);
                (k, p)
            }
            None => create(self.label, group)?,
        };
        Ok(Wrapped {
            alg: ALG.into(),
            blob: seal_with(&key, plain, aad)?,
            protection,
        })
    }

    fn unwrap(&self, alg: &str, blob: &[u8], aad: &[u8]) -> Result<Zeroizing<Vec<u8>>, VaultError> {
        if alg != ALG {
            return Err(VaultError::Unavailable(format!("unknown vault {alg}")));
        }
        let key = find(self.label, self.access_group.as_deref())?
            .ok_or_else(|| VaultError::Unavailable("the wrapping key is gone".into()))?;
        open_with(&key, blob, aad)
    }

    fn destroy(&self) -> Result<(), VaultError> {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut o = ItemSearchOptions::new();
        o.class(ItemClass::key())
            .key_class(KeyClass::private())
            .label(self.label);
        if let Some(g) = &self.access_group {
            o.access_group(g);
        }
        match o.delete() {
            Ok(()) => Ok(()),
            Err(e) if e.code() == -25300 => Ok(()),
            Err(e) => Err(failed(e)),
        }
    }
}

/// Run on the iOS simulator in CI (`cargo test --lib --target aarch64-apple-ios-sim`): the
/// real Security framework, with a key that never touches the keychain.
#[cfg(test)]
mod tests {
    use super::*;
    use security_framework::key::{GenerateKeyOptions, KeyType};

    fn ephemeral() -> SecKey {
        let mut o = GenerateKeyOptions::default();
        o.set_key_type(KeyType::ec_sec_prime_random());
        o.set_size_in_bits(256);
        SecKey::new(&o).expect("a P-256 key")
    }

    #[test]
    fn ecies_round_trip_and_changed_binding_is_refused() {
        let key = ephemeral();
        let seeds = [9u8; 64];
        let aad = b"ottiri-mobile-seeds-v1\nKEY-A";
        let blob = seal_with(&key, &seeds, aad).unwrap();
        assert_eq!(&open_with(&key, &blob, aad).unwrap()[..], &seeds[..]);
        assert!(matches!(
            open_with(&key, &blob, b"ottiri-mobile-seeds-v1\nKEY-B"),
            Err(VaultError::Unavailable(_))
        ));
        let mut tampered = blob.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 1;
        assert!(matches!(
            open_with(&key, &tampered, aad),
            Err(VaultError::Unavailable(_))
        ));
        assert!(matches!(
            open_with(&ephemeral(), &blob, aad),
            Err(VaultError::Unavailable(_))
        ));
    }
}
