import ExpoModulesCore

/// On iOS the vault is the Secure Enclave, used from Rust (crates/ffi/src/vault/ios.rs); this
/// module only says where the store lives.
public class OttiriVaultModule: Module {
  public func definition() -> ModuleDefinition {
    Name("OttiriVault")

    // Application Support/ottiri, excluded from iCloud and device backups.
    Function("ensureInstalled") { () -> String in
      let fm = FileManager.default
      let base = fm.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
      var dir = base.appendingPathComponent("ottiri", isDirectory: true)
      try? fm.createDirectory(at: dir, withIntermediateDirectories: true)
      var values = URLResourceValues()
      values.isExcludedFromBackup = true
      try? dir.setResourceValues(values)
      return dir.path
    }
  }
}
