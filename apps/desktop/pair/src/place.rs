//! Put a build beside the running one. The running one stays, as the way back.
//!
//! The programs are written to a hidden folder that only this user can open, and checked:
//! size, SHA-256, the build they say they are, and whether the Host runs here. Only then does
//! the folder get its name. Nothing is started or changed by this.
use crate::{
    HOST, PROGRAMS, WINDOW, app,
    change::{build_of, digest, pair, said_by},
    feed::{PROGRAM_MAX, Program},
};
use ottiri_platform::files::{self, Open};
use ottiri_protocol::build::BuildId;
use sha2::{Digest, Sha256};
use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, SystemTime},
};
use uuid::Uuid;

pub(crate) const PART: &str = ".ottiri-part-";
/// A hidden folder this old belongs to a download that nobody continues.
const STALE: Duration = Duration::from_secs(24 * 3600);

struct Written {
    program: Program,
    file: File,
    at: u64,
    hash: Sha256,
}

/// The hidden folder of a build that is not whole yet.
pub struct Part {
    folder: PathBuf,
    /// It was removed, or it is a build now.
    over: Mutex<bool>,
}

impl Part {
    /// Give the unfinished build up, also from another thread than the one that writes it. A
    /// build that has its name already stays.
    pub fn remove(&self) {
        let mut over = self.over.lock().unwrap_or_else(PoisonError::into_inner);
        if !std::mem::replace(&mut *over, true) {
            let _ = fs::remove_dir_all(&self.folder);
        }
    }

    pub fn is_over(&self) -> bool {
        *self.over.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Give the folder its name, unless it was given up.
    fn rename(&self, target: &Path) -> io::Result<()> {
        let mut over = self.over.lock().unwrap_or_else(PoisonError::into_inner);
        if *over {
            return Err(io::Error::other("the download was stopped"));
        }
        fs::rename(&self.folder, target)?;
        *over = true;
        Ok(())
    }
}

pub struct Place {
    part: Arc<Part>,
    /// The folder that gets its name at the end, and the one of its programs: the same but in
    /// an app.
    target: PathBuf,
    app: bool,
    build: BuildId,
    programs: Vec<Written>,
}

fn hex(text: &str, length: usize) -> bool {
    text.len() == length && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Whether a description from elsewhere can name a build. Its parts become file names.
pub fn check(build: &BuildId, programs: &[Program]) -> Result<(), String> {
    let known = |program: &Program| {
        PROGRAMS.contains(&program.name.as_str())
            && (1..=PROGRAM_MAX).contains(&program.size)
            && hex(&program.sha256, 64)
    };
    let twice = |at: usize| programs[..at].iter().any(|it| it.name == programs[at].name);
    if !hex(&build.commit, 12)
        || build.dirty.as_ref().is_some_and(|dirty| !hex(dirty, 12))
        || !programs.iter().all(known)
        || (0..programs.len()).any(twice)
        || !programs.iter().any(|program| program.name == HOST)
    {
        return Err("the new build is not described correctly".into());
    }
    Ok(())
}

/// Where a build goes that is put beside the one in `own`. `BUILD/linux-x86_64` gets a
/// neighbour of the same form.
fn beside(own: &Path, build: &BuildId) -> Result<PathBuf, String> {
    let nowhere = || "the folder of the running build has no folder above it".to_owned();
    let name = match &build.dirty {
        Some(dirty) => format!("{}-{dirty}", build.commit),
        None => build.commit.clone(),
    };
    if app::around(own).is_some() {
        let builds = app::builds().ok_or("there is no home folder for the new build")?;
        return Ok(builds.join(name));
    }
    let above = own.parent().ok_or_else(nowhere)?;
    let commit = build_of(&own.join(HOST)).map(|build| build.commit);
    let nested = above
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| commit.is_some_and(|commit| name.starts_with(&commit)));
    Ok(match (nested, above.parent(), own.file_name()) {
        (true, Some(all), Some(platform)) => all.join(name).join(platform),
        _ => above.join(name),
    })
}

/// Where the programs of `build` lie when it is beside the one in `own`.
pub fn folder_of(own: &Path, build: &BuildId) -> Result<PathBuf, String> {
    let target = beside(own, build)?;
    Ok(match app::around(own) {
        Some(_) => app::programs(&target),
        None => target,
    })
}

/// The folder of `build` when it lies beside the one in `own` already, with a window.
pub fn placed(own: &Path, build: &BuildId) -> Option<PathBuf> {
    let found = pair(&folder_of(own, build).ok()?)?;
    (found.window && found.build.same(build)).then_some(found.folder)
}

/// Whether a program in `folder` is not as it was published.
pub fn damaged(folder: &Path, programs: &[Program]) -> bool {
    programs.iter().any(|program| {
        let path = folder.join(app::place(&program.name));
        path.is_file() && digest(&path).as_deref() != Some(&*program.sha256)
    })
}

/// What a person can delete to be rid of the build whose programs lie in `folder`, and of
/// nothing else. Nothing when other files lie there too.
pub fn whole(folder: &Path) -> Option<&Path> {
    whole_in(folder, app::builds().as_deref())
}

fn whole_in<'a>(folder: &'a Path, builds: Option<&Path>) -> Option<&'a Path> {
    let only = |folder: &Path, ours: &dyn Fn(&OsStr) -> bool| {
        fs::read_dir(folder).is_ok_and(|mut all| {
            // The Finder leaves its own file wherever somebody looks.
            all.all(|it| it.is_ok_and(|it| it.file_name() == ".DS_Store" || ours(&it.file_name())))
        })
    };
    let Some(app) = app::around(folder) else {
        let ours = |name: &OsStr| PROGRAMS.iter().any(|it| name == *it);
        return only(folder, &ours).then_some(folder);
    };
    // A downloaded app has a folder of its own. One that a person put somewhere has not.
    let real = |path: &Path| files::canonical(path).ok();
    let own = app.parent().filter(|above| {
        let all = above.parent().and_then(real);
        all.is_some()
            && all == builds.and_then(real)
            && only(above, &|it| Some(it) == app.file_name())
    });
    own.or(Some(app))
}

