//! Throwaway keys for tests and end-to-end runs (feature `test-sign`); never the release key.
//!
//! - `sign keygen <dir>`: writes `<dir>/update.key` (the secret, this example's own format,
//!   mode 600) and `<dir>/update.key.pub` (base64 of the minisign public key text, the value
//!   for `OTTIRI_UPDATE_PUBKEY`; no trailing newline).
//! - `sign <secret-key-file> <file>`: writes `<file>.sig`.
use ottiri_release::test_sign::{keygen, SecretKey};
use std::process::ExitCode;

fn write_private(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    // On Windows the folder decides who may read it. The keys are for tests alone.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)?.write_all(text.as_bytes())
}

fn run(args: &[String]) -> Result<(), String> {
    match args {
        [cmd, dir] if cmd == "keygen" => {
            let dir = std::path::Path::new(dir);
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
            let k = keygen();
            write_private(&dir.join("update.key"), &k.to_file_text()).map_err(|e| e.to_string())?;
            std::fs::write(dir.join("update.key.pub"), k.public_b64())
                .map_err(|e| e.to_string())?;
            println!("{}", dir.join("update.key.pub").display());
            Ok(())
        }
        [key, file] => {
            let k = SecretKey::from_file_text(
                &std::fs::read_to_string(key).map_err(|e| format!("{key}: {e}"))?,
            )?;
            let data = std::fs::read(file).map_err(|e| format!("{file}: {e}"))?;
            let name = std::path::Path::new(file)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            let out = format!("{file}.sig");
            std::fs::write(&out, k.sign(&data, &name)).map_err(|e| format!("{out}: {e}"))?;
            println!("{out}");
            Ok(())
        }
        _ => Err("usage: sign keygen <dir> | sign <secret-key-file> <file>".into()),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::from(1)
        }
    }
}
