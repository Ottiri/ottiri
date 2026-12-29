//! A pseudo console: what a program in a Terminal has for its screen and keyboard.
//!
//! The program starts inside its Job, so nothing that it starts can be outside of it.

use super::job::Job;
use super::pipe::{owned, raw, wide};
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use windows_sys::core::HRESULT;
use windows_sys::Win32::Foundation::{ERROR_PIPE_BUSY, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::WriteFile;
use windows_sys::Win32::System::Console::{
    ClosePseudoConsole, CreatePseudoConsole, ResizePseudoConsole, SetConsoleCtrlHandler, COORD,
    HPCON,
};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use windows_sys::Win32::System::Pipes::{SetNamedPipeHandleState, PIPE_NOWAIT, PIPE_WAIT};
use windows_sys::Win32::System::Threading::{
    CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess,
    InitializeProcThreadAttributeList, UpdateProcThreadAttribute, WaitForSingleObject,
    CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT, INFINITE,
    LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_JOB_LIST,
    PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, STARTF_USESTDHANDLES, STARTUPINFOEXW,
};

/// The console does not draw its whole screen again after a change of the size: the Terminal
/// moves its own lines.
const RESIZE_QUIRK: u32 = 2;

/// The newer console counts the cells of each character on its own, as our terminals do.
const WIDTH_OF_CHARACTERS: u32 = 0x10;

/// The longest command line that Windows takes, with the end mark.
const LINE_MAX: usize = 32_767;

type Function = unsafe extern "system" fn() -> isize;
type Create = unsafe extern "system" fn(COORD, HANDLE, HANDLE, u32, *mut HPCON) -> HRESULT;
type Resize = unsafe extern "system" fn(HPCON, COORD) -> HRESULT;
type Close = unsafe extern "system" fn(HPCON);

/// Who makes the consoles.
struct Maker {
    create: Create,
    resize: Resize,
    close: Close,
    flags: u32,
}

/// Microsoft's own newer console (`conpty.dll` with `OpenConsole.exe`) when it lies beside this
/// program, else the one of the system. The newer one passes on what a program writes, and is the
/// same on every Windows; the one of the system draws the screen again in its own way, and is at
/// times one column off at the right edge.
fn maker() -> &'static Maker {
    static MAKER: OnceLock<Maker> = OnceLock::new();
    MAKER.get_or_init(|| {
        beside().unwrap_or(Maker {
            create: CreatePseudoConsole,
            resize: ResizePseudoConsole,
            close: ClosePseudoConsole,
            flags: RESIZE_QUIRK,
        })
    })
}

fn beside() -> Option<Maker> {
    let folder = std::env::current_exe().ok()?;
    let library = folder.with_file_name("conpty.dll");
    let console = folder.with_file_name("OpenConsole.exe");
    if !library.is_file() || !console.is_file() {
        return None;
    }
    // SAFETY: a whole path that ends with NUL. The library stays loaded.
    let library = unsafe {
        let path = wide(library.as_os_str());
        LoadLibraryExW(
            path.as_ptr(),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    };
    if library.is_null() {
        return None;
    }
    // SAFETY: these functions have the types that Microsoft's header `conpty.h` gives them.
    unsafe {
        Some(Maker {
            create: std::mem::transmute::<Function, Create>(GetProcAddress(
                library,
                c"ConptyCreatePseudoConsole".as_ptr().cast(),
            )?),
            resize: std::mem::transmute::<Function, Resize>(GetProcAddress(
                library,
                c"ConptyResizePseudoConsole".as_ptr().cast(),
            )?),
            close: std::mem::transmute::<Function, Close>(GetProcAddress(
                library,
                c"ConptyClosePseudoConsole".as_ptr().cast(),
            )?),
            flags: WIDTH_OF_CHARACTERS,
        })
    }
}

/// Closing it hangs up on the programs inside. That can take until somebody has read the rest
/// of its output, and the output ends only then.
pub struct Console(HPCON);

/// How a program starts in a console.
pub struct Start<'a> {
    /// The program and its arguments.
    pub line: &'a [OsString],
    pub folder: Option<&'a OsStr>,
    /// The whole environment.
    pub environment: &'a [(OsString, OsString)],
}

