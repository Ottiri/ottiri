use std::{env, fs, path::PathBuf};

const GHOSTTY_REV: &str = "58deb5fb92503433c9da25047f9e7932b0ef1a2c";

fn main() {
    ottiri_buildinfo::emit();
    if env::var_os("CARGO_FEATURE_GHOSTTY_VT").is_none() {
        return;
    }
    let target = env::var("TARGET").unwrap();
    println!("cargo:rerun-if-env-changed=OTTIRI_GHOSTTY_PREFIX");
    let prefix = env::var_os("OTTIRI_GHOSTTY_PREFIX")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            env::home_dir()
                .expect("no home; set OTTIRI_GHOSTTY_PREFIX")
                .join(".cache/ottiri/libghostty-vt")
                .join(GHOSTTY_REV)
                .join(&target)
        });
    let receipt = fs::read_to_string(prefix.join("ottiri-target")).unwrap_or_default();
    assert_eq!(receipt.trim(), format!("{GHOSTTY_REV} {target}"),
        "Missing or wrong libghostty-vt in {}. Run tools/terminal-state/prepare.sh {target} from the checkout root.", prefix.display());
    println!("cargo:rerun-if-changed={}", prefix.display());
    println!("cargo:rerun-if-changed=src/server/terminal_state.c");
    cc::Build::new()
        .define("GHOSTTY_STATIC", None)
        .include(prefix.join("include"))
        .file("src/server/terminal_state.c")
        .compile("ottiri_terminal_state");
    // On Windows the usual name is the import library of the DLL.
    let (library, file) = match env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("windows") => ("ghostty-vt-static", "ghostty-vt-static.lib"),
        _ => ("ghostty-vt", "libghostty-vt.a"),
    };
    // Apple's linker takes a dynamic library in the same folder first.
    let alone = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    fs::copy(prefix.join("lib").join(file), alone.join(file)).expect("copy libghostty-vt");
    println!("cargo:rustc-link-search=native={}", alone.display());
    println!("cargo:rustc-link-lib=static={library}");
}
