package com.ottiri.app.vault

import expo.modules.kotlin.exception.Exceptions
import expo.modules.kotlin.modules.Module
import expo.modules.kotlin.modules.ModuleDefinition
import java.io.File

class OttiriVaultModule : Module() {
  private var installed = false

  private val context
    get() = appContext.reactContext ?: throw Exceptions.ReactContextLost()

  @Synchronized
  private fun install() {
    if (!installed) {
      VaultBridge.install(KeyVault(context.applicationContext))
      VaultBridge.installSeal(KeyVault(context.applicationContext, KeyVault.SEAL_ALIAS))
      installed = true
    }
  }

  override fun definition() = ModuleDefinition {
    Name("OttiriVault")

    OnCreate {
      install()
    }

    // The store's directory: app-private and never in Auto Backup (no_backup/).
    Function("ensureInstalled") {
      install()
      val dir = File(context.noBackupFilesDir, "ottiri")
      dir.mkdirs()
      dir.absolutePath
    }
  }
}
