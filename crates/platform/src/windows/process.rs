//! Facts about running processes.

use super::job::Job;
use super::pipe::{owned, raw, wide};
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::AsRawHandle;
use std::os::windows::io::OwnedHandle;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use windows_sys::Win32::Foundation::{
    ERROR_INVALID_PARAMETER, FILETIME, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows_sys::Win32::System::Console::{
    GetStdHandle, SetConsoleCtrlHandler, CTRL_BREAK_EVENT, CTRL_C_EVENT, STD_ERROR_HANDLE,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetProcessId, GetProcessTimes, OpenEventW, OpenProcess,
    QueryFullProcessImageNameW, ResetEvent, SetEvent, Sleep, TerminateProcess, WaitForSingleObject,
    CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, EVENT_MODIFY_STATE, INFINITE,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, SW_SHOWNORMAL};

/// What the system knows about a process. Windows has neither process groups nor sessions in
/// the sense of the others: a Job holds what belongs together.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Facts {
    /// The number of the process that started it, which another one can have by now.
    pub parent: i32,
    /// When it started. With the pid it names one process for good.
    pub start: u64,
}

/// The facts of `pid`, or `None` when no such process runs.
pub fn facts(pid: i32) -> Option<Facts> {
    let start = start(pid)?;
    let parent = snapshot().ok()?.into_iter().find(|it| it.0 == pid)?.1;
    Some(Facts { parent, start })
}

/// When `pid` started (see [`Facts::start`]), while it runs.
pub fn start(pid: i32) -> Option<u64> {
    Handle::open(pid).ok()?.start().ok()
}

/// The numbers of all processes. Some can have ended when the caller looks.
pub fn all() -> Vec<i32> {
    let all = snapshot().unwrap_or_default().into_iter();
    all.map(|(pid, _)| pid).filter(|pid| *pid > 0).collect()
}

/// Each process with its parent.
fn snapshot() -> io::Result<Vec<(i32, i32)>> {
    // SAFETY: the entry names its own size, and the handle is ours.
    unsafe {
        let list = owned(CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0))?;
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of_val(&entry) as u32;
        let mut found = Vec::new();
        let mut more = Process32FirstW(raw(&list), &mut entry);
        while more != 0 {
            found.push((entry.th32ProcessID as i32, entry.th32ParentProcessID as i32));
            more = Process32NextW(raw(&list), &mut entry);
        }
        Ok(found)
    }
}

/// The program file that `pid` runs.
pub fn program(pid: i32) -> io::Result<PathBuf> {
    let process = Handle::open(pid)?;
    let mut path = vec![0u16; 32_768];
    let mut size = path.len() as u32;
    // SAFETY: the buffer is writable for the size given.
    if unsafe { QueryFullProcessImageNameW(raw(&process.0), 0, path.as_mut_ptr(), &mut size) } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(std::ffi::OsString::from_wide(&path[..size as usize]).into())
}

/// One process, and never another one that got its number later.
pub struct Handle(OwnedHandle);

impl Handle {
    pub fn open(pid: i32) -> io::Result<Self> {
        let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE | PROCESS_TERMINATE;
        // SAFETY: no pointers. A new handle is ours alone.
        let opened = owned(unsafe { OpenProcess(access, 0, pid as u32) });
        let handle = Self(opened.map_err(|error| match error.raw_os_error() {
            // What Windows says when no process has that number.
            Some(code) if code == ERROR_INVALID_PARAMETER as i32 => io::ErrorKind::NotFound.into(),
            _ => error,
        })?);
        // It can still be opened after its end, while somebody else holds it.
        match handle.ended(Duration::ZERO) {
            true => Err(io::ErrorKind::NotFound.into()),
            false => Ok(handle),
        }
    }

    pub(super) fn as_raw_handle(&self) -> std::os::windows::io::RawHandle {
        self.0.as_raw_handle()
    }

