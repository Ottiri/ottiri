//! Files and folders that belong to one user, and what else the standard library has no call for.

use std::ffi::CString;
use std::fs::{DirBuilder, File, Metadata, OpenOptions, Permissions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// For `custom_flags`: a symbolic link at the path is refused. Its number differs by system.
pub const NO_FOLLOW: i32 = libc::O_NOFOLLOW;

/// Give the file `from` the name `to` in one step, also when that is taken.
pub fn replace(from: &Path, to: &Path) -> io::Result<()> {
    std::fs::rename(from, to)
}

/// How a file of ours is opened.
pub trait Open {
    /// A file that this makes is for its user only.
    fn private(&mut self) -> &mut Self;
    /// A program that this makes can be started by its user only.
    fn program(&mut self) -> &mut Self;
    /// Never open what a link points to, and never wait for the other end of a pipe. On some
    /// systems the link itself opens instead: it is no regular file.
    fn no_follow(&mut self) -> &mut Self;
}

impl Open for OpenOptions {
    fn private(&mut self) -> &mut Self {
        self.mode(0o600)
    }

    fn program(&mut self) -> &mut Self {
        self.mode(0o700)
    }

    fn no_follow(&mut self) -> &mut Self {
        self.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
    }
}

/// Who can reach a file or folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Access {
    /// It belongs to the user of this process.
    pub ours: bool,
    /// Nobody else can read or change it.
    pub private: bool,
    /// Nobody else can change it.
    pub guarded: bool,
}

/// The access of what `path` names itself, never of what a link points to.
pub fn access(path: &Path) -> io::Result<Access> {
    std::fs::symlink_metadata(path).map(|it| from_mode(&it))
}

/// The access of an open file or folder.
pub fn access_of(file: &File) -> io::Result<Access> {
    file.metadata().map(|it| from_mode(&it))
}

fn from_mode(meta: &Metadata) -> Access {
    Access {
        // SAFETY: geteuid takes no pointers and has no preconditions.
        ours: meta.uid() == unsafe { libc::geteuid() },
        private: meta.mode() & 0o077 == 0,
        guarded: meta.mode() & 0o022 == 0,
    }
}

/// Make a folder that only this user can enter. `AlreadyExists` when something is there.
pub fn create_private_dir(path: &Path) -> io::Result<()> {
    DirBuilder::new().mode(0o700).create(path)?;
    // Whatever the umask left of it.
    std::fs::set_permissions(path, Permissions::from_mode(0o700))
}

/// Take every right on `path`, a file or folder of ours and no link, from everybody else.
pub fn make_private(path: &Path) -> io::Result<()> {
    let file = OpenOptions::new().read(true).no_follow().open(path)?;
    if !access_of(&file)?.ours {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let mode = if file.metadata()?.is_dir() {
        0o700
    } else {
        0o600
    };
    file.set_permissions(Permissions::from_mode(mode))
}

/// Whether only this user or the system can have put there what `path` leads to.
pub fn trusted(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|it| {
        let access = from_mode(&it);
        (access.ours || it.uid() == 0) && access.guarded
    })
}

/// Make a folder for programs, which others may use too, and what is missing above it.
pub fn create_program_dirs(path: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o755).create(path)
}

/// Let others use a folder of programs that was made for this user only.
pub fn open_program_dir(path: &Path) -> io::Result<()> {
    std::fs::set_permissions(path, Permissions::from_mode(0o755))
}

/// How many bytes this user can still write at `folder`.
pub fn free_space(folder: &Path) -> io::Result<u64> {
    let path = CString::new(folder.as_os_str().as_bytes())?;
    // SAFETY: plain numbers, a text that ends with NUL and a writable place for the answer.
    unsafe {
        let mut disk: libc::statvfs = std::mem::zeroed();
        if libc::statvfs(path.as_ptr(), &mut disk) != 0 {
            return Err(io::Error::last_os_error());
        }
        // The first is 32 bits wide on macOS.
        #[allow(clippy::useless_conversion)]
        Ok(u64::from(disk.f_bavail) * u64::from(disk.f_frsize))
    }
}

