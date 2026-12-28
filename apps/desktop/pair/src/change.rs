//! Which builds lie on this computer, and the move of a profile's Host to a newer one or back.
use crate::startup;
use anyhow::{Context, Result, bail, ensure};
use ottiri_protocol::build::{BuildId, scan_stamp};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::{fs::MetadataExt, process::CommandExt},
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// A Host in a Ring says goodbye to its Relay first, which can take 18 seconds.
const STOP: Duration = Duration::from_secs(40);

/// A Host and its window in one folder. A computer without a screen has no window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pair {
    pub folder: PathBuf,
    pub build: BuildId,
    pub window: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Builds {
    /// The pair this window belongs to.
    pub window: Option<BuildId>,
    pub host: Option<BuildId>,
    /// The newest pair on this computer, also when the Host runs it already.
    pub newest: Option<Pair>,
    /// The pair the Host was upgraded from, while it is still there.
    pub before: Option<Pair>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Way {
    Upgrade,
    Back,
}

/// Which build a program is. It is read, not run.
pub fn build_of(program: &Path) -> Option<BuildId> {
    scan_stamp(&fs::read(program).ok()?).ok()?
}

pub fn digest(program: &Path) -> Option<String> {
    let mut hash = Sha256::new();
    std::io::copy(&mut fs::File::open(program).ok()?, &mut hash).ok()?;
    Some(format!("{:x}", hash.finalize()))
}

fn state(root: &Path) -> Option<PathBuf> {
    Some(ottiri_profile::inspect(root).ok()?.xdg_state)
}

/// The digest of the Host this profile belongs to, as `ottirid` recorded it.
fn pinned(root: &Path) -> Option<String> {
    let pin = fs::read(state(root)?.join("host.build")).ok()?;
    let digest = pin.split(|&byte| byte == b'\n').nth(1)?;
    Some(std::str::from_utf8(digest).ok()?.to_owned())
}

/// The digest of the Host that the one with this digest was upgraded from.
fn upgraded_from(root: &Path, digest: &str) -> Option<String> {
    let record = fs::read(state(root)?.join(format!("host.upgrade.{digest}"))).ok()?;
    let record: serde_json::Value = serde_json::from_slice(&record).ok()?;
    Some(record.get("from")?.as_str()?.to_owned())
}

/// Whether the profile once left the build `old` on its way to `now`.
fn descends(root: &Path, now: &str, old: &str) -> bool {
    let mut at = now.to_owned();
    // An upgrade, a way back and another upgrade make a circle.
    for _ in 0..32 {
        match upgraded_from(root, &at) {
            Some(from) if from == old => return true,
            Some(from) => at = from,
            None => return false,
        }
    }
    false
}

/// Whether only this user, or the system, can have put `path` there.
fn trusted(path: &Path) -> bool {
    // SAFETY: geteuid takes no pointers and has no preconditions.
    let user = unsafe { libc::geteuid() };
    fs::metadata(path)
        .is_ok_and(|meta| (meta.uid() == user || meta.uid() == 0) && meta.mode() & 0o022 == 0)
}

pub fn pair(folder: &Path) -> Option<Pair> {
    let folder = folder.canonicalize().ok()?;
    let host = folder.join("ottirid");
    let program = folder.join("ottiri");
    let window = program.exists();
    (trusted(&folder) && trusted(&host) && (!window || trusted(&program))).then_some(())?;
    let build = build_of(&host)?;
    Some(Pair {
        folder,
        build,
        window,
    })
}

/// The pairs beside the one in `own`: its neighbours, or with one folder for each build, the
/// folder of the same name in the neighbours of that (`BUILD/linux-x86_64`).
fn beside(own: &Path) -> Vec<Pair> {
    let Some((above, name)) = own.parent().zip(own.file_name()) else {
        return Vec::new();
    };
    let folders = |at: &Path| fs::read_dir(at).into_iter().flatten().flatten();
    let near = folders(above).map(|entry| entry.path());
    let far = above.parent().into_iter().flat_map(folders);
    let far = far.map(|entry| entry.path()).filter(|path| path != above);
    near.chain(far.map(|path| path.join(name)))
        .filter_map(|folder| pair(&folder))
        .collect()
}

/// Whether `build` comes after `old`.
pub fn is_newer(build: &BuildId, old: &BuildId) -> bool {
    build.time > old.time && !build.same(old)
}

fn with_digest(pairs: &[Pair], digest: &str) -> Option<Pair> {
    let mut pairs = pairs.iter();
    let is = |pair: &&Pair| self::digest(&pair.folder.join("ottirid")).as_deref() == Some(digest);
    pairs.find(is).cloned()
}

/// Reads whole programs, so not on the window's thread.
pub fn look(root: &Path, user: bool) -> Builds {
    let own = startup::sibling().ok();
    let own = own.as_deref().and_then(Path::parent);
    let pinned = pinned(root);
    let from = pinned.as_deref().and_then(|now| upgraded_from(root, now));
    let pairs = own.map(|own| {
        let mut pairs = beside(own);
        // The window's own pair counts also when others could write to it.
        pairs.extend(build_of(&own.join("ottirid")).map(|build| Pair {
            folder: own.to_owned(),
            build,
            window: true,
        }));
        pairs
    });
    let pairs = pairs.unwrap_or_default();
    // The Host that runs, or the one that would.
    let running = startup::endpoint(root, user).ok();
    let running = running.and_then(|(pid, _)| build_of(Path::new(&format!("/proc/{pid}/exe"))));
    let host = running.or_else(|| Some(with_digest(&pairs, pinned.as_deref()?)?.build));
    Builds {
        window: own.and_then(|own| build_of(&own.join("ottirid"))),
        before: from.and_then(|from| with_digest(&pairs, &from)),
        // The last of several copies is the window's own.
        newest: pairs
            .into_iter()
            .filter(|pair| pair.window)
            .max_by_key(|pair| pair.build.time),
        host,
    }
}

/// The window that belongs to this profile when it is not this one: the profile was moved to
/// another build, and somebody still starts the old one. An error when only another build
/// can serve the profile and it is not here.
pub fn rightful(root: &Path, user: bool) -> Result<Option<PathBuf>> {
    let host = startup::sibling()?;
    let (Some(now), Some(mine)) = (pinned(root), digest(&host)) else {
        return Ok(None);
    };
    // Another window may look at a running Host. Only one that the profile left behind moves on.
    let runs = startup::endpoint(root, user).is_ok();
    if now == mine || (runs && !descends(root, &now, &mine)) {
        return Ok(None);
    }
    let found = host
        .parent()
        .and_then(|own| with_digest(&beside(own), &now))
        .filter(|pair| pair.window);
    if found.is_none() && !runs {
        bail!(
            "This profile belongs to another build (Host {}), which is not beside this one. \
             Start the window of that build",
            &now[..now.len().min(12)]
        );
    }
    Ok(found.map(|pair| pair.folder.join("ottiri")))
}

/// The Host that belongs to this profile when it is not this one: an update moved the profile
/// on, and whatever starts the Host still names the old program.
pub fn successor(root: &Path) -> Option<PathBuf> {
    let host = startup::sibling().ok()?;
    let (now, mine) = (pinned(root)?, digest(&host)?);
    if now == mine || !descends(root, &now, &mine) {
        return None;
    }
    Some(
        with_digest(&beside(host.parent()?), &now)?
            .folder
            .join("ottirid"),
    )
}

/// A process, held by a descriptor that no other process can take over.
struct Process(OwnedFd);

impl Process {
    fn open(pid: u32) -> Result<Self> {
        // SAFETY: pidfd_open takes two integers and returns a new descriptor or -1.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) };
        ensure!(fd >= 0, "the Host is gone");
        // SAFETY: the call just returned this descriptor and nothing else owns it.
        Ok(Self(unsafe { OwnedFd::from_raw_fd(fd as i32) }))
    }

    fn signal(&self, signal: i32) -> bool {
        // SAFETY: a valid pidfd, no signal info and no flags.
        let sent = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                self.0.as_raw_fd(),
                signal,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            )
        };
        sent == 0
    }

    /// Whether it ends within `wait`.
    fn ended(&self, wait: Duration) -> bool {
        let mut poll = libc::pollfd {
            fd: self.0.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd that lives through the call.
        unsafe { libc::poll(&mut poll, 1, wait.as_millis() as i32) == 1 }
    }
}

