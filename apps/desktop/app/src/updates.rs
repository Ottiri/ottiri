//! Which computers run an older Ottiri than there is, and bringing them the newest build.
//!
//! The newest one is what ottiri.com offers, or a build that somebody put beside this one,
//! whichever is later. This computer downloads it itself. So does another Host; when that one
//! cannot reach the server, this window sends it the build over the connection it has.
use crate::{hosts::Reader, user_shell_env};
use anyhow::{Context, Result, anyhow, bail};
use base64::{Engine, prelude::BASE64_STANDARD};
use ottiri_hostlink::errors::HostErrorCode;
use ottiri_pair::{
    PLATFORM,
    change::{self, Builds, Pair, is_newer},
    feed::{Feed, Release},
    place::{self, Part, Place, describe},
    startup,
};
pub use ottiri_protocol::build::day;
use ottiri_protocol::{build::BuildId, cap::HOST_PLATFORM};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs::{File, TryLockError},
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    thread::sleep,
    time::{Duration, Instant},
};

/// A piece of a program on its way to another Host. Sessions share the connection.
const PIECE: usize = 256 * 1024;
/// Longer than a Host takes to come back, also with the build from before.
const RETURN: Duration = Duration::from_secs(300);

#[derive(Clone, Debug, PartialEq)]
pub struct Newest {
    pub build: BuildId,
    /// Its number. A build that somebody put here by hand does not say it.
    pub version: Option<String>,
    /// As ottiri.com describes it, when it is the one offered there.
    release: Option<Release>,
    /// Where it lies on this computer.
    pub folder: Option<PathBuf>,
}

impl Newest {
    #[cfg(test)]
    pub fn lying_in(folder: &str) -> Self {
        Self {
            build: BuildId {
                commit: "a".repeat(12),
                dirty: None,
                time: 1,
            },
            version: None,
            release: None,
            folder: Some(folder.into()),
        }
    }

    /// Whether a Host with these capabilities can have it: ottiri.com has each version for
    /// every kind of computer, a build that lies here is only for its own kind.
    pub fn fits(&self, capabilities: &[String]) -> bool {
        let kind = capabilities
            .iter()
            .find_map(|it| it.strip_prefix(HOST_PLATFORM));
        // One that does not say it is from before 0.3.19, which was for this one alone.
        self.release.is_some() || kind.unwrap_or("linux-x86_64") == PLATFORM
    }
}

/// What came of asking the server.
#[derive(Clone, Debug, Default)]
pub enum Asked {
    /// This build has no address for updates.
    #[default]
    Nobody,
    Answered,
    Failed(String),
}

#[derive(Clone, Debug, Default)]
pub struct Found {
    pub builds: Builds,
    pub newest: Option<Newest>,
    pub asked: Asked,
}

fn newest(local: Option<Pair>, release: Option<Release>) -> Option<Newest> {
    let local = local.map(|pair| Newest {
        build: pair.build,
        version: None,
        release: None,
        folder: Some(pair.folder),
    });
    let Some(release) = release else { return local };
    let build = release.build();
    let folder = match local {
        Some(local) if is_newer(&local.build, &build) => return Some(local),
        Some(local) if local.build.same(&build) => local.folder,
        _ => None,
    };
    Some(Newest {
        build,
        version: release.version(),
        release: Some(release),
        folder,
    })
}

/// Reads whole programs and asks the server, so not on the window's thread. `known`: what the
/// last look found. Without an answer now, what the server offered then still counts.
pub fn look(root: &Path, known: Option<Newest>) -> Found {
    let builds = change::look(root, user_shell_env());
    let (release, asked) = match Feed::new() {
        Ok(None) => (None, Asked::Nobody),
        Err(error) => (None, Asked::Failed(error)),
        Ok(Some(feed)) => match feed.latest() {
            Ok(release) => (Some(release), Asked::Answered),
            Err(error) => (known.and_then(|it| it.release), Asked::Failed(error)),
        },
    };
    Found {
        newest: newest(builds.newest.clone(), release),
        builds,
        asked,
    }
}

fn percent(done: u64, whole: u64) -> u64 {
    (done * 100).checked_div(whole).unwrap_or(0).min(100)
}

/// The download that runs in this process, and whether the window is closing.
static UNFINISHED: Mutex<(Option<Arc<Part>>, bool)> = Mutex::new((None, false));

