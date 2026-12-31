//! Programs that are started for an update: with an end, and with their last words.
use ottiri_platform::process::Tree;
use std::{
    ffi::OsString,
    io::Read,
    path::PathBuf,
    process::{Command, Stdio},
    sync::{mpsc, Arc, Mutex},
    time::{Duration, Instant},
};

/// As much of its output as an error can hold.
const LAST: usize = 1200;

/// Where the agents of this account are looked for, and what their programs get.
#[derive(Clone)]
pub struct Env {
    pub vars: Vec<(OsString, OsString)>,
    pub home: PathBuf,
}

impl Env {
    pub fn get(&self, name: &str) -> Option<&OsString> {
        let same = |it: &OsString| match cfg!(windows) {
            true => it.eq_ignore_ascii_case(name),
            false => it == name,
        };
        self.vars.iter().find(|it| same(&it.0)).map(|it| &it.1)
    }

    /// `name` as a new Terminal would find it. Never in a folder that depends on where one is.
    pub fn which(&self, name: &str) -> Option<PathBuf> {
        let path = self.get("PATH")?;
        std::env::split_paths(path)
            .filter(|folder| folder.is_absolute())
            .find_map(|folder| program_in(&folder, name))
    }

    /// The same, with `folder` looked at first.
    pub fn first(&self, folder: PathBuf) -> Self {
        let mut own = self.clone();
        let path = own.get("PATH").cloned().unwrap_or_default();
        let all = std::iter::once(folder).chain(std::env::split_paths(&path));
        if let Ok(path) = std::env::join_paths(all) {
            own.vars.retain(|it| !it.0.eq_ignore_ascii_case("PATH"));
            own.vars.push(("PATH".into(), path));
        }
        own
    }

    pub fn with(&self, name: &str, value: &str) -> Self {
        let mut own = self.clone();
        own.vars.retain(|it| it.0 != name);
        own.vars.push((name.into(), value.into()));
        own
    }

    pub fn command(&self, program: impl Into<PathBuf>) -> Command {
        let mut command = Command::new(program.into());
        command.env_clear().envs(self.vars.iter().cloned());
        // Never in a project: its files must not decide what runs here.
        command.current_dir(&self.home);
        command
    }
}

pub(crate) fn program_in(folder: &std::path::Path, name: &str) -> Option<PathBuf> {
    let ends = ottiri_platform::files::PROGRAM_ENDS.iter();
    ends.map(|end| folder.join(format!("{name}{end}")))
        .find(|it| ottiri_platform::files::is_program(it))
}

/// Run it to its end and give what it wrote, or why it failed. After `limit` it is ended, with
/// everything it started.
pub fn run(mut command: Command, limit: Duration) -> Result<String, String> {
    let name = command.get_program().to_owned();
    let name = PathBuf::from(name);
    let name = name.file_stem().unwrap_or_default().to_string_lossy();
    let cannot = |error: std::io::Error| format!("{name} cannot be started: {error}");
    let (mut reader, writer) = std::io::pipe().map_err(cannot)?;
    command.stdin(Stdio::null());
    command.stdout(writer.try_clone().map_err(cannot)?);
    command.stderr(writer);
    Tree::prepare(&mut command);
    let mut child = command.spawn().map_err(cannot)?;
    // It holds the other end of the pipe.
    drop(command);
    let tree = Tree::of(&child);
    let said = Arc::new(Mutex::new(Vec::new()));
    let (over, ended_too) = mpsc::channel::<()>();
    let all = said.clone();
    std::thread::spawn(move || {
        let _over = over;
        let mut part = [0; 8192];
        while let Ok(read @ 1..) = reader.read(&mut part) {
            let mut all = all.lock().unwrap_or_else(|e| e.into_inner());
            all.extend_from_slice(&part[..read]);
            if all.len() > 1 << 20 {
                all.drain(..1 << 19);
            }
        }
    });
    let until = Instant::now() + limit;
    let ended = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(50)),
            _ => break None,
        }
    };
    // Also what it left behind, which would keep the pipe open.
    match tree {
        Ok(mut tree) => _ = tree.kill(),
        Err(_) => _ = child.kill(),
    }
    let _ = child.wait();
    // Something that left the tree can keep the pipe open for ever, so not to its end.
    let _ = ended_too.recv_timeout(Duration::from_secs(2));
    let said = said.lock().unwrap_or_else(|e| e.into_inner());
    let said = String::from_utf8_lossy(&said).into_owned();
    match ended {
        Some(status) if status.success() => Ok(said),
        Some(_) => Err(match last_words(&said) {
            words if words.is_empty() => format!("{name} failed and gave no reason"),
            words => format!("{name} failed: {words}"),
        }),
        None => Err(format!(
            "{name} was stopped after {} minutes. {}",
            limit.as_secs().div_ceil(60),
            last_words(&said)
        )
        .trim_end()
        .into()),
    }
}

/// The end of an output as plain text: programs color it and draw progress over it.
fn last_words(said: &str) -> String {
    let mut plain = String::new();
    let mut all = said.chars().peekable();
    while let Some(c) = all.next() {
        match c {
            '\u{1b}' if all.next_if_eq(&'[').is_some() => {
                while all.next().is_some_and(|c| !('@'..='~').contains(&c)) {}
            }
            '\r' if all.peek() != Some(&'\n') => plain.push('\n'),
            '\n' | '\t' => plain.push(c),
            c if c.is_control() => {}
            c => plain.push(c),
        }
    }
    let lines: Vec<_> = plain
        .lines()
        .map(str::trim)
        .filter(|it| !it.is_empty())
        .collect();
    let text = lines.join("\n");
    let from = text.char_indices().rev().nth(LAST - 1).map_or(0, |it| it.0);
    text[from..].trim().into()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn shell(script: &str) -> Command {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        command
    }

    #[test]
    fn a_program_ends_in_time_with_all_it_started() {
        let from = Instant::now();
        let why = run(
            shell("echo begun; sleep 60 & sleep 60"),
            Duration::from_millis(300),
        );
        assert!(why.unwrap_err().ends_with("begun"));
        // One that goes on in the background does not hold the update up.
        assert_eq!(
            run(shell("sleep 60 & echo done"), Duration::from_secs(30)).unwrap(),
            "done\n"
        );
        // Nor does one that left on purpose.
        #[cfg(target_os = "linux")]
        assert_eq!(
            run(
                shell("setsid sleep 25 & sleep 1; echo done"),
                Duration::from_secs(30)
            )
            .unwrap(),
            "done\n"
        );
        assert!(from.elapsed() < Duration::from_secs(20));
    }

    #[test]
    fn an_error_shows_the_end_of_the_output_as_plain_text() {
        let why = run(
            shell("yes line | head -5000; printf '10%%\\r20%%\\r\\033[31mNo space\\033[0m\\n' >&2; exit 3"),
            Duration::from_secs(30),
        );
        let why = why.unwrap_err();
        assert!(
            why.ends_with("10%\n20%\nNo space") && why.len() < LAST + 50,
            "{why}"
        );
        assert_eq!(
            run(shell("exit 1"), Duration::from_secs(30)).unwrap_err(),
            "sh failed and gave no reason"
        );
    }
}