impl Console {
    /// A console with its input and its output.
    pub fn open(cols: u16, rows: u16) -> io::Result<(Self, File, File)> {
        let (keys, input) = io::pipe()?;
        let (output, screen) = io::pipe()?;
        let mut console = Self(0);
        // SAFETY: two valid handles, which the system copies, and a writable place.
        succeeded(unsafe {
            let (keys, screen) = (keys.as_raw_handle(), screen.as_raw_handle());
            (maker().create)(
                size(cols, rows),
                keys,
                screen,
                maker().flags,
                &mut console.0,
            )
        })?;
        let file = File::from;
        let (input, output) = (OwnedHandle::from(input), OwnedHandle::from(output));
        Ok((console, file(input), file(output)))
    }

    pub fn resize(&self, cols: u16, rows: u16) -> io::Result<()> {
        // SAFETY: an open console.
        succeeded(unsafe { (maker().resize)(self.0, size(cols, rows)) })
    }

    /// Start a program in it and in `job`.
    pub fn start(&self, job: &Job, start: &Start) -> io::Result<Program> {
        let (program, mut line) = command_line(start)?;
        let program = wide(program.as_os_str());
        let folder = start.folder.map(wide);
        let mut environment: Vec<u16> = Vec::new();
        for (name, value) in start.environment {
            environment.extend(name.encode_wide());
            environment.push(b'='.into());
            environment.extend(value.encode_wide());
            environment.push(0);
        }
        // An empty one ends with two marks as well.
        environment.extend([0, 0]);
        let jobs = [job.raw()];
        let mut attributes = Attributes::new(2)?;
        // SAFETY: the console is passed by its value, the list of Jobs by its place, and both
        // live until the process has started.
        unsafe {
            let console = PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE;
            attributes.set(console, self.0 as *const _, size_of::<HPCON>())?;
            let list = PROC_THREAD_ATTRIBUTE_JOB_LIST;
            attributes.set(list, jobs.as_ptr().cast(), size_of_val(&jobs))?;
        }
        // A program that runs in a process group of its own ignores Ctrl+C, and so does all that
        // it starts.
        // SAFETY: no handler is given: it only changes what a new process inherits.
        unsafe { SetConsoleCtrlHandler(None, 0) };
        // SAFETY: all texts end with NUL and live through the call; zero is a valid start for
        // both records. The two handles are ours alone.
        unsafe {
            let mut info: STARTUPINFOEXW = std::mem::zeroed();
            info.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
            // Else it would get our own input and output instead of those of the console.
            info.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            info.StartupInfo.hStdInput = INVALID_HANDLE_VALUE;
            info.StartupInfo.hStdOutput = INVALID_HANDLE_VALUE;
            info.StartupInfo.hStdError = INVALID_HANDLE_VALUE;
            info.lpAttributeList = attributes.list();
            let mut process: PROCESS_INFORMATION = std::mem::zeroed();
            let started = CreateProcessW(
                program.as_ptr(),
                line.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
                environment.as_ptr().cast(),
                folder.as_ref().map_or(std::ptr::null(), |it| it.as_ptr()),
                &info.StartupInfo,
                &mut process,
            );
            if started == 0 {
                return Err(io::Error::last_os_error());
            }
            drop(owned(process.hThread));
            Ok(Program {
                process: owned(process.hProcess)?,
                id: process.dwProcessId,
            })
        }
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        if self.0 != 0 {
            // SAFETY: open until here.
            unsafe { (maker().close)(self.0) };
        }
    }
}

/// A program that [`Console::start`] started.
pub struct Program {
    process: OwnedHandle,
    id: u32,
}

impl Program {
    pub fn id(&self) -> u32 {
        self.id
    }