/// What a build consists of, to describe it to another computer.
pub fn describe(folder: &Path, window: bool) -> io::Result<Vec<Program>> {
    // A build made by hand can lack the console on Windows, and on a Mac the app.
    let there =
        |name: &&&str| [HOST, WINDOW].contains(*name) || folder.join(app::place(name)).is_file();
    let names = PROGRAMS.iter().filter(|name| window || **name != WINDOW);
    names
        .filter(there)
        .map(|name| {
            let path = folder.join(app::place(name));
            Ok(Program {
                name: (*name).into(),
                size: fs::metadata(&path)?.len(),
                sha256: digest(&path)
                    .ok_or_else(|| io::Error::other(format!("{name} cannot be read")))?,
            })
        })
        .collect()
}

/// What a Host needs to write while it changes to another build, and some more.
const SPARE: u64 = 64 * 1024 * 1024;

/// Whether `bytes` fit on the disk of `folder`, and a Host still has room to work.
pub fn room(folder: &Path, bytes: u64) -> Result<(), String> {
    let free = files::free_space(folder).map_err(|error| error.to_string())?;
    if free < bytes + SPARE {
        return Err(format!(
            "there is not enough free space at {}",
            folder.display()
        ));
    }
    Ok(())
}

/// When something in `folder` was last written. Its own date stays while a file in it grows.
/// Links are not followed: they can lead anywhere.
fn last_written(folder: &Path) -> Option<SystemTime> {
    let own = fs::symlink_metadata(folder).ok()?;
    let below = own.is_dir().then(|| fs::read_dir(folder).ok()).flatten();
    let below = below.into_iter().flatten().flatten();
    let below = below.filter_map(|entry| last_written(&entry.path())).max();
    own.modified().ok().max(below)
}