    fn start(&self) -> io::Result<u64> {
        let mut times = [FILETIME::default(); 4];
        let [start, end, kernel, user] = &mut times;
        // SAFETY: four writable places.
        if unsafe { GetProcessTimes(raw(&self.0), start, end, kernel, user) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(u64::from(start.dwHighDateTime) << 32 | u64::from(start.dwLowDateTime))
    }

    /// Ask it to end by itself. `false` when it is gone or does not listen for that.
    pub fn ask_to_end(&self) -> bool {
        // SAFETY: valid handles, and a text that ends with NUL.
        unsafe {
            let name = stop_event(GetProcessId(raw(&self.0)));
            owned(OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr()))
                .is_ok_and(|event| SetEvent(raw(&event)) != 0)
        }
    }

    /// End it now.
    pub fn kill(&self) -> bool {
        // SAFETY: a valid handle.
        unsafe { TerminateProcess(raw(&self.0), 1) != 0 }
    }

    /// Whether it ends within `wait`.
    pub fn ended(&self, wait: Duration) -> bool {
        let time = wait.as_millis().min(u128::from(u32::MAX - 1)) as u32;
        // SAFETY: a valid handle.
        unsafe { WaitForSingleObject(raw(&self.0), time) == WAIT_OBJECT_0 }
    }
}

/// A program and everything it starts, ended together, also when this program ends.
pub struct Tree(Job);

impl Tree {
    /// Call it before the start of what [`Tree::of`] gets. It also keeps a Ctrl+C in the
    /// terminal of this program from the other one.
    pub fn prepare(command: &mut Command) {
        command.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    }

    /// What it started before this call is not part of it.
    pub fn of(child: &Child) -> io::Result<Self> {
        let job = Job::new()?;
        match job.assign(child.as_raw_handle()) {
            // It has ended already.
            Err(_) if Handle::open(child.id() as i32).is_err() => {}
            other => other?,
        }
        Ok(Self(job))
    }

    /// End all of it now. `true` while something was left.
    pub fn kill(&mut self) -> bool {
        let left = self.0.active_processes().is_ok_and(|left| left > 0);
        let _ = self.0.terminate(1);
        left
    }
}

/// The first program of the terminal session that this one runs in. There are no such sessions.
pub fn session_leader() -> Option<i32> {
    None
}

/// Start `command` so that it outlives this program and its terminal.
pub fn detach(command: &mut Command) {
    command.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
}

/// Let `command` take the place of this program. Returns only when that fails. No program can
/// become another one here: this one waits for the other and ends as that did.
pub fn replace(command: &mut Command) -> io::Error {
    match command.status() {
        Ok(status) => std::process::exit(status.code().unwrap_or(1)),
        Err(error) => error,
    }
}

/// The shell of a new Terminal when nobody chose one: the newest PowerShell there is.
pub fn usual_shell() -> PathBuf {
    let place =
        |name: &str, usual: &str| PathBuf::from(std::env::var_os(name).unwrap_or(usual.into()));
    let new = place("ProgramFiles", r"C:\Program Files").join(r"PowerShell\7\pwsh.exe");
    match new.is_file() {
        true => new,
        false => place("SystemRoot", r"C:\Windows")
            .join(r"System32\WindowsPowerShell\v1.0\powershell.exe"),
    }
}

/// Open a file or a web address in the program that this user has for it. A program starts.
pub fn open_in_desktop(what: &std::ffi::OsStr) -> io::Result<()> {
    let (what, open) = (wide(what), wide("open".as_ref()));
    let nothing = std::ptr::null();
    // SAFETY: two texts that end with NUL, and no window that it belongs to.
    let result = unsafe {
        let window = std::ptr::null_mut();
        ShellExecuteW(
            window,
            open.as_ptr(),
            what.as_ptr(),
            nothing,
            nothing,
            SW_SHOWNORMAL,
        )
    };
    // Up to 32 it names an error.
    match result as usize {
        code @ ..=32 => Err(io::Error::from_raw_os_error(code as i32)),
        _ => Ok(()),
    }
}