/// The running Host of this profile.
struct Running {
    pid: u32,
    process: Process,
    program: PathBuf,
}

impl Running {
    fn of(root: &Path, user: bool) -> Result<Self> {
        let (pid, _) = startup::endpoint(root, user)?;
        let process = Process::open(pid)?;
        let program = fs::read_link(format!("/proc/{pid}/exe"))?;
        // The number can have been given to another process before it was opened.
        ensure!(startup::endpoint(root, user)?.0 == pid, "the Host changed");
        ensure!(
            program.is_file(),
            "the program of the running Host is gone from {}",
            program.display()
        );
        Ok(Self {
            pid,
            process,
            program,
        })
    }

    /// Whether this program runs in one of its sessions, and would end with it. In the
    /// background of a shell its parent can be gone, but it stays in the shell's session.
    fn holds_us(&self) -> bool {
        // SAFETY: no pointers and no preconditions.
        let leader = unsafe { libc::getsid(0) } as u32;
        let left = !Path::new(&format!("/proc/{leader}")).exists();
        self.started(std::process::id())
            || self.started(leader)
            || (left && std::env::var_os("OTTIRI_TERMINAL_ID").is_some())
    }

    /// Whether the process descends from this Host.
    fn started(&self, mut pid: u32) -> bool {
        while pid > 1 && pid != self.pid {
            let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
            // The name of a process can hold anything, also brackets.
            let parent = stat
                .rsplit(')')
                .next()
                .and_then(|rest| rest.split_whitespace().nth(1));
            pid = parent.and_then(|pid| pid.parse().ok()).unwrap_or(0);
        }
        pid == self.pid
    }

