package com.ottiri.app.vault

/** Hands the [KeyVault] to the Rust core, which lives in the ottiri-ffi turbo module's library. */
object VaultBridge {
  init {
    System.loadLibrary("ottiri-ffi")
  }

  /** `Java_com_ottiri_app_vault_VaultBridge_install` in crates/ffi/src/vault/android.rs. */
  @JvmStatic
  external fun install(vault: KeyVault)

  /** `Java_com_ottiri_app_vault_VaultBridge_installSeal`: the seal vault. */
  @JvmStatic
  external fun installSeal(vault: KeyVault)
}
