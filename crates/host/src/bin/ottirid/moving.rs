//! Move the Host of a profile to this build, asked for from elsewhere.
//!
//! A Host that a window told to update ends its sessions and then becomes the new program in
//! the same process ([`go_on`], [`take_over`]). Whatever started it, a window or a service
//! manager, sees no end. Another process of the old build, which is known to work, watches
//! that the new one comes up, and goes back to itself otherwise.
use super::build_pin;
use ottiri_pair::{change, startup};
use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Write};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};

pub(super) const TAKE_OVER: &str = "take-over";
pub(super) const WATCH: &str = "watch-over";
/// Set for the parts of [`update`] and [`watch`] that have left the process that started them.
const DETACHED: &str = "OTTIRID_INTERNAL_DETACHED";
/// What a watcher says once it holds the process and the trial.
const READY: &[u8] = b"ready\n";

fn command(program: &Path, root: &Path, user: bool) -> Command {
    let mut command = Command::new(program);
    if user {
        command.arg("--user-shell-env");
    }
    command.arg("--profile").arg(root);
    command
}

/// Become the Host of `program`. Returns only when that fails.
pub(super) fn become_host(program: &Path, root: &Path, user: bool) -> i32 {
    let error = command(program, root, user).arg("serve").exec();
    eprintln!("ottirid: cannot start {}: {error}", program.display());
    1
}

/// The Host served its last request: let the build in `folder` take over.
pub(super) fn go_on(folder: &Path, ring: bool, root: &Path, user: bool) -> i32 {
    let new = folder.join("ottirid");
    let own = match std::env::current_exe() {
        Ok(own) => own,
        Err(error) => {
            eprintln!("ottirid: cannot locate executable: {error}");
            return 1;
        }
    };
    if let Err(error) = change::begin_trial(root, &own, &new, ring) {
        eprintln!("ottirid: not updated: {error:#}");
        let note = format!("Nothing was changed: {error:#}");
        change::note_failure(root, Some(&note));
        change::end_trial(root);
        return become_host(&own, root, user);
    }
    // The middle one ends once the last one watches, which is then not a child of the Host.
    let mut watcher = command(&own, root, user);
    watcher
        .args([WATCH, &std::process::id().to_string()])
        .env(DETACHED, "1")
        .stdin(Stdio::null());
    detach(&mut watcher);
    let watched = watcher.status();
    if !watched.as_ref().is_ok_and(|status| status.success()) {
        eprintln!("ottirid: not updated, because nothing can watch it: {watched:?}");
        let note = "Nothing was changed: that computer could not prepare the way back";
        change::note_failure(root, Some(note));
        change::end_trial(root);
        return become_host(&own, root, user);
    }
    let error = command(&new, root, user).arg(TAKE_OVER).arg(&own).exec();
    change::note_failure(
        root,
        Some(&format!("The new build does not start: {error}")),
    );
    change::end_trial(root);
    become_host(&own, root, user)
}

/// The new program, in the process of the old one at `old`.
pub(super) fn take_over(root: &Path, user: bool, old: &Path) -> i32 {
    let moved = ottiri_profile::prepare(root)
        .map_err(|error| error.to_string())
        .and_then(|prepared| {
            let _ring =
                ottiri_profile::lock_ring(prepared.paths()).map_err(|error| error.to_string())?;
            build_pin::upgrade(prepared.paths(), old).map_err(|error| error.to_string())
        });
    match moved {
        Ok(report) => eprintln!("ottirid: {report}"),
        Err(error) => {
            eprintln!("ottirid: cannot take over: {error}");
            change::note_failure(
                root,
                Some(&format!("The new build cannot serve here: {error}")),
            );
            change::end_trial(root);
            return become_host(old, root, user);
        }
    }
    super::serve(root.to_owned(), user)
}

pub(super) fn watch(root: &Path, user: bool, pid: &OsStr) -> i32 {
    if std::env::var(DETACHED).as_deref() == Ok("1") {
        let last = spawn("2", Stdio::piped()).and_then(|mut last| {
            let mut said = [0; READY.len()];
            let out = last.stdout.as_mut().ok_or(io::ErrorKind::BrokenPipe)?;
            out.read_exact(&mut said)?;
            Ok(last)
        });
        return started(last);
    }
    // A Host that this starts must not inherit it.
    std::env::remove_var(DETACHED);
    let Some(pid) = pid.to_str().and_then(|pid| pid.parse().ok()) else {
        return 2;
    };
    let ready = || {
        let mut out = io::stdout();
        let _ = out.write_all(READY).and_then(|()| out.flush());
    };
    match change::watch(root, user, pid, ready) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("ottirid: {error:#}");
            1
        }
    }
}

fn detach(command: &mut Command) {
    // SAFETY: setsid is async-signal-safe and touches no memory of this process.
    unsafe {
        command.pre_exec(|| match libc::setsid() {
            -1 => Err(io::Error::last_os_error()),
            _ => Ok(()),
        });
    }
}

/// `ottirid --profile P update`: move the profile to this build, whatever runs there now.
/// For a Host without a window. It also works in a session of that Host,
/// which ends with it: the work is done by a process that has left the session.
pub(super) fn update(root: &Path) -> i32 {
    match std::env::var(DETACHED).as_deref() {
        // The middle one ends at once, so that the last one is nobody's child.
        Ok("1") => return started(spawn("2", Stdio::inherit())),
        Ok("2") => {
            let moved = move_here(root);
            let (code, text) = match moved {
                Ok(text) => (0, text),
                Err(error) => (1, format!("ottirid: {error:#}")),
            };
            // The session that wanted to read this may be gone.
            let _ = writeln!(io::stdout(), "{text}");
            return code;
        }
        _ => {}
    }
    println!("Moving the Host of this profile to this build. Its sessions start again.");
    let mut child = match spawn("1", Stdio::piped()) {
        Ok(child) => child,
        Err(error) => return started(Err(error)),
    };
    let mut said = String::new();
    if let Some(mut out) = child.stdout.take() {
        let _ = out.read_to_string(&mut said);
    }
    let _ = child.wait();
    print!("{said}");
    i32::from(!said.starts_with("Done"))
}

fn started(child: io::Result<std::process::Child>) -> i32 {
    match child {
        Ok(_) => 0,
        Err(error) => {
            eprintln!("ottirid: cannot start the update: {error}");
            1
        }
    }
}

fn spawn(step: &str, output: Stdio) -> io::Result<std::process::Child> {
    let mut command = Command::new(std::env::current_exe()?);
    command
        .args(std::env::args_os().skip(1).collect::<Vec<OsString>>())
        .env(DETACHED, step)
        .stdin(Stdio::null())
        .stdout(output);
    detach(&mut command);
    command.spawn()
}

fn move_here(root: &Path) -> anyhow::Result<String> {
    use anyhow::Context;
    std::env::remove_var(DETACHED);
    let user = startup::shell_mode(root)?;
    if let Some(pid) = change::running_apart(root, user)? {
        // Not the environment of whoever typed this, which can be an agent.
        super::take_environment(pid)?;
    }
    let host = startup::sibling()?;
    let folder = host.parent().context("this program has no folder")?;
    let pair = change::pair(folder).context("other users can write to this build")?;
    change::change(root, user, &pair, change::Way::Upgrade)?;
    Ok(format!("Done. The Host runs {} now.", pair.build))
}