    /// Ask it to stop, as a logout does. It ends its sessions and keeps their records.
    fn stop(&self) -> Result<()> {
        ensure!(
            self.process.signal(libc::SIGTERM),
            "Nothing was changed: the Host cannot be stopped"
        );
        ensure!(
            self.process.ended(STOP),
            "The Host is still stopping. Close this window and open it again later"
        );
        Ok(())
    }
}

/// Run a command of a Host program and return what it said when it failed.
fn run(program: &Path, args: &[&str], root: Option<&Path>, other: Option<&Path>) -> Result<()> {
    let mut command = Command::new(program);
    if let Some(root) = root {
        command.arg("--profile").arg(root);
    }
    let output = command
        .args(args)
        .args(other)
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("starting {}", program.display()))?;
    if !output.status.success() {
        let text = String::from_utf8_lossy(&output.stderr);
        let text = text.trim().trim_start_matches("ottirid: ");
        bail!("{}", if text.is_empty() { "it failed" } else { text });
    }
    Ok(())
}

/// Move the profile's Host to `pair`. When this fails, the old Host runs again. Its sessions
/// are started again in both cases.
pub fn change(root: &Path, user: bool, pair: &Pair, way: Way) -> Result<()> {
    let (host, window) = (pair.folder.join("ottirid"), pair.folder.join("ottiri"));
    // What cannot even start must not cost a running session.
    if pair.window {
        run(&window, &["--help"], None, None)
            .context("Nothing was changed: the other window does not start")?;
    }
    ensure!(
        build_of(&host).as_ref() == Some(&pair.build),
        "Nothing was changed: the other Host was replaced meanwhile"
    );
    let target = digest(&host).context("Nothing was changed: the other Host cannot be read")?;
    let now = pinned(root).context("Nothing was changed: the profile names no build")?;
    if now == target {
        // Another window was faster.
        return startup::ensure_host_of(root, user, host);
    }
    ensure!(
        way == Way::Upgrade || upgraded_from(root, &now) == Some(target),
        "Nothing was changed: the profile was not upgraded from that build"
    );
    let old = match Running::of(root, user) {
        Ok(running) => {
            ensure!(
                !running.holds_us(),
                "Nothing was changed: this runs inside a session of the Host that has to stop. \
                 Start it outside of Ottiri"
            );
            running.stop()?;
            running.program
        }
        // No Host runs, or none that can be stopped: then the commands below refuse.
        Err(why) => {
            let own = startup::sibling()?;
            let mut near = own.parent().map(beside).unwrap_or_default();
            near.push(pair.clone());
            let found = with_digest(&near, &now);
            let found = found.with_context(|| format!("Nothing was changed: {why:#}"))?;
            found.folder.join("ottirid")
        }
    };
    // Always the newer of both programs moves the profile, in either direction.
    let upgrade = |to: &Path, from: &Path| run(to, &["upgrade", "--from"], Some(root), Some(from));
    let rollback = |from: &Path, to: &Path| run(from, &["rollback", "--to"], Some(root), Some(to));
    let old = old.as_path();
    let again = |error: anyhow::Error| match startup::ensure_host_of(root, user, old.to_owned()) {
        Ok(()) => error.context("The build from before runs again"),
        Err(stuck) => error.context(format!("The build from before does not start: {stuck:#}")),
    };
    match way {
        Way::Upgrade => upgrade(&host, old),
        Way::Back => rollback(old, &host),
    }
    .map_err(again)?;
    let Err(error) = startup::ensure_host_of(root, user, host.clone()) else {
        return Ok(());
    };
    let undone = match way {
        Way::Upgrade => rollback(&host, old),
        Way::Back => upgrade(old, &host),
    };
    Err(match undone {
        Ok(()) => again(error),
        Err(stuck) => error.context(format!("The change cannot be undone: {stuck:#}")),
    })
}