/// The window closes. A download ends with it, and what it wrote so far goes.
pub fn abandon() {
    let mut unfinished = UNFINISHED.lock().unwrap_or_else(PoisonError::into_inner);
    unfinished.1 = true;
    if let Some(part) = unfinished.0.take() {
        part.remove();
    }
}

/// A build on this computer.
pub struct Here {
    pub folder: PathBuf,
    /// Another window of this profile downloaded it while this one waited.
    pub by_other: bool,
}

/// The folder of `newest` on this computer. Downloads it when it is not here yet.
pub fn fetch_here(root: &Path, newest: &Newest, say: &dyn Fn(String)) -> Result<Here> {
    /// What this process downloaded last.
    static FETCHED: Mutex<Option<BuildId>> = Mutex::new(None);
    let fetched = || FETCHED.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(folder) = newest.folder.as_ref().filter(|it| it.exists()) {
        return Ok(Here {
            folder: folder.clone(),
            by_other: false,
        });
    }
    let own = ottiri_platform::files::canonical(startup::sibling()?)?;
    let own = own.parent().context("this program has no folder")?;
    // Several computers may need it from here at once, and another window may download it too.
    // One download is enough.
    say("Downloading…".into());
    let lock = ottiri_profile::inspect(root)?.xdg_state;
    let lock = File::create(lock.join("window.download"))?;
    let mut waited = false;
    while let Err(error) = lock.try_lock() {
        match error {
            TryLockError::WouldBlock => waited = true,
            TryLockError::Error(error) => return Err(error.into()),
        }
        sleep(Duration::from_millis(300));
    }
    if let Some(folder) = place::placed(own, &newest.build) {
        let mine = fetched().as_ref().is_some_and(|it| it.same(&newest.build));
        return Ok(Here {
            folder,
            by_other: waited && !mine,
        });
    }
    let release = newest.release.as_ref().context("the new build is gone")?;
    let folder = place::folder_of(own, &newest.build).map_err(anyhow::Error::msg)?;
    if change::pair(&folder).is_none() && place::damaged(&folder, &release.programs) {
        return Err(damaged(&folder));
    }
    let feed = Feed::new().map_err(anyhow::Error::msg)?;
    let feed = feed.context("this build has no address for updates")?;
    let mut place =
        Place::begin(own, &newest.build, &release.programs).map_err(anyhow::Error::msg)?;
    let part = place.part();
    {
        let mut unfinished = UNFINISHED.lock().unwrap_or_else(PoisonError::into_inner);
        if unfinished.1 {
            bail!("Ottiri was closed");
        }
        unfinished.0 = Some(part.clone());
    }
    let whole = place.wanted().iter().map(|program| program.size).sum();
    let mut said = u64::MAX;
    feed.fetch(release, &mut place, |done| {
        let now = percent(done, whole);
        if now != said {
            said = now;
            say(format!("Downloading {now}%"));
        }
        !part.is_over()
    })
    .map_err(anyhow::Error::msg)?;
    let folder = place.finish().map_err(anyhow::Error::msg)?;
    *fetched() = Some(newest.build.clone());
    Ok(Here {
        folder,
        by_other: false,
    })
}

/// Nothing deletes it by itself: it could be anybody's.
fn damaged(folder: &Path) -> anyhow::Error {
    match place::whole(folder) {
        Some(whole) => anyhow!(
            "The downloaded build is damaged. Delete this folder to download it again: {}",
            whole.display()
        ),
        None => anyhow!(
            "The downloaded build is damaged. Other files lie beside it, so delete only the \
             programs of Ottiri there to download it again: {}",
            folder.display()
        ),
    }
}

/// Move this computer to the build in `folder`. Returns the window to open. The Host starts
/// again.
pub fn change_here(root: &Path, newest: &Newest, folder: &Path) -> Result<PathBuf> {
    // It may have waited here for days.
    let pair = change::pair(folder).filter(|pair| pair.window && pair.build.same(&newest.build));
    let changed = match &pair {
        Some(pair) => change::change(root, user_shell_env(), pair, change::Way::Upgrade),
        None => Err(anyhow!(
            "Nothing was changed: the new build is gone or was changed meanwhile"
        )),
    };
    changed.map_err(|error| {
        let unusable = pair.is_none() || error.is::<change::Unusable>();
        let release = newest.release.as_ref().filter(|_| unusable);
        match release.is_some_and(|it| place::damaged(folder, &it.programs)) {
            true => damaged(folder),
            false => error,
        }
    })?;
    Ok(folder.join(ottiri_pair::WINDOW))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Info {
    platform: String,
    window: bool,
    state: State,
    last_failure: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "is", rename_all = "lowercase")]
