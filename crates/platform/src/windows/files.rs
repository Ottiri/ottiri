//! Files and folders that belong to one user, and what else the standard library has no call for.
//!
//! What mode 0700 and 0600 are elsewhere is here an access list that lets in only the user, and
//! that a folder gives to everything made inside it. The system and administrators do not count
//! as others: they reach every file anyway, as root does.

use super::pipe::{current_user_sid, last_error, os_error, token_owner_sid, wide};
use super::pipe::{SecDesc, Sid};
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{LocalFree, HANDLE};
use windows_sys::Win32::Security::Authorization::{
    GetSecurityInfo, SetSecurityInfo, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    GetAce, GetSecurityDescriptorDacl, IsWellKnownSid, WinBuiltinAdministratorsSid,
    WinCreatorOwnerRightsSid, WinCreatorOwnerSid, WinLocalSystemSid, ACCESS_ALLOWED_ACE,
    ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
    PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateDirectoryW, GetDiskFreeSpaceExW, GetFileInformationByHandle, GetFinalPathNameByHandleW,
    MoveFileExW, BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, READ_CONTROL, WRITE_DAC,
};

/// Rename `from` to `to` in one step, unless `to` exists (`AlreadyExists`). `Ok(false)`: this
/// file system has no such step, and nothing was changed.
pub fn rename_new(from: &Path, to: &Path) -> io::Result<bool> {
    let (from, to) = (wide(from.as_os_str()), wide(to.as_os_str()));
    // SAFETY: two texts that end with NUL. Without flags nothing is replaced or copied.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(true)
}

/// Give the file `from` the name `to` in one step, also when that is taken. Windows refuses it while
/// another program has the file at `to` open, such as a virus scanner: that takes a moment.
pub fn replace(from: &Path, to: &Path) -> io::Result<()> {
    let until = Instant::now() + Duration::from_secs(2);
    loop {
        match std::fs::rename(from, to) {
            Err(error)
                if matches!(
                    error.raw_os_error(),
                    Some(ACCESS_DENIED | SHARING_VIOLATION)
                ) && Instant::now() < until =>
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            result => return result,
        }
    }
}

const ACCESS_DENIED: i32 = 5;
const SHARING_VIOLATION: i32 = 32;

/// How a file of ours is opened.
pub trait Open {
    /// A file that this makes is for its user only. Here it takes that from its folder, which
    /// must be private.
    fn private(&mut self) -> &mut Self;
    /// A program that this makes can be started by its user only.
    fn program(&mut self) -> &mut Self;
    /// Never open what a link points to. The link itself opens, and is no regular file.
    fn no_follow(&mut self) -> &mut Self;
}

impl Open for OpenOptions {
    fn private(&mut self) -> &mut Self {
        self
    }

    fn program(&mut self) -> &mut Self {
        self
    }

    fn no_follow(&mut self) -> &mut Self {
        self.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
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
    access_of(&entry(path, FILE_READ_ATTRIBUTES | READ_CONTROL)?)
}

fn entry(path: &Path, access: u32) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(access)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
}

/// Make a folder that only this user can enter. `AlreadyExists` when something is there.
pub fn create_private_dir(path: &Path) -> io::Result<()> {
    let sd = SecDesc::from_sddl(&dir_sddl(&me()?.text))?;
    let attributes = sd.attributes();
    let path = wide(path.as_os_str());
    // SAFETY: a text that ends with NUL, and a descriptor that lives through the call.
    if unsafe { CreateDirectoryW(path.as_ptr(), &attributes) } == 0 {
        return Err(last_error());
    }
    Ok(())
}

/// Take every right on `path`, a file or folder of ours and no link, from everybody else.
pub fn make_private(path: &Path) -> io::Result<()> {
    let file = entry(path, FILE_READ_ATTRIBUTES | READ_CONTROL | WRITE_DAC)?;
    let meta = file.metadata()?;
    let me = me()?;
    if meta.file_type().is_symlink() || !access_of(&file)?.ours {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let sddl = match meta.is_dir() {
        true => dir_sddl(&me.text),
        false => file_sddl(&me.text),
    };
    set_dacl(&file, &sddl)
}

/// Whether only this user or the system can have put there what `path` leads to.
pub fn trusted(path: &Path) -> bool {
    let real = path.canonicalize();
    let access = real.and_then(|real| reach(&entry(&real, FILE_READ_ATTRIBUTES | READ_CONTROL)?));
    access.is_ok_and(|(access, system)| (access.ours || system) && access.guarded)
}

/// Make a folder for programs, which others may use too, and what is missing above it.
pub fn create_program_dirs(path: &Path) -> io::Result<()> {
    std::fs::create_dir_all(path)
}

/// Let others use a folder of programs that was made for this user only. An installation belongs
/// to one user here, so it stays theirs.
pub fn open_program_dir(_: &Path) -> io::Result<()> {
    Ok(())
}

/// How many bytes this user can still write at `folder`.
pub fn free_space(folder: &Path) -> io::Result<u64> {
    let (path, nothing) = (wide(folder.as_os_str()), std::ptr::null_mut());
    let mut free = 0;
    // SAFETY: a text that ends with NUL and a writable place for the answer.
    match unsafe { GetDiskFreeSpaceExW(path.as_ptr(), &mut free, nothing, nothing) } {
        0 => Err(last_error()),
        _ => Ok(free),
    }
}

/// A file whose lock stands for `folder`. A folder cannot be locked here, so it lies beside it.
pub fn folder_lock(folder: &Path) -> io::Result<File> {
    let mut name = folder.as_os_str().to_owned();
    name.push(".lock");
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    options.no_follow().open(name)
}

/// Write the names in a folder to the disk. The system does so by itself here.
pub fn sync_dir(_: &Path) -> io::Result<()> {
    Ok(())
}

/// The volume and the number of an open file: the same for two names of one file.
pub fn identity(file: &File) -> io::Result<(u64, u64)> {
    let info = information(file)?;
    let number = u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow);
    Ok((u64::from(info.dwVolumeSerialNumber), number))
}