    /// Wait for its end, for the number that it ends with.
    pub fn wait(&self) -> io::Result<i32> {
        let mut code = 0;
        // SAFETY: a valid handle and a writable place.
        unsafe {
            WaitForSingleObject(raw(&self.process), INFINITE);
            if GetExitCodeProcess(raw(&self.process), &mut code) == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(code as i32)
    }
}

/// Write to the input of a console without waiting: what it takes now, or `WouldBlock` when it
/// takes nothing. The mode belongs to the pipe, so a writer that waits must not write
/// meanwhile, and the write fails when the mode cannot be put back.
pub fn write_now(input: &File, data: &[u8]) -> io::Result<usize> {
    // While it holds something unread, the pipe refuses the change of its mode, and takes
    // nothing of a write that is larger than its room.
    let busy = |error: io::Error| match error.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) {
        true => io::ErrorKind::WouldBlock.into(),
        false => error,
    };
    let pipe = input.as_raw_handle() as HANDLE;
    let set = |mode: u32| {
        // SAFETY: a valid handle and a readable number.
        match unsafe { SetNamedPipeHandleState(pipe, &mode, std::ptr::null(), std::ptr::null()) } {
            0 => Err(io::Error::last_os_error()),
            _ => Ok(()),
        }
    };
    set(PIPE_NOWAIT).map_err(busy)?;
    let length = u32::try_from(data.len()).unwrap_or(u32::MAX);
    let mut written = 0;
    // SAFETY: `data` is readable for `length` bytes.
    let done = unsafe {
        let nothing = std::ptr::null_mut();
        match WriteFile(pipe, data.as_ptr(), length, &mut written, nothing) {
            0 => Err(busy(io::Error::last_os_error())),
            _ if written == 0 && length > 0 => Err(io::ErrorKind::WouldBlock.into()),
            _ => Ok(written as usize),
        }
    };
    match set(PIPE_WAIT) {
        // What it took is written, whatever failed after it: nobody may write it again.
        Err(error) if done.is_err() => Err(error),
        _ => done,
    }
}

/// The program file of `start` and its command line with the end mark.
fn command_line(start: &Start) -> io::Result<(PathBuf, Vec<u16>)> {
    let wrong = |text: &str| io::Error::new(io::ErrorKind::InvalidInput, text.to_owned());
    let (name, arguments) = start
        .line
        .split_first()
        .ok_or_else(|| wrong("no program"))?;
    if start.line.iter().any(|it| it.encode_wide().any(|c| c == 0)) {
        return Err(wrong("an argument holds a NUL"));
    }
    let var = |name: &str| {
        let mut all = start.environment.iter();
        let found = all.find(|(it, _)| it.eq_ignore_ascii_case(name));
        found.map(|(_, value)| value.as_os_str())
    };
    let program = find(name, var("PATH"), var("PATHEXT"), start.folder)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such program"))?;
    let script = program.extension().is_some_and(|it| {
        let kinds = ["cmd", "bat"];
        kinds.iter().any(|kind| it.eq_ignore_ascii_case(kind))
    });
    let behind = match script {
        true => behind_npm(&program, || {
            find("node".as_ref(), var("PATH"), var("PATHEXT"), None)
        }),
        false => Some((program.clone(), None)),
    };
    let mut line = Vec::new();
    if let Some((program, script)) = behind {
        quote(program.as_os_str(), &mut line);
        if let Some(script) = script {
            line.push(b' '.into());
            quote(script.as_os_str(), &mut line);
        }
        for argument in arguments {
            line.push(b' '.into());
            quote(argument, &mut line);
        }
        line.push(0);
        fits(&line)?;
        return Ok((program, line));
    }
    // The command interpreter runs it, and has rules of its own for what stands in a line.
    line.extend("cmd.exe /e:ON /v:OFF /d /c \"".encode_utf16());
    script_word(program.as_os_str(), &mut line)?;
    for argument in arguments {
        line.push(b' '.into());
        script_word(argument, &mut line)?;
    }
    line.extend([b'"'.into(), 0]);
    fits(&line)?;
    let system = var("SystemRoot").unwrap_or(OsStr::new(r"C:\Windows"));
    Ok((Path::new(system).join(r"System32\cmd.exe"), line))
}

/// What a script that npm made starts: a program, or `node` with a file. Started without the
/// command interpreter, it takes line breaks and four times as long a line.
fn behind_npm(
    script: &Path,
    node: impl FnOnce() -> Option<PathBuf>,
) -> Option<(PathBuf, Option<PathBuf>)> {
    if script.metadata().ok()?.len() > 4096 {
        return None;
    }
    let text = std::fs::read_to_string(script).ok()?;
    let folder = script.parent()?;
    // The last line: ["%_prog%"] "%dp0%\node_modules\…" %*
    let last = text.lines().rfind(|line| !line.trim().is_empty())?;
    let (before, rest) = last.split_once("\"%dp0%\\")?;
    let (file, rest) = rest.split_once('"')?;
    let plain = !file.contains('%') && rest.trim() == "%*" && file.starts_with("node_modules\\");
    let file = Some(folder.join(file)).filter(|it| plain && it.is_file())?;
    if before.is_empty() {
        let program = file.extension()?.eq_ignore_ascii_case("exe");
        return program.then_some((file, None));
    }
    if !before.trim_end().ends_with("\"%_prog%\"") || !text.contains("SET \"_prog=node\"") {
        return None;
    }
    let own = folder.join("node.exe");
    let node = if own.is_file() { own } else { node()? };
    let program = node.extension()?.eq_ignore_ascii_case("exe");
    program.then_some((node, Some(file)))
}