/// Why the last update that somebody asked for from elsewhere was undone.
const FAILED: &str = "host.update-failed";

pub fn note_failure(root: &Path, reason: Option<&str>) {
    let Some(state) = state(root) else { return };
    let file = state.join(FAILED);
    let kept = match reason {
        Some(reason) => fs::write(&file, reason),
        None => fs::remove_file(&file),
    };
    if let Err(error) = kept
        && error.kind() != std::io::ErrorKind::NotFound
    {
        eprintln!("ottirid: cannot note the result of the update: {error}");
    }
}

pub fn last_failure(root: &Path) -> Option<String> {
    let text = fs::read_to_string(state(root)?.join(FAILED)).ok()?;
    Some(text.chars().take(500).collect())
}

/// An update that nobody has accepted yet: the Host at `from` goes on as the one at `to`.
///
/// It is on disk from before the change until [`watch`] saw the new Host work, so that no
/// crash, reboot or service manager can make a build permanent that does not come up. The
/// watcher holds a lock on it. Whoever finds it without that lock goes back ([`settle`]).
#[derive(Serialize, Deserialize)]
struct Trial {
    from: PathBuf,
    to: PathBuf,
    /// The Host was connected to its Ring, so the new one has to get there too.
    ring: bool,
}

const TRIAL: &str = "host.trial";
/// Written by the Host on trial when it is connected to its Ring.
const CONNECTED: &str = "host.trial-connected";

/// How long a new Host may take until it answers.
const ANSWER: Duration = Duration::from_secs(60);
/// How long it may take after that to reach its Ring again.
const RING: Duration = Duration::from_secs(120);
/// How long it has to stay after that.
const STAY: Duration = Duration::from_secs(2);

fn remove(file: &Path) {
    if let Err(error) = fs::remove_file(file)
        && error.kind() != io::ErrorKind::NotFound
    {
        eprintln!("ottirid: cannot remove {}: {error}", file.display());
    }
}

pub fn begin_trial(root: &Path, from: &Path, to: &Path, ring: bool) -> Result<()> {
    let state = state(root).context("the profile cannot be read")?;
    remove(&state.join(CONNECTED));
    let trial = Trial {
        from: from.to_owned(),
        to: to.to_owned(),
        ring,
    };
    let part = state.join(format!("{TRIAL}.part"));
    let mut file = fs::File::create(&part)?;
    file.write_all(&serde_json::to_vec(&trial)?)?;
    file.sync_all()?;
    fs::rename(&part, state.join(TRIAL))?;
    fs::File::open(&state)?.sync_all()?;
    Ok(())
}

/// Nothing is on trial any more: it was accepted or undone, or somebody stopped the Host.
pub fn end_trial(root: &Path) {
    let Some(state) = state(root) else { return };
    remove(&state.join(TRIAL));
    remove(&state.join(CONNECTED));
}