fn information(file: &File) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
    // SAFETY: plain numbers, and a valid handle.
    unsafe {
        let mut info = std::mem::zeroed();
        match GetFileInformationByHandle(file.as_raw_handle() as HANDLE, &mut info) {
            0 => Err(last_error()),
            _ => Ok(info),
        }
    }
}

/// Numbers that change when another file or folder is put at `path`, or when who can reach it
/// changes. Of a file also when it is written.
pub fn fingerprint(path: &Path) -> io::Result<[u64; 6]> {
    use std::os::windows::fs::MetadataExt;
    let file = entry(path, FILE_READ_ATTRIBUTES | READ_CONTROL)?;
    let (meta, access) = (file.metadata()?, access_of(&file)?);
    let written = if meta.is_dir() {
        0
    } else {
        meta.last_write_time()
    };
    let flags = [access.ours, access.private, access.guarded].map(u64::from);
    let number = identity(&file)?.1;
    Ok([
        number,
        written,
        flags[0],
        flags[1],
        flags[2],
        meta.creation_time(),
    ])
}

/// How many names the file at `path` has.
pub fn names(path: &Path) -> io::Result<u64> {
    information(&entry(path, FILE_READ_ATTRIBUTES)?).map(|it| it.nNumberOfLinks.into())
}

/// Give a file that was made [`Open::private`] the usual mode of a new file. It has it: that of
/// its folder.
pub fn make_usual(_: &File) -> io::Result<()> {
    Ok(())
}

/// What the file of a program has after its name, in the order in which Windows looks.
pub const PROGRAM_ENDS: &[&str] = &[".com", ".exe", ".bat", ".cmd"];

/// Whether `path` is a program that can be started.
pub fn is_program(path: &Path) -> bool {
    let end = path.extension().and_then(|it| it.to_str());
    let starts = |end: &str| {
        let mut ends = PROGRAM_ENDS.iter();
        ends.any(|it| it[1..].eq_ignore_ascii_case(end))
    };
    end.is_some_and(starts) && path.is_file()
}

/// Read a part of `file`, wherever others read it.
pub fn read_exact_at(file: &File, mut bytes: &mut [u8], mut offset: u64) -> io::Result<()> {
    while !bytes.is_empty() {
        match std::os::windows::fs::FileExt::seek_read(file, bytes, offset)? {
            0 => return Err(io::ErrorKind::UnexpectedEof.into()),
            read => {
                bytes = &mut bytes[read..];
                offset += read as u64;
            }
        }
    }
    Ok(())
}

/// `path` without links, `.` and `..`, as this system usually writes it.
pub fn canonical(path: impl AsRef<Path>) -> io::Result<PathBuf> {
    path.as_ref().canonicalize().map(usual)
}

/// Where an open file really is.
pub fn place(file: &File) -> io::Result<PathBuf> {
    let mut path = vec![0u16; 32_768];
    // SAFETY: a valid handle, and a buffer that is writable for the size given.
    let size = unsafe {
        let handle = file.as_raw_handle() as HANDLE;
        GetFinalPathNameByHandleW(handle, path.as_mut_ptr(), path.len() as u32, 0)
    } as usize;
    if size == 0 || size > path.len() {
        return Err(last_error());
    }
    Ok(usual(OsString::from_wide(&path[..size]).into()))
}

/// The short form of a path that starts with the mark of long ones, which many programs do not
/// know. A path that only the long form can name keeps it.
fn usual(path: PathBuf) -> PathBuf {
    let Some(text) = path.to_str().filter(|it| it.len() < 240) else {
        return path;
    };
    if let Some(share) = text.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{share}").into();
    }
    match text.strip_prefix(r"\\?\") {
        Some(short) if short.as_bytes().get(1) == Some(&b':') => short.into(),
        _ => path,
    }
}