/// Remove what interrupted downloads left in `folder`.
fn sweep(folder: &Path) {
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        // What else lies here is nobody's business, and can be large.
        if !entry.file_name().to_string_lossy().starts_with(PART) {
            continue;
        }
        let at = last_written(&entry.path());
        let age = at.and_then(|at| SystemTime::now().duration_since(at).ok());
        if age.is_some_and(|age| age > STALE) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

impl Place {
    /// Begin to put `build` beside the one in the folder `own`. A window is wanted only when
    /// `own` has one too: a computer without a screen needs none.
    pub fn begin(own: &Path, build: &BuildId, programs: &[Program]) -> Result<Self, String> {
        check(build, programs)?;
        let target = beside(own, build)?;
        let above = target
            .parent()
            .ok_or("no folder for the new build")?
            .to_owned();
        let failed = |error: io::Error| format!("cannot write in {}: {error}", above.display());
        files::create_program_dirs(&above).map_err(failed)?;
        sweep(&above);
        room(&above, programs.iter().map(|program| program.size).sum())?;
        let part = above.join(format!("{PART}{}", Uuid::new_v4().simple()));
        files::create_private_dir(&part).map_err(failed)?;
        let mut place = Self {
            part: Arc::new(Part {
                folder: part,
                over: Mutex::new(false),
            }),
            target,
            app: app::around(own).is_some(),
            build: build.clone(),
            programs: Vec::new(),
        };
        if place.app {
            files::create_program_dirs(&place.programs_in(&place.part.folder)).map_err(failed)?;
        }
        for program in programs {
            let around = app::PARTS.iter().any(|(part, _)| *part == program.name);
            if (program.name == WINDOW && !own.join(WINDOW).is_file()) || (around && !place.app) {
                continue;
            }
            let path = place
                .programs_in(&place.part.folder)
                .join(app::place(&program.name));
            if let Some(folder) = path.parent().filter(|folder| !folder.is_dir()) {
                files::create_program_dirs(folder).map_err(failed)?;
            }
            let file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .program()
                .open(path)
                .map_err(failed)?;
            place.programs.push(Written {
                program: program.clone(),
                file,
                at: 0,
                hash: Sha256::new(),
            });
        }
        Ok(place)
    }

    /// The folder of the programs in a build that lies in `folder`.
    fn programs_in(&self, folder: &Path) -> PathBuf {
        match self.app {
            true => app::programs(folder),
            false => folder.to_owned(),
        }
    }

    /// What is written so far, to give it up from elsewhere.
    pub fn part(&self) -> Arc<Part> {
        self.part.clone()
    }

    pub fn wanted(&self) -> Vec<Program> {
        self.programs.iter().map(|it| it.program.clone()).collect()
    }

    /// The next piece of a program.
    pub fn put(&mut self, name: &str, offset: u64, bytes: &[u8]) -> Result<(), String> {
        let mut programs = self.programs.iter_mut();
        let written = programs
            .find(|written| written.program.name == name)
            .ok_or("this program was not announced")?;
        if offset != written.at || written.at + bytes.len() as u64 > written.program.size {
            return Err("the new build arrived differently than it was announced".into());
        }
        written
            .file
            .write_all(bytes)
            .map_err(|error| format!("cannot save the new build: {error}"))?;
        written.hash.update(bytes);
        written.at += bytes.len() as u64;
        Ok(())
    }

    /// Check everything and give the folder its name. Returns the folder.
    pub fn finish(mut self) -> Result<PathBuf, String> {
        for written in std::mem::take(&mut self.programs) {
            let found = format!("{:x}", written.hash.finalize());
            if written.at != written.program.size || found != written.program.sha256 {
                return Err("the new build arrived damaged".into());
            }
            let kept = written.file.sync_all();
            kept.map_err(|error| format!("cannot save the new build: {error}"))?;
            // Closed before it runs: a program that is open for writing cannot be started.
        }
        let (new, target) = (
            self.programs_in(&self.part.folder),
            self.programs_in(&self.target),
        );
        let host = new.join(HOST);
        if !build_of(&host).is_some_and(|build| build == self.build) {
            return Err("the new build is not the one that was announced".into());
        }
        runs(&host)?;
        let failed = |error: io::Error| format!("cannot save the new build: {error}");
        files::sync_dir(&self.part.folder).map_err(failed)?;
        files::open_program_dir(&self.part.folder).map_err(failed)?;
        if let Err(error) = self.part.rename(&self.target) {
            if self.part.is_over() {
                return Err(error.to_string());
            }
            // Something has that name. It counts when it is the same, whoever put it there.
            let same = PROGRAMS.iter().all(|name| {
                let (new, old) = (new.join(app::place(name)), target.join(app::place(name)));
                !new.is_file() || (digest(&new).is_some() && digest(&new) == digest(&old))
            });
            if !same || pair(&target).is_none() {
                return Err(format!(
                    "{} is in the way of the new build: {error}",
                    self.target.display()
                ));
            }
        }
        if let Some(above) = self.target.parent() {
            files::sync_dir(above).map_err(failed)?;
        }
        Ok(target)
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.part.remove();
    }
}

/// Whether the Host at `program` can run on this computer at all, for example with its
/// system libraries.
fn runs(program: &Path) -> Result<(), String> {
    let mut tries = 0;
    let output = loop {
        match said_by(program, "--version") {
            // Another thread started a program while the file was still open for writing.
            Err(error) if error.raw_os_error() == Some(libc::ETXTBSY) && tries < 100 => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(10));
            }
            other => break other,
        }
    };
    match output {
        Ok(output) if output.status.success() => Ok(()),
        Ok(output) => {
            let text = String::from_utf8_lossy(&output.stderr);
            Err(format!("the new build does not run here: {}", text.trim()))
        }
        Err(error) => Err(format!("the new build does not run here: {error}")),
    }
}

