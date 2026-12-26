use std::{env, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-env-changed=OTTIRI_VT_DIR");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("linux") {
        panic!("ottiri-terminal currently supports Linux only");
    }

    const REV: &str = "58deb5fb92503433c9da25047f9e7932b0ef1a2c";
    let target = env::var("TARGET").unwrap();
    let root = env::var_os("OTTIRI_VT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env::var_os("HOME").expect("set HOME or OTTIRI_VT_DIR"))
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
    let lib = root
        .join("lib")
        .canonicalize()
        .expect("missing libghostty-vt lib directory; set OTTIRI_VT_DIR");

    println!("cargo:rerun-if-changed=src/vt.c");
    println!("cargo:rerun-if-changed={}", include.display());
    cc::Build::new()
        .define("GHOSTTY_STATIC", None)
        .file("src/vt.c")
        .include(include)
        .compile("ottiri_vt");

    println!("cargo:rustc-link-search=native={}", lib.display());
    println!(
        "cargo:rerun-if-changed={}",
        lib.join("libghostty-vt.a").display()
    );
    println!("cargo:rustc-link-lib=static=ghostty-vt");
}