/// Whether the Host on trial still has to report that it reached its Ring.
pub fn must_connect(root: &Path) -> bool {
    let read = || fs::read(state(root)?.join(TRIAL)).ok();
    read()
        .and_then(|text| serde_json::from_slice::<Trial>(&text).ok())
        .is_some_and(|trial| trial.ring)
}

pub fn connected(root: &Path) {
    let written = state(root).map(|state| fs::write(state.join(CONNECTED), ""));
    if let Some(Err(error)) = written {
        eprintln!("ottirid: cannot report the connection to the Ring: {error}");
    }
}

/// Take the trial, if there is one, once nobody else holds it. The lock ends with the file.
fn hold(root: &Path, wait: Duration) -> Result<Option<(fs::File, Trial)>> {
    let path = state(root)
        .context("the profile cannot be read")?
        .join(TRIAL);
    let mut file = match fs::File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let until = Instant::now() + wait;
    loop {
        match file.try_lock() {
            Ok(()) => break,
            Err(fs::TryLockError::WouldBlock) if Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(error) => bail!("another program holds the update on trial: {error}"),
        }
    }
    // Whoever held it may have ended it meanwhile.
    let same = fs::metadata(&path).is_ok_and(|now| {
        file.metadata()
            .is_ok_and(|held| (held.dev(), held.ino()) == (now.dev(), now.ino()))
    });
    if !same {
        return Ok(None);
    }
    let mut text = Vec::new();
    file.read_to_end(&mut text)?;
    Ok(Some((file, serde_json::from_slice(&text)?)))
}

/// Move the profile back to the build from before, and note why.
fn undo(root: &Path, trial: &Trial, why: &str) -> Result<()> {
    eprintln!("ottirid: going back to {}: {why}", trial.from.display());
    // The new one may have ended before it moved the profile.
    let undone = match pinned(root) == digest(&trial.from) {
        true => Ok(()),
        false => run(
            &trial.to,
            &["rollback", "--to"],
            Some(root),
            Some(&trial.from),
        ),
    };
    let said = format!("The new build does not work here: {why}. ");
    let note = match &undone {
        Ok(()) => said + "The one from before runs again",
        Err(error) => said + &format!("Going back failed: {error:#}"),
    };
    note_failure(root, Some(&note));
    end_trial(root);
    undone
}

/// Before a Host serves: an update that nobody accepted and nobody watches is undone. That
/// is so after a crash or a reboot in the middle of it. Returns the Host to start instead.
pub fn settle(root: &Path) -> Option<PathBuf> {
    // A profile that is not there yet has nothing on trial. What else may be wrong with it,
    // the start itself says.
    state(root)?;
    // Longer than a watcher takes for everything it does.
    let found = hold(root, ANSWER + RING + STOP + STOP);
    let (_lock, trial) = match found {
        Ok(found) => found?,
        Err(error) => {
            eprintln!("ottirid: cannot read the update on trial: {error:#}");
            return None;
        }
    };
    let now = pinned(root);
    if now != digest(&trial.to) && now != digest(&trial.from) {
        // The profile was moved on by hand.
        end_trial(root);
        return None;
    }
    match undo(root, &trial, "it was interrupted while it started") {
        Ok(()) => Some(trial.from),
        Err(error) => {
            eprintln!("ottirid: {error:#}");
            None
        }
    }
}