/// A file whose lock stands for `folder`. It is never a link.
pub fn folder_lock(folder: &Path) -> io::Result<File> {
    let flags = libc::O_DIRECTORY | libc::O_NOFOLLOW;
    OpenOptions::new()
        .read(true)
        .custom_flags(flags)
        .open(folder)
}

/// Write the names in a folder to the disk.
pub fn sync_dir(path: &Path) -> io::Result<()> {
    File::open(path)?.sync_all()
}

/// The volume and the number of an open file: the same for two names of one file.
pub fn identity(file: &File) -> io::Result<(u64, u64)> {
    file.metadata().map(|it| (it.dev(), it.ino()))
}

/// Numbers that change when another file or folder is put at `path`, or when who can reach it
/// changes. Of a file also when it is written.
pub fn fingerprint(path: &Path) -> io::Result<[u64; 6]> {
    let it = std::fs::symlink_metadata(path)?;
    let changed = match it.is_dir() {
        true => (0, 0),
        false => (it.ctime() as u64, it.ctime_nsec() as u64),
    };
    let (owner, group) = (it.uid().into(), it.gid().into());
    Ok([
        it.ino(),
        changed.0,
        changed.1,
        it.mode().into(),
        owner,
        group,
    ])
}

/// How many names the file at `path` has.
pub fn names(path: &Path) -> io::Result<u64> {
    std::fs::symlink_metadata(path).map(|it| it.nlink())
}

/// Give a file that was made [`Open::private`] the usual mode of a new file.
pub fn make_usual(file: &File) -> io::Result<()> {
    file.set_permissions(Permissions::from_mode(0o644))
}

/// What the file of a program has after its name.
pub const PROGRAM_ENDS: &[&str] = &[""];

/// Whether `path` is a program that can be started.
pub fn is_program(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|it| it.is_file() && it.mode() & 0o111 != 0)
}

/// Read a part of `file`, wherever others read it.
pub fn read_exact_at(file: &File, bytes: &mut [u8], offset: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::read_exact_at(file, bytes, offset)
}

/// `path` without links, `.` and `..`, as this system usually writes it.
pub fn canonical(path: impl AsRef<Path>) -> io::Result<PathBuf> {
    path.as_ref().canonicalize()
}

/// Where an open file really is.
pub fn place(file: &File) -> io::Result<PathBuf> {
    #[cfg(target_os = "linux")]
    return std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()));
    #[cfg(target_os = "macos")]
    {
        let mut path = vec![0u8; libc::PATH_MAX as usize];
        // SAFETY: F_GETPATH writes at most PATH_MAX bytes, with the end mark.
        if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETPATH, path.as_mut_ptr()) } < 0 {
            return Err(io::Error::last_os_error());
        }
        path.truncate(path.iter().position(|b| *b == 0).unwrap_or(0));
        Ok(name_from(path).unwrap_or_default().into())
    }
}

/// Rename `from` to `to` in one step, unless `to` exists (`AlreadyExists`). `Ok(false)`: this
/// file system has no such step, and nothing was changed.
pub fn rename_new(from: &Path, to: &Path) -> io::Result<bool> {
    let text = |path: &Path| {
        CString::new(path.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL"))
    };
    let (from, to) = (text(from)?, text(to)?);
    // SAFETY: two valid texts that end with NUL. The calls only read them.
    #[cfg(target_os = "linux")]
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    // SAFETY: as above.
    #[cfg(target_os = "macos")]
    let result = unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) };
    if result == 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    // The last two are one number on Linux.
    let missing = [libc::EINVAL, libc::ENOSYS, libc::EOPNOTSUPP, libc::ENOTSUP];
    match error.raw_os_error() {
        Some(code) if missing.contains(&code) => Ok(false),
        _ => Err(error),
    }
}

/// The name whose `as_encoded_bytes` are `bytes`, or `None` when no name has them.
pub fn name_from(bytes: Vec<u8>) -> Option<std::ffi::OsString> {
    Some(std::os::unix::ffi::OsStringExt::from_vec(bytes))
}