/// Owned by `sid`, with full access for it alone, also for everything made inside.
fn dir_sddl(sid: &str) -> String {
    format!("O:{sid}D:P(A;OICI;FA;;;{sid})")
}

fn file_sddl(sid: &str) -> String {
    format!("O:{sid}D:P(A;;FA;;;{sid})")
}

struct Me {
    sid: Sid,
    text: String,
    /// Administrators, when this token is an elevated administrator's (its default
    /// owner): what it created without an explicit owner belongs to it.
    elevated: Option<Sid>,
}

fn me() -> io::Result<Me> {
    let sid = current_user_sid()?;
    let text = sid.to_string_sid()?;
    let elevated = token_owner_sid().ok().filter(|owner| {
        !sid.equals(owner.as_psid())
            && unsafe { IsWellKnownSid(owner.as_psid(), WinBuiltinAdministratorsSid) != 0 }
    });
    Ok(Me {
        sid,
        text,
        elevated,
    })
}

/// The access of an open file or folder.
pub fn access_of(file: &File) -> io::Result<Access> {
    reach(file).map(|it| it.0)
}

/// Its access, and whether it belongs to the system or to administrators.
fn reach(file: &File) -> io::Result<(Access, bool)> {
    let me = me()?;
    let mut owner: PSID = std::ptr::null_mut();
    let mut list: *mut ACL = std::ptr::null_mut();
    let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: a valid handle and places for the answers. Both answers lie in `sd`, which is
    // freed after their last use.
    unsafe {
        let result = GetSecurityInfo(
            file.as_raw_handle() as HANDLE,
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            std::ptr::null_mut(),
            &mut list,
            std::ptr::null_mut(),
            &mut sd,
        );
        if result != 0 {
            return Err(os_error(result));
        }
        let mine =
            |sid: PSID| me.sid.equals(sid) || me.elevated.as_ref().is_some_and(|it| it.equals(sid));
        let access = Access {
            ours: !owner.is_null() && mine(owner),
            private: only_for(list, &me.sid, u32::MAX),
            guarded: only_for(list, &me.sid, CHANGES),
        };
        let system = [WinLocalSystemSid, WinBuiltinAdministratorsSid];
        let system = !owner.is_null() && system.iter().any(|it| IsWellKnownSid(owner, *it) != 0);
        LocalFree(sd as _);
        Ok((access, system))
    }
}

/// The rights with which someone can change a file or folder, or who can reach it: to write, add,
/// delete and take over.
const CHANGES: u32 = 0x500D_0156;

/// Whether `list` gives none of `rights` to anybody but `sid`, the system and administrators. No
/// list at all gives all to everybody.
///
/// # Safety
/// `list` is null or a valid list.
unsafe fn only_for(list: *const ACL, sid: &Sid, rights: u32) -> bool {
    const ALLOWED: u8 = 0;
    const DENIED: u8 = 1;
    if list.is_null() {
        return false;
    }
    (0..u32::from((*list).AceCount)).all(|index| {
        let mut entry = std::ptr::null_mut();
        if GetAce(list, index, &mut entry) == 0 {
            return false;
        }
        match (*entry.cast::<ACE_HEADER>()).AceType {
            DENIED => true,
            ALLOWED => {
                let entry = entry.cast::<ACCESS_ALLOWED_ACE>();
                if (*entry).Mask & rights == 0 {
                    return true;
                }
                let start = std::ptr::addr_of!((*entry).SidStart);
                let who = start as PSID;
                sid.equals(who)
                    || [
                        WinLocalSystemSid,
                        WinBuiltinAdministratorsSid,
                        WinCreatorOwnerSid,
                        // Whoever owns it, and `ours` says who that is.
                        WinCreatorOwnerRightsSid,
                    ]
                    .iter()
                    .any(|known| IsWellKnownSid(who, *known) != 0)
            }
            _ => false,
        }
    })
}

/// Replace the DACL of `file` with the protected one of `sddl`.
fn set_dacl(file: &File, sddl: &str) -> io::Result<()> {
    let sd = SecDesc::from_sddl(sddl)?;
    let (mut present, mut defaulted) = (0, 0);
    let mut dacl: *mut ACL = std::ptr::null_mut();
    if unsafe { GetSecurityDescriptorDacl(sd.0, &mut present, &mut dacl, &mut defaulted) } == 0 {
        return Err(last_error());
    }
    let r = unsafe {
        SetSecurityInfo(
            file.as_raw_handle() as HANDLE,
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            dacl,
            std::ptr::null(),
        )
    };
    if r != 0 {
        return Err(os_error(r));
    }
    Ok(())
}

/// The name whose `as_encoded_bytes` are `bytes`, or `None` when no name has them. A name with
/// half a character, which Windows allows, is not found again.
pub fn name_from(bytes: Vec<u8>) -> Option<std::ffi::OsString> {
    String::from_utf8(bytes).ok().map(Into::into)
}
