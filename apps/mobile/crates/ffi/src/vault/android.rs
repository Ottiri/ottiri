//! The Android vault: an AES-256-GCM key in the Android Keystore (StrongBox when the phone
//! has one, else the TEE), used by `com.ottiri.app.vault.KeyVault` (Kotlin, in
//! `app/modules/ottiri-vault`). Kotlin installs its `KeyVault` here once, through
//! `VaultBridge.install`, before JavaScript opens the Ring; Rust then calls it over JNI.
//!
//! The seal vault is a second `KeyVault` with its own alias (`ottiri.seal.v1`),
//! installed with `VaultBridge.installSeal`: by the app's module, and by the push service
//! before it opens a push (a cold start runs no JavaScript and no Expo module).
//!
//! Every `KeyVault` method returns one `byte[]`: a status byte (0 ok, 1 unavailable, 2
//! failed), then the payload (or a UTF-8 message). Kotlin never throws across JNI, so Rust
//! never has to look up an app class from a native thread.

use super::{SeedVault, VaultError, Wrapped};
use crate::types::KeyProtection;
use jni::objects::{GlobalRef, JByteArray, JClass, JObject, JValue};
use jni::{JNIEnv, JavaVM};
use std::sync::Mutex;
use zeroize::Zeroizing;

pub const ALG: &str = "android-keystore-aes256gcm-v1";

type Slot = Mutex<Option<(JavaVM, GlobalRef)>>;

/// The seed vault (`ottiri.vault.v1`).
static VAULT: Slot = Mutex::new(None);
/// The seal vault (`ottiri.seal.v1`).
static SEAL_VAULT: Slot = Mutex::new(None);

fn install(slot: &Slot, env: JNIEnv, vault: JObject) {
    let (Ok(vm), Ok(global)) = (env.get_java_vm(), env.new_global_ref(vault)) else {
        return;
    };
    *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some((vm, global));
}

/// `VaultBridge.install(vault: KeyVault)`.
#[no_mangle]
pub extern "system" fn Java_com_ottiri_app_vault_VaultBridge_install(
    env: JNIEnv,
    _class: JClass,
    vault: JObject,
) {
    install(&VAULT, env, vault);
}

/// `VaultBridge.installSeal(vault: KeyVault)`: the seal vault.
#[no_mangle]
pub extern "system" fn Java_com_ottiri_app_vault_VaultBridge_installSeal(
    env: JNIEnv,
    _class: JClass,
    vault: JObject,
) {
    install(&SEAL_VAULT, env, vault);
}

pub struct AndroidVault {
    slot: &'static Slot,
}

impl AndroidVault {
    /// The seed vault.
    pub fn seeds() -> AndroidVault {
        AndroidVault { slot: &VAULT }
    }

    /// The seal vault.
    pub fn seal() -> AndroidVault {
        AndroidVault { slot: &SEAL_VAULT }
    }
}

fn failed(e: impl std::fmt::Display) -> VaultError {
    VaultError::Failed(e.to_string())
}

/// Calls `method` with byte-array arguments; the arrays handed to Java are zeroed again
/// afterwards, and so is the array Java returned once it is copied.
fn call(
    slot: &Slot,
    method: &str,
    sig: &str,
    args: &[&[u8]],
) -> Result<Zeroizing<Vec<u8>>, VaultError> {
    let guard = slot.lock().unwrap_or_else(|e| e.into_inner());
    let Some((vm, vault)) = guard.as_ref() else {
        return Err(VaultError::Failed(
            "the keystore vault is not installed".into(),
        ));
    };
    let mut env = vm.attach_current_thread().map_err(failed)?;
    let mut arrays: Vec<JByteArray> = Vec::with_capacity(args.len());
    for a in args {
        arrays.push(env.byte_array_from_slice(a).map_err(failed)?);
    }
    let values: Vec<JValue> = arrays.iter().map(|a| JValue::Object(a)).collect();
    let r = env.call_method(vault.as_obj(), method, sig, &values);
    for (a, src) in arrays.iter().zip(args) {
        let _ = env.set_byte_array_region(a, 0, &vec![0i8; src.len()]);
    }
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
        return Err(VaultError::Failed(format!("KeyVault.{method} threw")));
    }
    let obj = r.and_then(|v| v.l()).map_err(failed)?;
    let out = JByteArray::from(obj);
    let bytes = Zeroizing::new(env.convert_byte_array(&out).map_err(failed)?);
    let _ = env.set_byte_array_region(&out, 0, &vec![0i8; bytes.len()]);
    match bytes.split_first() {
        Some((0, rest)) => Ok(Zeroizing::new(rest.to_vec())),
        Some((1, m)) => Err(VaultError::Unavailable(String::from_utf8_lossy(m).into())),
        Some((_, m)) => Err(VaultError::Failed(String::from_utf8_lossy(m).into())),
        None => Err(VaultError::Failed("empty answer".into())),
    }
}

impl SeedVault for AndroidVault {
    fn wrap(&self, plain: &[u8], aad: &[u8]) -> Result<Wrapped, VaultError> {
        let out = call(self.slot, "wrap", "([B[B)[B", &[plain, aad])?;
        let (level, blob) = out
            .split_first()
            .ok_or_else(|| VaultError::Failed("empty blob".into()))?;
        let protection = match level {
            1 => KeyProtection::StrongBox,
            2 => KeyProtection::Tee,
            _ => KeyProtection::Software,
        };
        Ok(Wrapped {
            alg: ALG.into(),
            blob: blob.to_vec(),
            protection,
        })
    }

    fn unwrap(&self, alg: &str, blob: &[u8], aad: &[u8]) -> Result<Zeroizing<Vec<u8>>, VaultError> {
        if alg != ALG {
            return Err(VaultError::Unavailable(format!("unknown vault {alg}")));
        }
        call(self.slot, "unwrap", "([B[B)[B", &[blob, aad])
    }

    fn destroy(&self) -> Result<(), VaultError> {
        call(self.slot, "destroy", "()[B", &[]).map(|_| ())
    }
}