enum State {
    Idle,
    Fetching { done: u64, total: u64 },
    Receiving,
    Ready { build: BuildId },
    Failed { why: String },
}

fn ask<T: serde::de::DeserializeOwned>(host: &Reader, what: &str, with: Value) -> Result<T> {
    host.ask(&format!("host_update_{what}"), with)
        .map_err(anyhow::Error::msg)
}

/// Let the Host download the build itself.
fn fetch_there(host: &Reader, build: &BuildId, say: &dyn Fn(String)) -> Result<()> {
    ask::<Value>(host, "fetch", json!({ "build": build }))?;
    loop {
        match ask::<Info>(host, "info", json!({}))?.state {
            State::Fetching { done, total } => {
                say(format!("Downloading there… {}%", percent(done, total)));
            }
            State::Ready { build: ready } if ready.same(build) => return Ok(()),
            State::Failed { why } => bail!(why),
            _ => bail!("another window updates this Host now"),
        }
        sleep(Duration::from_secs(1));
    }
}

/// Send the Host the build that lies in `folder`.
fn send(
    host: &Reader,
    build: &BuildId,
    folder: &Path,
    window: bool,
    say: &dyn Fn(String),
) -> Result<()> {
    #[derive(Deserialize)]
    struct Begun {
        wanted: Vec<String>,
    }
    let programs = describe(folder, window)?;
    let announced = json!({ "build": build, "programs": programs });
    let begun: Begun = ask(host, "begin", announced)?;
    let wanted = |name: &str| begun.wanted.iter().any(|it| it == name);
    let programs = programs.iter().filter(|program| wanted(&program.name));
    let whole = programs.clone().map(|program| program.size).sum();
    let (mut sent, mut said) = (0, u64::MAX);
    let mut piece = vec![0; PIECE];
    for program in programs {
        let mut file = File::open(folder.join(&program.name))?;
        let mut offset = 0;
        while offset < program.size {
            let read = file.read(&mut piece)?;
            if read == 0 {
                bail!("the build here was changed meanwhile");
            }
            let data = BASE64_STANDARD.encode(&piece[..read]);
            let put = json!({ "name": program.name, "offset": offset, "data": data });
            ask::<Value>(host, "put", put)?;
            offset += read as u64;
            sent += read as u64;
            let now = percent(sent, whole);
            if now != said {
                said = now;
                say(format!("Sending… {now}%"));
            }
        }
    }
    say("Checking…".into());
    ask::<Value>(host, "end", json!({}))?;
    Ok(())
}

const NOTHING_THERE: &str = "Nothing was changed there";

/// Bring `newest` to another Host, which goes on with the build it runs.
pub fn bring_there(
    root: &Path,
    host: &Reader,
    newest: &Newest,
    say: &dyn Fn(String),
) -> Result<()> {
    let nothing = NOTHING_THERE;
    let build = &newest.build;
    say("Asking…".into());
    let info: Info = ask(host, "info", json!({})).context(nothing)?;
    let ready = matches!(&info.state, State::Ready { build: ready } if ready.same(build));
    if !ready {
        let fetched = match newest.release {
            Some(_) => fetch_there(host, build, say),
            None => Err(anyhow!("ottiri.com does not offer this build")),
        };
        if let Err(why) = fetched {
            if info.platform != PLATFORM {
                return Err(why.context("Nothing was changed there, and this computer has no build for that kind of computer"));
            }
            let sent = fetch_here(root, newest, say)
                .and_then(|here| send(host, build, &here.folder, info.window, say));
            // Why the shorter way failed matters only when this one did too.
            sent.with_context(|| {
                format!("{nothing}. It could not get the build itself ({why:#})")
            })?;
        }
    }
    Ok(())
}

/// Move another Host to the build that it has ready. Its sessions start again.
pub fn restart_there(host: &Reader, build: &BuildId, say: &dyn Fn(String)) -> Result<()> {
    say("Restarting…".into());
    let link = host.link().0;
    // Without an answer it may have begun: only the Host itself can say no.
    if let Err(error) = host.command("host_update_apply", json!({ "build": build }))
        && error.code == HostErrorCode::Remote
    {
        return Err(anyhow!(error.message).context(NOTHING_THERE));
    }
    let until = Instant::now() + RETURN;
    while Instant::now() < until {
        sleep(Duration::from_secs(1));
        let (now, runs) = host.link();
        let Some(runs) = runs.filter(|_| now != link) else {
            continue;
        };
        if runs.same(build) {
            return Ok(());
        }
        // The old one again. It says why once the new one was given up.
        if let Ok(Info {
            last_failure: Some(why),
            ..
        }) = ask(host, "info", json!({}))
        {
            bail!(why);
        }
    }
    bail!("It did not come back yet. Look at that computer when it stays offline");
}