fn fits(line: &[u16]) -> io::Result<()> {
    match line.len() > LINE_MAX {
        true => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the command line is too long for Windows",
        )),
        false => Ok(()),
    }
}

/// The file that `name` starts: with a folder in it that file, else the first one on `path`.
fn find(
    name: &OsStr,
    path: Option<&OsStr>,
    kinds: Option<&OsStr>,
    folder: Option<&OsStr>,
) -> Option<PathBuf> {
    let kinds = kinds
        .and_then(OsStr::to_str)
        .unwrap_or(".COM;.EXE;.BAT;.CMD");
    let kinds: Vec<&str> = kinds.split(';').filter(|kind| !kind.is_empty()).collect();
    let one = |place: PathBuf| {
        if place.extension().is_some() && place.is_file() {
            return Some(place);
        }
        kinds.iter().find_map(|kind| {
            let mut with = place.clone().into_os_string();
            with.push(kind);
            Some(PathBuf::from(with)).filter(|it| it.is_file())
        })
    };
    let as_path = Path::new(name);
    if as_path.components().count() > 1 || as_path.is_absolute() {
        return one(folder.map_or(as_path.into(), |folder| Path::new(folder).join(as_path)));
    }
    // Never the folder of the Terminal itself: a file there must not stand in for a program.
    let mut places = std::env::split_paths(path?).filter(|it| it.is_absolute());
    places.find_map(|place| one(place.join(as_path)))
}

/// Add `word` so that a program reads it back as one argument.
fn quote(word: &OsStr, line: &mut Vec<u16>) {
    let word: Vec<u16> = word.encode_wide().collect();
    let plain = |c: &u16| !matches!(u8::try_from(*c), Ok(b' ' | b'\t' | b'\n' | 0x0b | b'"'));
    if !word.is_empty() && word.iter().all(plain) {
        return line.extend(word);
    }
    line.push(b'"'.into());
    let mut slashes = 0;
    for c in word {
        match u8::try_from(c) {
            Ok(b'\\') => slashes += 1,
            // Those before a quote count twice, and one more covers the quote.
            Ok(b'"') => {
                line.extend(std::iter::repeat_n(u16::from(b'\\'), slashes + 1));
                slashes = 0;
            }
            _ => slashes = 0,
        }
        line.push(c);
    }
    line.extend(std::iter::repeat_n(u16::from(b'\\'), slashes));
    line.push(b'"'.into());
}

/// Add `word` so that the command interpreter passes it to a script and runs nothing in it.
fn script_word(word: &OsStr, line: &mut Vec<u16>) -> io::Result<()> {
    line.push(b'"'.into());
    let mut slashes = 0;
    for c in word.encode_wide() {
        match u8::try_from(c) {
            Ok(b'\r' | b'\n') => {
                let text = "a line break cannot be passed to a script";
                return Err(io::Error::new(io::ErrorKind::InvalidInput, text));
            }
            // A variable that is cut to nothing: `%` alone would begin the name of one.
            Ok(b'%') => {
                line.extend("%%cd:~,".encode_utf16());
                slashes = 0;
            }
            Ok(b'"') => {
                line.extend(std::iter::repeat_n(u16::from(b'\\'), slashes));
                line.push(b'"'.into());
                slashes = 0;
            }
            Ok(b'\\') => slashes += 1,
            _ => slashes = 0,
        }
        line.push(c);
    }
    line.extend(std::iter::repeat_n(u16::from(b'\\'), slashes));
    line.push(b'"'.into());
    Ok(())
}

fn size(cols: u16, rows: u16) -> COORD {
    let side = |it: u16| i16::try_from(it.max(1)).unwrap_or(i16::MAX);
    COORD {
        X: side(cols),
        Y: side(rows),
    }
}

