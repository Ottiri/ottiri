import { requireNativeModule } from 'expo-modules-core';

interface OttiriVaultModule {
  /**
   * Hands the native vault to the Rust core (Android) and returns the app-private directory
   * the Ring store lives in (excluded from backups). Call it before opening the Ring.
   */
  ensureInstalled(): string;
}

export default requireNativeModule<OttiriVaultModule>('OttiriVault');