/// A build as people tell them apart: its number, or without one its day and its commit.
pub fn name(build: Option<&BuildId>, version: Option<&str>) -> String {
    match (version, build) {
        (Some(version), _) => version.into(),
        (None, Some(build)) => build.name(),
        (None, None) => "unknown".into(),
    }
}

/// The build that runs and the one that can take its place.
pub fn from_to(now: (Option<&BuildId>, Option<&str>), newest: (&BuildId, Option<&str>)) -> String {
    // Two builds with one number differ only in their day and commit.
    let same = now.1.is_some() && now.1 == newest.1;
    let (now, to) = match same {
        true => (name(now.0, None), name(Some(newest.0), None)),
        false => (name(now.0, now.1), name(Some(newest.0), newest.1)),
    };
    format!("{now} → {to}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(commit: char, time: u64) -> BuildId {
        BuildId {
            commit: commit.to_string().repeat(12),
            dirty: None,
            time,
        }
    }

    #[test]
    fn an_update_names_the_numbers_or_else_the_builds() {
        let (old, new) = (build('a', 1_798_300_000), build('b', 1_798_400_000));
        let say = |now, to| from_to((Some(&old), now), (&new, to));
        assert_eq!(say(Some("0.3.13"), Some("0.3.14")), "0.3.13 → 0.3.14");
        // One laid here by hand has no number, and one with the same number is another build.
        assert_eq!(
            say(Some("0.3.13"), None),
            format!("0.3.13 → {}", new.name())
        );
        let both = format!("{} → {}", old.name(), new.name());
        assert_eq!(say(Some("0.3.13"), Some("0.3.13")), both);
        assert_eq!(name(None, None), "unknown");
    }

    #[test]
    fn the_later_build_counts_wherever_it_is() {
        let pair = |commit, time| {
            Some(Pair {
                folder: "/here".into(),
                build: build(commit, time),
                window: true,
            })
        };
        let release = |commit: char, time| {
            Some(Release {
                product: "ottiri".into(),
                platform: PLATFORM.into(),
                commit: commit.to_string().repeat(12),
                time,
                version: None,
                programs: Vec::new(),
            })
        };
        let pick = |local, offered| {
            let it = newest(local, offered).unwrap();
            (it.build.time, it.release.is_some(), it.folder.is_some())
        };
        assert_eq!(pick(pair('a', 1), None), (1, false, true));
        assert_eq!(pick(pair('a', 1), release('b', 2)), (2, true, false));
        assert_eq!(pick(pair('a', 3), release('b', 2)), (3, false, true));
        assert_eq!(pick(pair('a', 2), release('a', 2)), (2, true, true));
        assert!(newest(None, None).is_none());
    }

    #[test]
    fn a_build_that_lies_here_is_only_for_the_same_kind_of_computer() {
        let mut newest = Newest {
            build: build('a', 1),
            version: None,
            release: None,
            folder: Some("/here".into()),
        };
        let says = |kind: &str| vec!["ring".into(), format!("{HOST_PLATFORM}{kind}")];
        assert!(newest.fits(&says(PLATFORM)));
        assert!(!newest.fits(&says("other-x86_64")));
        assert_eq!(newest.fits(&[]), PLATFORM == "linux-x86_64");
        newest.release = Some(Release {
            product: "ottiri".into(),
            platform: PLATFORM.into(),
            commit: "a".repeat(12),
            time: 1,
            version: None,
            programs: Vec::new(),
        });
        assert!(newest.fits(&says("other-x86_64")));
    }

    #[test]
    fn a_build_is_named_by_its_day() {
        assert_eq!(
            name(Some(&build('a', 0)), None),
            "1970-01-01 · aaaaaaaaaaaa"
        );
        assert!(name(Some(&build('a', 1_709_164_800)), None).starts_with("2024-02-29"));
        assert!(name(Some(&build('a', 1_798_147_745)), None).starts_with("2026-12-24"));
    }
}