/// The Hosts here are scripts. On Windows the test of the updates sends real programs.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn program(name: &str, bytes: &[u8]) -> Program {
        Program {
            name: name.into(),
            size: bytes.len() as u64,
            sha256: format!("{:x}", Sha256::digest(bytes)),
        }
    }

    /// On a Mac the same with the whole app, in the folder for newer builds.
    #[test]
    #[cfg(target_os = "macos")]
    fn an_app_gets_a_whole_app() {
        let root = std::env::temp_dir().join(format!("ottiri-app-{}", Uuid::new_v4()));
        let own = app::programs(&root.join("Applications"));
        fs::create_dir_all(&own).unwrap();
        fs::write(own.join(WINDOW), "window").unwrap();
        let host = "#!/bin/sh\n# @@OTTIRI-BUILD-V1:bbbbbbbbbbbb:1700000000@@\nexit 0\n";
        let build = BuildId {
            commit: "bbbbbbbbbbbb".into(),
            dirty: None,
            time: 1_700_000_000,
        };
        let programs: Vec<_> = PROGRAMS
            .iter()
            .map(|name| program(name, if *name == HOST { host } else { name }.as_bytes()))
            .collect();
        let mut place = Place::begin(&own, &build, &programs).unwrap();
        assert_eq!(place.wanted().len(), 5);
        // The test stays out of the real home folder.
        place.target = root.join("builds/bbbbbbbbbbbb");
        fs::create_dir_all(root.join("builds")).unwrap();
        for name in PROGRAMS {
            let body = if *name == HOST { host } else { name };
            place.put(name, 0, body.as_bytes()).unwrap();
        }
        let done = place.finish().unwrap();
        assert_eq!(done, app::programs(&root.join("builds/bbbbbbbbbbbb")));
        for (name, at) in app::PARTS {
            assert_eq!(fs::read_to_string(done.join(at)).unwrap(), *name);
        }
        assert_eq!(pair(&done).unwrap().build, build);
        // A bare Host has no use for the app around it.
        let bare = root.join("bare/one");
        fs::create_dir_all(&bare).unwrap();
        let place = Place::begin(&bare, &build, &programs).unwrap();
        assert_eq!(place.wanted().len(), 1);
        drop(place);
        fs::remove_dir_all(root).unwrap();
    }

    /// A person is told to delete what this names.
    #[test]
    fn what_to_delete_holds_nothing_but_that_build() {
        let root = std::env::temp_dir().join(format!("ottiri-whole-{}", Uuid::new_v4()));
        let builds = root.join("home/builds");
        let put = |folder: &Path| {
            fs::create_dir_all(folder).unwrap();
            fs::write(folder.join("ottirid"), "").unwrap();
            fs::write(folder.join("ottiri"), "").unwrap();
        };
        let named = |folder: &Path| whole_in(folder, Some(&builds)).map(Path::to_owned);

        let plain = root.join("build");
        put(&plain);
        assert_eq!(named(&plain), Some(plain.clone()));
        for other in ["letter.txt", ".env"] {
            fs::write(plain.join(other), "").unwrap();
            assert_eq!(named(&plain), None, "{other} lies there too");
            fs::remove_file(plain.join(other)).unwrap();
        }

        // An app that was downloaded, and one that a person put among others.
        let downloaded = builds.join("bbbbbbbbbbbb");
        let app = downloaded.join("Ottiri.app");
        let programs = app.join("Contents/MacOS");
        put(&programs);
        fs::write(downloaded.join(".DS_Store"), "").unwrap();
        assert_eq!(named(&programs), Some(downloaded.clone()));
        fs::write(downloaded.join("letter.txt"), "").unwrap();
        assert_eq!(named(&programs), Some(app));
        let app = root.join("Applications/Ottiri.app");
        put(&app.join("Contents/MacOS"));
        assert_eq!(named(&app.join("Contents/MacOS")), Some(app), "alone there");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_build_appears_only_when_it_is_whole() {
        let root = std::env::temp_dir().join(format!("ottiri-place-{}", Uuid::new_v4()));
        let own = root.join("aaaaaaaaaaaa/linux-x86_64");
        fs::create_dir_all(&own).unwrap();
        let host = |commit: &str, code: u8| {
            format!("#!/bin/sh\n# @@OTTIRI-BUILD-V1:{commit}:1700000000@@\nexit {code}\n")
        };
        for name in PROGRAMS {
            fs::write(own.join(name), host("aaaaaaaaaaaa", 0)).unwrap();
            fs::set_permissions(own.join(name), fs::Permissions::from_mode(0o755)).unwrap();
        }
        let build = BuildId {
            commit: "bbbbbbbbbbbb".into(),
            dirty: None,
            time: 1_700_000_000,
        };
        let target = root.join("bbbbbbbbbbbb/linux-x86_64");
        let send = |host: &str, said: &str| {
            let programs = [
                program("ottirid", said.as_bytes()),
                program("ottiri", b"window"),
            ];
            let mut place = Place::begin(&own, &build, &programs)?;
            let (first, rest) = host.as_bytes().split_at(7);
            place.put("ottirid", 0, first)?;
            place.put("ottirid", 7, rest)?;
            place.put("ottiri", 0, b"window")?;
            place.finish()
        };
        let good = host("bbbbbbbbbbbb", 0);
        let changed = good.replace("exit 0", "exit 1");
        assert!(send(&changed, &good).unwrap_err().contains("damaged"));
        let short = &good[..good.len() - 1];
        assert!(send(short, &good).unwrap_err().contains("damaged"));
        let long = format!("{good}#");
        assert!(send(&long, &good).unwrap_err().contains("announced"));
        let other = host("cccccccccccc", 0);
        assert!(send(&other, &other).unwrap_err().contains("not the one"));
        assert!(
            send(&changed, &changed)
                .unwrap_err()
                .contains("does not run")
        );
        assert!(!target.exists());

        assert_eq!(send(&good, &good).unwrap(), target);
        assert_eq!(pair(&target).unwrap().build, build);
        assert_eq!(send(&good, &good).unwrap(), target, "a second time");
        let twin = format!("{good}# another\n");
        assert!(send(&twin, &twin).unwrap_err().contains("in the way"));
        let left = fs::read_dir(target.parent().unwrap()).unwrap().count();
        assert_eq!(left, 1, "nothing hidden stays");

        // One that is given up while it is written is gone at once, and never gets its name.
        assert_eq!(
            placed(&own, &build),
            Some(files::canonical(&target).unwrap())
        );
        fs::remove_dir_all(target.parent().unwrap()).unwrap();
        assert_eq!(placed(&own, &build), None);
        let programs = [
            program("ottirid", good.as_bytes()),
            program("ottiri", b"window"),
        ];
        let mut place = Place::begin(&own, &build, &programs).unwrap();
        place.put("ottirid", 0, good.as_bytes()).unwrap();
        place.put("ottiri", 0, b"window").unwrap();
        // Whoever looks for builds meanwhile does not take it for one.
        assert!(pair(&place.part().folder).is_some());
        assert!(
            crate::change::beside(&own)
                .iter()
                .all(|it| it.build != build)
        );
        place.part().remove();
        assert!(!place.part().folder.exists());
        assert!(place.finish().is_err() && !target.exists());

        // What an interrupted download left goes after a day, one that is still written stays.
        let above = target.parent().unwrap();
        let days = SystemTime::now() - 2 * STALE;
        let old = |path: &Path| fs::File::open(path).unwrap().set_modified(days).unwrap();
        for name in ["left", "written"] {
            let folder = above.join(format!("{PART}{name}"));
            fs::create_dir(&folder).unwrap();
            fs::write(folder.join("ottirid"), "so far").unwrap();
            // Links that lead back are not followed, neither here nor in a folder beside it.
            for (at, link) in [
                (&folder, "a"),
                (&above.join("other"), "a"),
                (&above.join("other"), "b"),
            ] {
                fs::create_dir_all(at).unwrap();
                let _ = std::os::unix::fs::symlink(at, at.join(link));
            }
            old(&folder);
        }
        old(&above.join(format!("{PART}left/ottirid")));
        // The link there is new: only a day without any change counts.
        fs::remove_file(above.join(format!("{PART}left/a"))).unwrap();
        old(&above.join(format!("{PART}left")));
        sweep(above);
        assert!(!above.join(format!("{PART}left")).exists());
        assert!(above.join(format!("{PART}written")).exists());
        assert!(above.join("other").exists());

        // A Host that hangs is not waited for.
        let hangs = good.replace("exit 0", "sleep 100");
        assert!(
            send(&hangs, &hangs)
                .unwrap_err()
                .contains("does not answer")
        );

        // A computer without a window gets only the Host, also from a full description.
        fs::remove_file(own.join("ottiri")).unwrap();
        let programs = [
            program("ottirid", good.as_bytes()),
            program("ottiri", b"window"),
        ];
        let place = Place::begin(&own, &build, &programs).unwrap();
        assert_eq!(place.wanted().len(), 1);
        drop(place);
        fs::remove_dir_all(root).unwrap();
    }
}
