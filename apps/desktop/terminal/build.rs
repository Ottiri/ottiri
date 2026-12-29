use std::{env, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-env-changed=OTTIRI_VT_DIR");
    let system = env::var("CARGO_CFG_TARGET_OS").unwrap();
    if !["linux", "macos", "windows"].contains(&system.as_str()) {
        panic!("ottiri-terminal does not support {system} yet");
    }

    const REV: &str = "58deb5fb92503433c9da25047f9e7932b0ef1a2c";
    let target = env::var("TARGET").unwrap();
    let root = env::var_os("OTTIRI_VT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            env::home_dir()
                .expect("no home; set OTTIRI_VT_DIR")
                .join(".cache/ottiri/libghostty-vt")
                .join(REV)
                .join(&target)
        });
    let receipt = root.join("ottiri-target");
    println!("cargo:rerun-if-changed={}", receipt.display());
    assert_eq!(
        std::fs::read_to_string(receipt).unwrap_or_default().trim(),
        format!("{REV} {target}"),
        "Prepare the matching libghostty-vt archive and headers for {target}"
    );
    let include = root.join("include");
    let lib = root.join("lib");
    // On Windows the usual name is the import library of the DLL.
    let (library, file) = match system.as_str() {
        "windows" => ("ghostty-vt-static", "ghostty-vt-static.lib"),
        _ => ("ghostty-vt", "libghostty-vt.a"),
    };

    println!("cargo:rerun-if-changed=src/vt.c");
    println!("cargo:rerun-if-changed={}", include.display());
    cc::Build::new()
        .define("GHOSTTY_STATIC", None)
        .file("src/vt.c")
        .include(include)
        .compile("ottiri_vt");

    // Apple's linker takes a dynamic library in the same folder first.
    let alone = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    std::fs::copy(lib.join(file), alone.join(file)).expect("copy libghostty-vt");
    println!("cargo:rustc-link-search=native={}", alone.display());
    println!("cargo:rerun-if-changed={}", lib.join(file).display());
    println!("cargo:rustc-link-lib=static={library}");
}
