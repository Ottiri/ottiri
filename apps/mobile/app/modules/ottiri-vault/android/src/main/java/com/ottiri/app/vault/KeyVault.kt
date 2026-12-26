package com.ottiri.app.vault

import android.content.Context
import android.content.pm.PackageManager
import android.os.Build
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyInfo
import android.security.keystore.KeyPermanentlyInvalidatedException
import android.security.keystore.KeyProperties
import android.security.keystore.StrongBoxUnavailableException
import java.security.KeyStore
import java.security.UnrecoverableKeyException
import javax.crypto.AEADBadTagException
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.SecretKeyFactory
import javax.crypto.spec.GCMParameterSpec

/**
 * The hardware key that wraps the phone's private seeds: AES-256-GCM in the Android Keystore,
 * StrongBox when the phone has one (API 28+), else the TEE. Not exportable. Only the Rust
 * core calls it, over JNI (crates/ffi/src/vault/android.rs); JavaScript never sees what goes
 * in or out.
 *
 * Every method returns one array: a status byte ([OK], [UNAVAILABLE], [FAILED]) and then the
 * payload or a UTF-8 message. Nothing throws across JNI.
 *
 * Two instances, two keys: [ALIAS] wraps the device's seeds; [SEAL_ALIAS] wraps the seal
 * secrets that open pushes (the push service uses only that one). Neither is bound to user
 * authentication: pushes open while the phone is locked.
 */
class KeyVault(private val context: Context, private val alias: String = ALIAS) {
  companion object {
    const val ALIAS = "ottiri.vault.v1"
    const val SEAL_ALIAS = "ottiri.seal.v1"
    private const val OK: Byte = 0
    private const val UNAVAILABLE: Byte = 1
    private const val FAILED: Byte = 2
    private const val IV = 12
    private const val TAG_BITS = 128

    // Protection levels, as the Rust side reads them.
    private const val STRONGBOX: Byte = 1
    private const val TEE: Byte = 2
    private const val SOFTWARE: Byte = 3
  }

  private fun keyStore(): KeyStore = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }

  private fun existing(): SecretKey? = keyStore().getKey(alias, null) as SecretKey?

  private fun err(status: Byte, message: String?): ByteArray =
    byteArrayOf(status) + (message ?: "keystore error").toByteArray(Charsets.UTF_8)

  /** `[OK, level] ‖ iv ‖ ciphertext`. Creates the key when there is none. */
  @Synchronized
  fun wrap(plain: ByteArray, aad: ByteArray): ByteArray {
    return try {
      val key = existing() ?: create()
      val c = Cipher.getInstance("AES/GCM/NoPadding")
      c.init(Cipher.ENCRYPT_MODE, key)
      c.updateAAD(aad)
      val ct = c.doFinal(plain)
      byteArrayOf(OK, level(key)) + c.iv + ct
    } catch (e: Exception) {
      err(FAILED, e.toString())
    } finally {
      plain.fill(0)
    }
  }

  /** `[OK] ‖ plaintext`. Never creates a key: a missing key or a blob that does not open is
   * [UNAVAILABLE] (the keys are lost; the user resets the phone and pairs again). */
  @Synchronized
  fun unwrap(blob: ByteArray, aad: ByteArray): ByteArray {
    return try {
      val key = existing() ?: return err(UNAVAILABLE, "the wrapping key is gone")
      if (blob.size < IV + TAG_BITS / 8) return err(UNAVAILABLE, "short blob")
      val c = Cipher.getInstance("AES/GCM/NoPadding")
      c.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(TAG_BITS, blob, 0, IV))
      c.updateAAD(aad)
      val plain = c.doFinal(blob, IV, blob.size - IV)
      val out = byteArrayOf(OK) + plain
      plain.fill(0)
      out
    } catch (e: AEADBadTagException) {
      err(UNAVAILABLE, "the blob does not open")
    } catch (e: KeyPermanentlyInvalidatedException) {
      err(UNAVAILABLE, "the wrapping key was invalidated")
    } catch (e: UnrecoverableKeyException) {
      err(UNAVAILABLE, "the wrapping key cannot be used")
    } catch (e: Exception) {
      err(FAILED, e.toString())
    }
  }

  @Synchronized
  fun destroy(): ByteArray {
    return try {
      keyStore().deleteEntry(alias)
      byteArrayOf(OK)
    } catch (e: Exception) {
      err(FAILED, e.toString())
    }
  }

  private fun create(): SecretKey {
    val strongBox = Build.VERSION.SDK_INT >= 28 &&
      context.packageManager.hasSystemFeature(PackageManager.FEATURE_STRONGBOX_KEYSTORE)
    if (strongBox) {
      try {
        return generate(true)
      } catch (e: StrongBoxUnavailableException) {
        // Fall back to the TEE.
      }
    }
    return generate(false)
  }

  private fun generate(strongBox: Boolean): SecretKey {
    val spec = KeyGenParameterSpec.Builder(
      alias,
      KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT,
    )
      .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
      .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
      .setKeySize(256)
      .setRandomizedEncryptionRequired(true)
    if (strongBox && Build.VERSION.SDK_INT >= 28) {
      spec.setIsStrongBoxBacked(true)
    }
    val g = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore")
    g.init(spec.build())
    return g.generateKey()
  }

  /** Where the key really is, as the Keystore reports it; software unless it says otherwise. */
  private fun level(key: SecretKey): Byte {
    return try {
      val info = SecretKeyFactory.getInstance(key.algorithm, "AndroidKeyStore")
        .getKeySpec(key, KeyInfo::class.java) as KeyInfo
      if (Build.VERSION.SDK_INT >= 31) {
        when (info.securityLevel) {
          KeyProperties.SECURITY_LEVEL_STRONGBOX -> STRONGBOX
          KeyProperties.SECURITY_LEVEL_TRUSTED_ENVIRONMENT -> TEE
          else -> SOFTWARE
        }
      } else {
        @Suppress("DEPRECATION")
        if (info.isInsideSecureHardware) TEE else SOFTWARE
      }
    } catch (e: Exception) {
      SOFTWARE
    }
  }
}