/// Watch the Host with this process ID become the new one. This is the program from before,
/// which is known to work. When the new one does not come up, stop it, move the profile
/// back and start this one again. `ready` is called once nothing can be missed any more.
pub fn watch(root: &Path, user: bool, pid: u32, ready: impl FnOnce()) -> Result<()> {
    let process = Process::open(pid)?;
    let held = hold(root, Duration::ZERO)?;
    let (lock, trial) = held.context("no update is on trial")?;
    ready();
    let state = state(root).context("the profile cannot be read")?;
    let mut until = Instant::now() + ANSWER;
    let mut answered = false;
    let why = loop {
        if process.ended(Duration::from_millis(100)) {
            break "it ended while it started";
        }
        if !answered
            && startup::endpoint(root, user).is_ok_and(|(found, _)| found == pid)
            && startup::connect_until(root, user, until.min(Instant::now() + STAY)).is_ok()
        {
            answered = true;
            until = Instant::now() + RING;
        }
        if answered && (!trial.ring || state.join(CONNECTED).exists()) {
            if !process.ended(STAY) {
                end_trial(root);
                return Ok(());
            }
            break "it ended right after it started";
        }
        if Instant::now() > until {
            break match answered {
                true => "it did not reach the Ring again",
                false => "it did not answer",
            };
        }
    };
    // Somebody stopped it, which is no failure.
    if !state.join(TRIAL).exists() {
        return Ok(());
    }
    if !process.ended(Duration::ZERO) {
        process.signal(libc::SIGTERM);
        if !process.ended(STOP) {
            process.signal(libc::SIGKILL);
            process.ended(STOP);
        }
    }
    let undone = undo(root, &trial, why);
    drop(lock);
    // When there is no way back, the new one is still better than none.
    let host = match &undone {
        Ok(()) => trial.from,
        Err(_) => trial.to,
    };
    startup::ensure_host_of(root, user, host)?;
    undone
}

/// The service of the service manager that the process belongs to, if any. It ends all of
/// its processes together.
fn service(pid: &str) -> Option<String> {
    let groups = fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    let group = groups.lines().find_map(|line| line.strip_prefix("0::"))?;
    let name = group.rsplit('/').next()?;
    name.ends_with(".service").then(|| name.to_owned())
}

/// The running Host of the profile. An error when this program would end together with it.
pub fn running_apart(root: &Path, user: bool) -> Result<Option<u32>> {
    let Ok((pid, _)) = startup::endpoint(root, user) else {
        return Ok(None);
    };
    if let Some(service) = service(&pid.to_string())
        && Some(&service) == self::service("self").as_ref()
    {
        bail!(
            "Nothing was changed: the Host belongs to the service {service}, which would end \
             this command with it. Put `systemd-run --user --scope` before the command"
        );
    }
    Ok(Some(pid))
}

/// Replace this program by the window at `window`. Returns only when that fails.
pub fn reopen(root: &Path, user: bool, window: &Path) -> anyhow::Error {
    let mut command = Command::new(window);
    if user {
        command.arg("--user-shell-env");
    }
    command.arg("--profile").arg(root).exec().into()
}

#[cfg(test)]
#[path = "change_properties.rs"]
mod properties;

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    use uuid::Uuid;

    fn build(commit: char, time: u64) -> BuildId {
        BuildId {
            commit: commit.to_string().repeat(12),
            dirty: None,
            time,
        }
    }

    #[test]
    fn neighbours_are_found_in_both_layouts_and_only_trusted_pairs_count() {
        let root = std::env::temp_dir().join(format!("ottiri-pairs-{}", Uuid::new_v4()));
        let put = |folder: &str, commit: char, time: u64, mode: u32| {
            let folder = root.join(folder);
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&folder)
                .unwrap();
            let stamp = format!(
                "..@@OTTIRI-BUILD-V1:{}:{time}@@..",
                commit.to_string().repeat(12)
            );
            for name in ["ottiri", "ottirid"] {
                fs::write(folder.join(name), &stamp).unwrap();
                fs::set_permissions(folder.join(name), fs::Permissions::from_mode(mode)).unwrap();
            }
            folder
        };
        let own = put("a/linux", 'a', 10, 0o755);
        put("b/linux", 'b', 30, 0o755);
        put("c/linux", 'c', 90, 0o777);
        put("a/other", 'd', 20, 0o755);
        fs::create_dir_all(root.join("e/linux")).unwrap();
        let mut found: Vec<_> = beside(&own)
            .into_iter()
            .map(|pair| pair.build.time)
            .collect();
        found.sort();
        assert_eq!(found, [10, 20, 30]);
        assert!(is_newer(&build('b', 30), &build('a', 10)));
        assert!(!is_newer(&build('b', 30), &build('b', 20)), "the same");
        assert!(!is_newer(&build('b', 30), &build('f', 40)), "an older one");
        fs::remove_dir_all(root).unwrap();
    }
}
