//! The icon and the version that Windows shows for the program.

#[cfg(windows)]
fn main() {
    use std::{env, fs, path::Path};
    let icon = Path::new(&env::var("CARGO_MANIFEST_DIR").unwrap()).join("../windows/ottiri.ico");
    let version = env::var("CARGO_PKG_VERSION").unwrap();
    let numbers = version.replace('.', ",");
    let icon_path = icon.to_str().unwrap().replace('\\', "/");
    let about = format!(
        r#"1 ICON "{icon_path}"
1 VERSIONINFO
FILEVERSION {numbers},0
PRODUCTVERSION {numbers},0
BEGIN
  BLOCK "StringFileInfo" BEGIN BLOCK "040904b0" BEGIN
    VALUE "CompanyName", "Ottiri"
    VALUE "FileDescription", "Ottiri"
    VALUE "FileVersion", "{version}"
    VALUE "OriginalFilename", "ottiri.exe"
    VALUE "ProductName", "Ottiri"
    VALUE "ProductVersion", "{version}"
  END END
  BLOCK "VarFileInfo" BEGIN VALUE "Translation", 0x409, 1200 END
END
"#
    );
    let file = Path::new(&env::var("OUT_DIR").unwrap()).join("ottiri.rc");
    fs::write(&file, about).unwrap();
    let made = embed_resource::compile_for(file, ["ottiri"], embed_resource::NONE);
    made.manifest_optional().unwrap();
    println!("cargo:rerun-if-changed={}", icon.display());
    println!("cargo:rerun-if-changed=build.rs");
}

#[cfg(not(windows))]
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
}
