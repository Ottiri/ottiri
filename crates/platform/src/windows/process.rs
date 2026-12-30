//! Facts about running processes.

use super::job::Job;
use super::pipe::{owned, raw, wide};
use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::AsRawHandle;
use std::os::windows::io::OwnedHandle;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use windows_sys::Wdk::System::Threading::{
    NtQueryInformationProcess, ProcessCommandLineInformation,
};
use windows_sys::Win32::Foundation::{
    LocalFree, SetHandleInformation, ERROR_INVALID_PARAMETER, FILETIME, HANDLE_FLAG_INHERIT,
    INVALID_HANDLE_VALUE, RECT, UNICODE_STRING, WAIT_OBJECT_0,
};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, TCP_TABLE_OWNER_PID_LISTENER,
};
use windows_sys::Win32::Security::{TOKEN_DUPLICATE, TOKEN_QUERY};
use windows_sys::Win32::System::Console::{
    GetStdHandle, SetConsoleCtrlHandler, CTRL_BREAK_EVENT, CTRL_C_EVENT, STD_ERROR_HANDLE,
    STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, GetProcessId, GetProcessTimes, OpenEventW, OpenProcess,
    OpenProcessToken, QueryFullProcessImageNameW, ResetEvent, SetEvent, Sleep, TerminateProcess,
    WaitForSingleObject, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, EVENT_MODIFY_STATE, INFINITE,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
};
use windows_sys::Win32::UI::HiDpi::GetDpiForSystem;
use windows_sys::Win32::UI::Shell::{CommandLineToArgvW, ShellExecuteW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    MessageBoxW, SystemParametersInfoW, MB_ICONERROR, SPI_GETWORKAREA, SW_SHOWNORMAL,
};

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