fn succeeded(result: i32) -> io::Result<()> {
    match result < 0 {
        true => Err(io::Error::from_raw_os_error(result)),
        false => Ok(()),
    }
}

/// What a new process gets besides the usual.
struct Attributes(Vec<usize>);

impl Attributes {
    fn new(count: u32) -> io::Result<Self> {
        let mut size = 0;
        // SAFETY: the first call only tells the size, and the second one gets that much room.
        unsafe {
            InitializeProcThreadAttributeList(std::ptr::null_mut(), count, 0, &mut size);
            let mut list = vec![0usize; size.div_ceil(size_of::<usize>())];
            if InitializeProcThreadAttributeList(list.as_mut_ptr().cast(), count, 0, &mut size) == 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(list))
        }
    }

    fn list(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.0.as_mut_ptr().cast()
    }

    /// # Safety
    /// `value` must be what `which` asks for, and live as long as this list.
    unsafe fn set(
        &mut self,
        which: u32,
        value: *const std::ffi::c_void,
        size: usize,
    ) -> io::Result<()> {
        let list = self.list();
        let which = which as usize;
        // SAFETY: as the caller promises.
        let done = unsafe {
            let nothing = std::ptr::null_mut();
            UpdateProcThreadAttribute(list, 0, which, value, size, nothing, std::ptr::null())
        };
        match done {
            0 => Err(io::Error::last_os_error()),
            _ => Ok(()),
        }
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: made in `new`.
        unsafe { DeleteProcThreadAttributeList(self.list()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    fn here() -> Vec<(OsString, OsString)> {
        std::env::vars_os().collect()
    }

    /// Everything that `line` writes in a console, and the number it ends with.
    fn run(line: &[&str], typed: &str) -> (String, i32) {
        let line: Vec<OsString> = line.iter().map(Into::into).collect();
        let (console, mut input, mut output) = Console::open(200, 40).unwrap();
        let job = Job::new().unwrap();
        let start = Start {
            line: &line,
            folder: None,
            environment: &here(),
        };
        let program = console.start(&job, &start).unwrap();
        let reader = std::thread::spawn(move || {
            let mut all = Vec::new();
            output.read_to_end(&mut all).map(|_| all)
        });
        input.write_all(typed.as_bytes()).unwrap();
        let code = program.wait().unwrap();
        drop(console);
        let all = reader.join().unwrap().unwrap();
        (String::from_utf8_lossy(&all).into_owned(), code)
    }

    #[test]
    fn a_program_in_a_console_reads_writes_and_ends() {
        let (said, code) = run(&["cmd.exe", "/d", "/q"], "echo a%OS%b\r\nexit 7\r\n");
        assert!(said.contains("aWindows_NTb"), "{said:?}");
        assert_eq!(code, 7);
    }

    #[test]
    fn a_job_holds_all_that_starts_in_a_console_and_ends_it() {
        let (console, input, _output) = Console::open(80, 24).unwrap();
        let job = Job::new().unwrap();
        let line = ["cmd.exe", "/d", "/c", "ping -n 60 127.0.0.1"].map(OsString::from);
        let start = Start {
            line: &line,
            folder: None,
            environment: &here(),
        };
        let program = console.start(&job, &start).unwrap();
        let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while job.active_processes().unwrap() < 2 {
            assert!(std::time::Instant::now() < until, "ping never started");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(job.holds(program.id() as i32).unwrap());
        assert!(!job.holds(std::process::id() as i32).unwrap());
        job.terminate(3).unwrap();
        assert_eq!(program.wait().unwrap(), 3);
        drop((input, console));
    }

    #[test]
    fn ctrl_c_ends_a_program_also_when_this_one_ignores_it() {
        // As in every program that was started in a process group of its own.
        // SAFETY: no handler is given.
        unsafe { SetConsoleCtrlHandler(None, 1) };
        let (console, mut input, mut output) = Console::open(200, 40).unwrap();
        let job = Job::new().unwrap();
        let line = ["cmd.exe", "/d", "/q", "/k", "ping -n 30 127.0.0.1"].map(OsString::from);
        let start = Start {
            line: &line,
            folder: None,
            environment: &here(),
        };
        let program = console.start(&job, &start).unwrap();
        let begun = std::time::Instant::now();
        let (mut said, mut part) = (String::new(), [0; 4096]);
        while !said.contains("TTL=") {
            let count = output.read(&mut part).unwrap();
            assert!(count > 0, "{said:?}");
            said += &String::from_utf8_lossy(&part[..count]);
        }
        let rest = std::thread::spawn(move || io::copy(&mut output, &mut io::sink()));
        input.write_all(b"\x03").unwrap();
        while job.active_processes().unwrap() > 1 {
            assert!(begun.elapsed().as_secs() < 15, "ping goes on");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        input.write_all(b"exit 5\r\n").unwrap();
        assert_eq!(program.wait().unwrap(), 5);
        drop(console);
        rest.join().unwrap().unwrap();
    }

    #[test]
    fn arguments_arrive_as_they_were_given() {
        let folder = tempfile::tempdir().unwrap();
        let script = folder.path().join("say it.cmd");
        std::fs::write(&script, "@echo off\r\necho [%1][%2]\r\n").unwrap();
        let script = script.to_str().unwrap();
        let (said, _) = run(&[script, "a & echo no", "%OS%"], "");
        assert!(said.contains(r#"["a & echo no"]["%OS%"]"#), "{said:?}");
        for (word, line) in [
            ("plain", "plain"),
            ("", "\"\""),
            (r"C:\a b\", r#""C:\a b\\""#),
            (r#"say "hi\""#, r#""say \"hi\\\"""#),
        ] {
            let mut made = Vec::new();
            quote(word.as_ref(), &mut made);
            assert_eq!(String::from_utf16(&made).unwrap(), line);
        }
    }

    #[test]
    fn the_program_behind_a_script_of_npm_starts_without_the_interpreter() {
        let folder = tempfile::tempdir().unwrap();
        let at = |name: &str| folder.path().join(name);
        std::fs::create_dir_all(at(r"node_modules\one")).unwrap();
        for name in [r"node_modules\one\x.exe", r"node_modules\one\y.js"] {
            std::fs::write(at(name), "").unwrap();
        }
        let node = Path::new(r"C:\some where\node.exe");
        let behind = |text: &str| {
            std::fs::write(at("it.cmd"), text.replace('\n', "\r\n")).unwrap();
            behind_npm(&at("it.cmd"), || Some(node.into()))
        };
        let program = (at(r"node_modules\one\x.exe"), None);
        let native = "@ECHO off\n\"%dp0%\\node_modules\\one\\x.exe\"   %*\n";
        assert_eq!(behind(native), Some(program));
        let begin = "IF EXIST \"%dp0%\\node.exe\" (\n) ELSE (\n  SET \"_prog=node\"\n)\n";
        let last = "endLocal & goto #_ & \"%_prog%\"  \"%dp0%\\node_modules\\one\\y.js\" %*\n";
        let script = Some(at(r"node_modules\one\y.js"));
        let expected = Some((node.into(), script.clone()));
        assert_eq!(behind(&format!("{begin}{last}")), expected);
        // The Node beside it comes first.
        std::fs::write(at("node.exe"), "").unwrap();
        let expected = Some((at("node.exe"), script));
        assert_eq!(behind(&format!("{begin}{last}")), expected);
        for other in [
            last.to_owned(),
            begin.to_owned(),
            native.replace(" %*", " --more %*"),
            native.replace("x.exe", "gone.exe"),
            native.replace("x.exe", "y.js"),
        ] {
            assert_eq!(behind(&other), None, "{other}");
        }
    }

    #[test]
    fn a_write_that_must_not_wait_takes_what_there_is_room_for() {
        let (mut reader, writer) = io::pipe().unwrap();
        let writer = File::from(OwnedHandle::from(writer));
        assert_eq!(write_now(&writer, b"abc").unwrap(), 3);
        let mut taken = 3;
        let full = loop {
            match write_now(&writer, &[b'x'; 1000]) {
                Ok(count) => taken += count,
                Err(error) => break error,
            }
            assert!(taken < 1 << 20, "the pipe never fills");
        };
        assert_eq!(full.kind(), io::ErrorKind::WouldBlock);
        // Afterwards a usual write waits for room again.
        let rest = std::thread::spawn(move || (&writer).write_all(&[b'y'; 100_000]));
        let mut all = vec![0; taken + 100_000];
        reader.read_exact(&mut all).unwrap();
        rest.join().unwrap().unwrap();
        assert!(all.starts_with(b"abc") && all.ends_with(b"yyy"));
    }
}