/// Show a text in a box when this program has no error output, as one that was started from the
/// desktop.
pub fn tell(title: &str, text: &str) {
    let (title, text) = (wide(title.as_ref()), wide(text.as_ref()));
    // SAFETY: two texts that end with NUL, and no window that it belongs to.
    unsafe {
        let output = GetStdHandle(STD_ERROR_HANDLE);
        if output.is_null() || output == INVALID_HANDLE_VALUE {
            let window = std::ptr::null_mut();
            MessageBoxW(window, text.as_ptr(), title.as_ptr(), MB_ICONERROR);
        }
    }
}

/// Nothing stays of an ended program here.
pub fn reap(_: i32) {}

/// Windows has no such limit.
pub fn many_files() {}

/// Nanoseconds on a clock that all programs of this computer share and that never goes back.
pub fn shared_clock() -> io::Result<u64> {
    let (mut ticks, mut second) = (0i64, 0i64);
    // SAFETY: two writable places. Neither call fails on a Windows of this century.
    unsafe {
        QueryPerformanceCounter(&mut ticks);
        QueryPerformanceFrequency(&mut second);
    }
    let nanoseconds = ticks as u128 * 1_000_000_000 / second.max(1) as u128;
    u64::try_from(nanoseconds).map_err(io::Error::other)
}

/// The event with which other programs of this user ask the program `pid` to end.
fn stop_event(pid: u32) -> Vec<u16> {
    wide(format!(r"Local\ottiri-stop-{pid}").as_ref())
}

/// What [`Handle::ask_to_end`] reaches in the program that holds it.
pub struct StopRequest(OwnedHandle);

impl StopRequest {
    /// Make this program one that can be asked to end.
    pub fn listen() -> io::Result<Self> {
        let name = stop_event(std::process::id());
        // SAFETY: a text that ends with NUL. A new handle is ours alone.
        let event = owned(unsafe { CreateEventW(std::ptr::null(), 1, 0, name.as_ptr()) })?;
        Ok(Self(event))
    }

    /// Let Ctrl+C, and the end of the console or of the session of the user, ask as well.
    pub fn also_from_the_console(&self) -> io::Result<()> {
        CONSOLE.store(raw(&self.0) as usize, Ordering::SeqCst);
        // SAFETY: the handler does only what one may do on a thread of the system.
        match unsafe { SetConsoleCtrlHandler(Some(console_ends), 1) } {
            0 => Err(io::Error::last_os_error()),
            _ => Ok(()),
        }
    }

    /// Wait until somebody asks, and be ready for the next one.
    pub fn wait(&self) {
        // SAFETY: a valid handle.
        unsafe {
            WaitForSingleObject(raw(&self.0), INFINITE);
            ResetEvent(raw(&self.0));
        }
    }
}

impl Drop for StopRequest {
    fn drop(&mut self) {
        let ours = raw(&self.0) as usize;
        let _ = CONSOLE.compare_exchange(ours, 0, Ordering::SeqCst, Ordering::SeqCst);
    }
}

/// The event of the [`StopRequest`] that the console asks.
static CONSOLE: AtomicUsize = AtomicUsize::new(0);

unsafe extern "system" fn console_ends(kind: u32) -> windows_sys::core::BOOL {
    let event = CONSOLE.load(Ordering::SeqCst);
    if event == 0 {
        return 0;
    }
    // SAFETY: the event is open as long as it stands there.
    unsafe {
        SetEvent(event as _);
        // Windows ends this program when the handler returns, so it waits: the program ends by
        // itself before, or Windows loses its patience.
        if !matches!(kind, CTRL_C_EVENT | CTRL_BREAK_EVENT) {
            Sleep(INFINITE);
        }
    }
    1
}
