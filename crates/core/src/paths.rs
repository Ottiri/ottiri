use ottiri_platform::files;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const SEPARATORS: &[char] = if cfg!(windows) { &['/', '\\'] } else { &['/'] };

/// `folder` without separators at its end. A root keeps one.
pub fn without_end(folder: &str) -> &str {
    let short = folder.trim_end_matches(SEPARATORS);
    let is_root = short.is_empty() || (cfg!(windows) && short.ends_with(':'));
    let end = short.len() + usize::from(is_root && short.len() < folder.len());
    &folder[..end]
}

/// Whether `a` and `b` name one directory: a trailing `/` makes no difference. On Windows the
/// kind of its slashes and the case of its letters make none either.
pub fn paths_equal(a: &str, b: &str) -> bool {
    let (a, b) = (without_end(a), without_end(b));
    a == b
        || (cfg!(windows)
            && a.replace('/', "\\")
                .eq_ignore_ascii_case(&b.replace('/', "\\")))
}

// Walk up from the project path to find the git repository root. Returns None if we never
// encounter a .git entry — in which case Claude uses the project dir itself for memory storage.
pub fn find_git_root(start: &std::path::Path) -> Option<PathBuf> {
    let mut cur: Option<&std::path::Path> = Some(start);
    while let Some(d) = cur {
        if d.join(".git").exists() {
            return Some(d.to_path_buf());
        }
        cur = d.parent();
    }
    None
}

/// Whether `path`, below `root`, resolves inside `root`: the path itself or, where it does
/// not exist, its nearest existing ancestor. Only "not found" counts as absent; any other
/// error, a dangling symlink included, refuses.
pub fn stays_inside(root: &Path, path: &Path) -> bool {
    let absent = |p: &Path| {
        p.symlink_metadata()
            .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
    };
    let real_root = match ottiri_platform::files::canonical(root) {
        Ok(r) => r,
        // No storage at all: nothing below it to read.
        Err(_) => return absent(root),
    };
    let mut p = path;
    while absent(p) {
        match p.parent() {
            Some(up) if up.starts_with(root) => p = up,
            _ => return false,
        }
    }
    ottiri_platform::files::canonical(p).is_ok_and(|r| r.starts_with(&real_root))
}

/// `o` creating files readable by us only (0600).
pub fn private_file(o: &mut fs::OpenOptions) -> &mut fs::OpenOptions {
    files::Open::private(o)
}

/// Create `dir` and every missing ancestor with mode 0700 whatever the umask;
/// existing directories are left as they are.
pub fn create_private_dirs(dir: &Path) -> io::Result<()> {
    let missing: Vec<&Path> = dir.ancestors().take_while(|d| !d.exists()).collect();
    for d in missing.into_iter().rev() {
        match files::create_private_dir(d) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Create `dir` (and parents) as 0700. An existing dir must be owned by us; a mode broader
/// than 0700 is tightened.
pub fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    create_private_dirs(dir)?;
    let meta = fs::symlink_metadata(dir)?;
    if !meta.is_dir() {
        return Err(io::Error::other(format!(
            "{} is not a directory",
            dir.display()
        )));
    }
    let access = files::access(dir)?;
    if !access.ours {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} belongs to another user", dir.display()),
        ));
    }
    if !access.private {
        files::make_private(dir)?;
    }
    Ok(())
}
