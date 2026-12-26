//! The seed vault: a key held by the phone's hardware (Android Keystore, StrongBox when the
//! phone has one; the iOS Secure Enclave) wraps this device's two private seeds. Neither
//! Ed25519 nor X25519 is a curve that hardware supports, so the seeds cannot be hardware keys
//! themselves; the wrapped blob is all that is stored, and only Rust unwraps it, into memory
//! that is wiped on drop. JavaScript never sees a seed, a blob or a key handle.
//!
//! Plaintext: `sign_seed ‖ noise_seed` (64 bytes). Associated data:
//! `"ottiri-mobile-seeds-v1\n" ‖ b64u(signKey)`, so a blob only unwraps for the keys it was
//! made for. After unwrapping, the derived public keys are checked against the stored ones.
//!
//! **The seal vault** ([`Purpose::Seal`]) is a second, separate wrapping key for the seal
//! secrets that open pushes: 32 bytes, bound to `"ottiri-mobile-seal-v1\n" ‖ ringId ‖ "\n" ‖
//! b64u(sealKey)`. On iOS its key sits in a keychain group the Notification Service Extension
//! shares; the seed key stays in the app's own group, so the extension can open pushes but can
//! never unwrap the device's seeds.

use crate::types::KeyProtection;
use ottiri_protocol::ring::SignKey;
use zeroize::Zeroizing;

#[cfg(target_os = "android")]
pub mod android;
#[cfg_attr(target_os = "android", allow(dead_code))]
pub mod envelope;
#[cfg_attr(not(target_os = "ios"), allow(dead_code))]
pub mod fallback;
#[cfg(target_os = "ios")]
pub mod ios;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub mod soft;

pub const AAD_CONTEXT: &str = "ottiri-mobile-seeds-v1\n";
pub const SEEDS_LEN: usize = 64;

/// The seal vault's associated data context: a seal secret's blob is bound to its Ring
/// and its seal key.
pub const SEAL_AAD_CONTEXT: &str = "ottiri-mobile-seal-v1\n";
/// A seal secret: one X25519 scalar.
pub const SEAL_LEN: usize = 32;

/// The associated data a blob is bound to.
pub fn aad(sign_key: &SignKey) -> Vec<u8> {
    let mut v = AAD_CONTEXT.as_bytes().to_vec();
    v.extend_from_slice(sign_key.to_b64().as_bytes());
    v
}

/// `"ottiri-mobile-seal-v1\n" ‖ ringId ‖ "\n" ‖ b64u(sealKey)`: what a seal secret's blob is
/// bound to.
pub fn seal_aad(ring: &str, seal_key_b64: &str) -> Vec<u8> {
    let mut v = SEAL_AAD_CONTEXT.as_bytes().to_vec();
    v.extend_from_slice(ring.as_bytes());
    v.push(b'\n');
    v.extend_from_slice(seal_key_b64.as_bytes());
    v
}

/// What a vault's wrapping key is for. The two never share a key: the seal key (the push
/// opener's, which the iOS Notification Service Extension can use too) never unwraps the
/// device's seeds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    /// The device's sign and Noise seeds (the app only).
    Seeds,
    /// The seal secrets that open pushes (the app and the push opener).
    Seal,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VaultError {
    /// The wrapping key is gone or does not open this blob: the keys are lost for good.
    Unavailable(String),
    /// Anything else (the keystore is busy, locked, broken); trying again may help.
    Failed(String),
}

impl std::fmt::Display for VaultError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            VaultError::Unavailable(m) => write!(f, "keys unavailable: {m}"),
            VaultError::Failed(m) => f.write_str(m),
        }
    }
}

/// A wrapped blob and how its wrapping key is held.
pub struct Wrapped {
    pub alg: String,
    pub blob: Vec<u8>,
    pub protection: KeyProtection,
}

pub trait SeedVault: Send + Sync {
    /// Wraps `plain` bound to `aad`, creating the wrapping key if there is none. Called only
    /// when no wrapped blob exists on disk (a new identity).
    fn wrap(&self, plain: &[u8], aad: &[u8]) -> Result<Wrapped, VaultError>;
    /// Never creates a key: a blob whose key is gone is [`VaultError::Unavailable`].
    fn unwrap(&self, alg: &str, blob: &[u8], aad: &[u8]) -> Result<Zeroizing<Vec<u8>>, VaultError>;
    /// Deletes the wrapping key ("reset this phone").
    fn destroy(&self) -> Result<(), VaultError>;
}

/// This platform's vault.
#[cfg(target_os = "android")]
pub fn platform(_data_dir: &std::path::Path) -> std::sync::Arc<dyn SeedVault> {
    std::sync::Arc::new(android::AndroidVault::seeds())
}

#[cfg(target_os = "ios")]
pub fn platform(_data_dir: &std::path::Path) -> std::sync::Arc<dyn SeedVault> {
    std::sync::Arc::new(ios::EnclaveVault::default())
}

/// Hosts (tests, the dev harness) only: a key file next to the store.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn platform(data_dir: &std::path::Path) -> std::sync::Arc<dyn SeedVault> {
    std::sync::Arc::new(soft::SoftVault::new(data_dir.join("soft-vault.key")))
}

/// This platform's seal vault ([`Purpose::Seal`]): its own Keystore alias on Android
/// (`ottiri.seal.v1`, installed with `VaultBridge.installSeal`), its own Secure Enclave key in
/// the keychain group the extension shares on iOS.
#[cfg(target_os = "android")]
pub fn seal_platform(_push_dir: &std::path::Path) -> std::sync::Arc<dyn SeedVault> {
    std::sync::Arc::new(android::AndroidVault::seal())
}

#[cfg(target_os = "ios")]
pub fn seal_platform(_push_dir: &std::path::Path) -> std::sync::Arc<dyn SeedVault> {
    std::sync::Arc::new(ios::EnclaveVault::seal())
}

/// Hosts only: a key file in the push directory (the opener in tests finds it there too).
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn seal_platform(push_dir: &std::path::Path) -> std::sync::Arc<dyn SeedVault> {
    std::sync::Arc::new(soft::SoftVault::new(push_dir.join(SOFT_SEAL_KEY)))
}

/// The host seal vault's key file, in the push directory.
pub const SOFT_SEAL_KEY: &str = "soft-seal.key";
