//! A software vault for hosts: the wrapping key is a file. Tests and the dev harness only;
//! never compiled for Android or iOS.

use super::{SeedVault, VaultError, Wrapped};
use crate::types::KeyProtection;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use std::path::PathBuf;
use zeroize::Zeroizing;

pub const ALG: &str = "soft-chacha20poly1305";
const NONCE: usize = 12;

pub struct SoftVault {
    key_file: PathBuf,
}

impl SoftVault {
    pub fn new(key_file: PathBuf) -> Self {
        SoftVault { key_file }
    }

    fn load(&self) -> Result<Option<Zeroizing<Vec<u8>>>, VaultError> {
        match std::fs::read(&self.key_file) {
            Ok(k) if k.len() == 32 => Ok(Some(Zeroizing::new(k))),
            Ok(_) => Err(VaultError::Unavailable("bad key file".into())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(VaultError::Failed(e.to_string())),
        }
    }
}

fn cipher(key: &[u8]) -> ChaCha20Poly1305 {
    ChaCha20Poly1305::new(Key::from_slice(key))
}

impl SeedVault for SoftVault {
    fn wrap(&self, plain: &[u8], aad: &[u8]) -> Result<Wrapped, VaultError> {
        let key = match self.load()? {
            Some(k) => k,
            None => {
                let mut k = Zeroizing::new(vec![0u8; 32]);
                getrandom::getrandom(&mut k[..]).map_err(|e| VaultError::Failed(e.to_string()))?;
                crate::store::write_atomic(&self.key_file, &k)
                    .map_err(|e| VaultError::Failed(e.to_string()))?;
                k
            }
        };
        let mut nonce = [0u8; NONCE];
        getrandom::getrandom(&mut nonce).map_err(|e| VaultError::Failed(e.to_string()))?;
        let ct = cipher(&key)
            .encrypt(Nonce::from_slice(&nonce), Payload { msg: plain, aad })
            .map_err(|_| VaultError::Failed("encryption failed".into()))?;
        let mut blob = nonce.to_vec();
        blob.extend_from_slice(&ct);
        Ok(Wrapped {
            alg: ALG.into(),
            blob,
            protection: KeyProtection::Software,
        })
    }

    fn unwrap(&self, alg: &str, blob: &[u8], aad: &[u8]) -> Result<Zeroizing<Vec<u8>>, VaultError> {
        if alg != ALG {
            return Err(VaultError::Unavailable(format!("unknown vault {alg}")));
        }
        let key = self
            .load()?
            .ok_or_else(|| VaultError::Unavailable("the wrapping key is gone".into()))?;
        if blob.len() < NONCE {
            return Err(VaultError::Unavailable("short blob".into()));
        }
        let (nonce, ct) = blob.split_at(NONCE);
        cipher(&key)
            .decrypt(Nonce::from_slice(nonce), Payload { msg: ct, aad })
            .map(Zeroizing::new)
            .map_err(|_| VaultError::Unavailable("the blob does not open".into()))
    }

    fn destroy(&self) -> Result<(), VaultError> {
        match std::fs::remove_file(&self.key_file) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(VaultError::Failed(e.to_string())),
        }
    }
}