/// Each process with the number of the one that started it (see [`Facts::parent`]).
pub fn snapshot() -> io::Result<Vec<(i32, i32)>> {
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

/// The words of the command line of `pid`, the program first.
pub fn arguments(pid: i32) -> io::Result<Vec<OsString>> {
    let process = Handle::open(pid)?;
    // The text follows its description. Neither is longer than this.
    let mut told = vec![0u64; 9 * 1024];
    let size = std::mem::size_of_val(&told[..]) as u32;
    // SAFETY: the buffer is writable for the size given and aligned for the description, whose
    // text lies in the buffer too.
    let line = unsafe {
        let what = ProcessCommandLineInformation;
        let out = told.as_mut_ptr();
        let mut used = 0;
        let status = NtQueryInformationProcess(raw(&process.0), what, out.cast(), size, &mut used);
        if status < 0 {
            return Err(io::Error::other(format!("no command line: {status:#x}")));
        }
        let text = &*out.cast::<UNICODE_STRING>();
        if text.Buffer.is_null() {
            return Ok(Vec::new());
        }
        std::slice::from_raw_parts(text.Buffer, text.Length as usize / 2)
    };
    // An empty line would give the name of this program.
    if line.is_empty() {
        return Ok(Vec::new());
    }
    let line: Vec<u16> = line.iter().copied().chain(Some(0)).collect();
    // SAFETY: the line ends with a zero, and so does each of the words, whose list is freed once.
    unsafe {
        let mut count = 0;
        let words = CommandLineToArgvW(line.as_ptr(), &mut count);
        if words.is_null() {
            return Err(io::Error::last_os_error());
        }
        let list = std::slice::from_raw_parts(words, count as usize).iter();
        let word = |at: &*mut u16| {
            let length = (0..).take_while(|n| *at.add(*n) != 0).count();
            OsString::from_wide(std::slice::from_raw_parts(*at, length))
        };
        let list = list.map(word).collect();
        LocalFree(words.cast());
        Ok(list)
    }
}

/// Programs get everything here from the start.
pub fn take_user_environment() {}

/// The environment for a new Terminal: that of this process, with what was installed since it
/// started, which Windows keeps for each user.
pub fn environment_for_terminals() -> Vec<(OsString, OsString)> {
    let mut all: Vec<(OsString, OsString)> = std::env::vars_os().collect();
    for (name, value) in environment_of_user().unwrap_or_default() {
        let known = all.iter_mut().find(|it| it.0.eq_ignore_ascii_case(&name));
        let Some((_, ours)) = known else {
            all.push((name, value));
            continue;
        };
        if name.eq_ignore_ascii_case("PATH") {
            let mut places: Vec<PathBuf> = std::env::split_paths(ours).collect();
            for place in std::env::split_paths(&value) {
                let new = |it: &PathBuf| !it.as_os_str().eq_ignore_ascii_case(&place);
                if places.iter().all(new) {
                    places.push(place);
                }
            }
            *ours = std::env::join_paths(places).unwrap_or(std::mem::take(ours));
        }
    }
    all
}

/// What a program gets that this user starts from the desktop now.
fn environment_of_user() -> io::Result<Vec<(OsString, OsString)>> {
    let mut found = Vec::new();
    // SAFETY: the block is a list of texts that each end with a zero, with an empty one at its
    // end, and it is freed once.
    unsafe {
        let mut token = std::ptr::null_mut();
        let access = TOKEN_QUERY | TOKEN_DUPLICATE;
        if OpenProcessToken(GetCurrentProcess(), access, &mut token) == 0 {
            return Err(io::Error::last_os_error());
        }
        let token = owned(token)?;
        let mut block = std::ptr::null_mut();
        if CreateEnvironmentBlock(&mut block, raw(&token), 0) == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut at = block.cast::<u16>().cast_const();
        while *at != 0 {
            let length = (0..).take_while(|n| *at.add(*n) != 0).count();
            let pair = std::slice::from_raw_parts(at, length);
            // Those of a drive begin with the mark.
            if let Some(mark) = pair
                .iter()
                .position(|c| *c == b'='.into())
                .filter(|n| *n > 0)
            {
                let text = |part| OsString::from_wide(part);
                found.push((text(&pair[..mark]), text(&pair[mark + 1..])));
            }
            at = at.add(length + 1);
        }
        DestroyEnvironmentBlock(block);
    }
    Ok(found)
}

/// The short name of what `pid` runs, in small letters and without `.exe`.
pub fn name(pid: i32) -> Option<String> {
    let program = program(pid).ok()?;
    let name = program.file_name()?.to_string_lossy().to_lowercase();
    Some(name.strip_suffix(".exe").unwrap_or(&name).to_owned())
}

/// The processes that wait for TCP connections.
pub struct Listening(std::collections::HashSet<u32>);

impl Listening {
    pub fn now() -> Self {
        // For IPv4 and IPv6: a count, then rows of so many numbers, the last one the process.
        let tables = [(2, 6), (23, 14)];
        Self(
            tables
                .into_iter()
                .flat_map(|it| Self::table(it.0, it.1))
                .collect(),
        )
    }

    fn table(family: u32, row: usize) -> Vec<u32> {
        let mut table = vec![0u32; 4096];
        // It can grow between two calls.
        for _ in 0..4 {
            let mut size = std::mem::size_of_val(&table[..]) as u32;
            let (out, what) = (table.as_mut_ptr().cast(), TCP_TABLE_OWNER_PID_LISTENER);
            // SAFETY: the buffer is writable for the size given.
            if unsafe { GetExtendedTcpTable(out, &mut size, 0, family, what, 0) } == 0 {
                let rows = table[1..].chunks_exact(row).take(table[0] as usize);
                return rows.map(|it| it[row - 1]).collect();
            }
            table.resize(size as usize / 4 + 1024, 0);
        }
        Vec::new()
    }

    /// Whether `pid` is one of them.
    pub fn held_by(&self, pid: i32) -> bool {
        self.0.contains(&(pid as u32))
    }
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
    // It would get the pipes of this program too, and whoever reads them would wait for its end.
    // What `command` names itself is copied for it and still arrives.
    for name in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: at worst there is no such handle, and nothing changes.
        unsafe { SetHandleInformation(GetStdHandle(name), HANDLE_FLAG_INHERIT, 0) };
    }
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

/// The shell of a new Terminal: what `SHELL` names, as in Git Bash, or the newest PowerShell.
pub fn usual_shell() -> PathBuf {
    if let Some(named) = std::env::var_os("SHELL").map(PathBuf::from) {
        if named.is_absolute() && named.is_file() {
            return named;
        }
    }
    let known = shells().into_iter().next();
    known.map_or_else(|| "powershell.exe".into(), |(_, path)| path)
}

/// The shells of this computer, with their names. The first is the usual one.
pub fn shells() -> Vec<(&'static str, PathBuf)> {
    let place =
        |name: &str, usual: &str| PathBuf::from(std::env::var_os(name).unwrap_or(usual.into()));
    let programs = place("ProgramFiles", r"C:\Program Files");
    let system = place("SystemRoot", r"C:\Windows").join("System32");
    let old = system.join(r"WindowsPowerShell\v1.0\powershell.exe");
    let new = programs.join(r"PowerShell\7\pwsh.exe");
    let mut found = vec![
        ("PowerShell", if new.is_file() { new } else { old }),
        ("Command Prompt", system.join("cmd.exe")),
        ("Git Bash", programs.join(r"Git\bin\bash.exe")),
    ];
    // The program is there on every Windows, also without a Linux to start.
    if has_linux() {
        found.push(("WSL", system.join("wsl.exe")));
    }
    found.retain(|(_, path)| path.is_file());
    found
}

fn has_linux() -> bool {
    let (place, field) = (
        wide(r"Software\Microsoft\Windows\CurrentVersion\Lxss".as_ref()),
        wide("DefaultDistribution".as_ref()),
    );
    let nothing = std::ptr::null_mut();
    // SAFETY: two texts that end with NUL; only whether the value is there is asked.
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            place.as_ptr(),
            field.as_ptr(),
            RRF_RT_REG_SZ,
            nothing,
            nothing.cast(),
            nothing.cast(),
        ) == 0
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

/// Left, top, width and height of the main screen without the taskbar, in points.
pub fn room_for_windows() -> Option<[f32; 4]> {
    let mut room = RECT::default();
    // SAFETY: the call writes one RECT.
    let (known, dots) = unsafe {
        let to = (&raw mut room).cast();
        (
            SystemParametersInfoW(SPI_GETWORKAREA, 0, to, 0),
            GetDpiForSystem(),
        )
    };
    let points = |dots_there: i32| dots_there as f32 * 96.0 / dots as f32;
    let RECT {
        left,
        top,
        right,
        bottom,
    } = room;
    (known != 0 && dots != 0).then(|| [left, top, right - left, bottom - top].map(points))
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

/// Bug: `ottiri … back | more` never ended, because the Host that it started held the pipe.
#[test]
fn what_outlives_this_program_holds_no_pipe_of_it() {
    use std::process::Stdio;
    const INNER: &str = "OTTIRI_TEST_STARTS";
    if std::env::var_os(INNER).is_some() {
        let mut long = Command::new("ping");
        long.args(["-n", "20", "127.0.0.1"]);
        long.stdin(Stdio::null()).stdout(Stdio::null());
        long.stderr(Stdio::null());
        detach(&mut long);
        long.spawn().unwrap();
        return;
    }
    let begin = std::time::Instant::now();
    let mut own = Command::new(std::env::current_exe().unwrap());
    own.args(["what_outlives_this_program", "--nocapture"]);
    let done = own.env(INNER, "1").output().unwrap();
    assert!(done.status.success());
    assert!(begin.elapsed() < Duration::from_secs(10));
}
