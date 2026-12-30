//! Put a build beside the running one. The running one stays, as the way back.
//!
//! The programs are written to a hidden folder that only this user can open, and checked:
//! size, SHA-256, the build they say they are, and whether the Host runs here. Only then does
//! the folder get its name. Nothing is started or changed by this.
use crate::{
    HOST, PROGRAMS, WINDOW, app,
    change::{build_of, digest, pair},
    feed::{PROGRAM_MAX, Program},
};
use ottiri_platform::files::{self, Open};
use ottiri_protocol::build::BuildId;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, SystemTime},
};
use uuid::Uuid;

const PART: &str = ".ottiri-part-";
/// A hidden folder this old belongs to a download that nobody continues.
const STALE: Duration = Duration::from_secs(24 * 3600);

struct Written {
    program: Program,
    file: File,
    at: u64,
    hash: Sha256,
}

pub struct Place {
    part: PathBuf,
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

/// Remove what interrupted downloads left in `folder`.
fn sweep(folder: &Path) {
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        let ours = entry.file_name().to_string_lossy().starts_with(PART);
        let age = entry.metadata().and_then(|meta| meta.modified()).ok();
        let age = age.and_then(|at| SystemTime::now().duration_since(at).ok());
        if ours && age.is_some_and(|age| age > STALE) {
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
            part,
            target,
            app: app::around(own).is_some(),
            build: build.clone(),
            programs: Vec::new(),
        };
        if place.app {
            files::create_program_dirs(&place.programs_in(&place.part)).map_err(failed)?;
        }
        for program in programs {
            let around = app::PARTS.iter().any(|(part, _)| *part == program.name);
            if (program.name == WINDOW && !own.join(WINDOW).is_file()) || (around && !place.app) {
                continue;
            }
            let path = place
                .programs_in(&place.part)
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
        let (new, target) = (self.programs_in(&self.part), self.programs_in(&self.target));
        let host = new.join(HOST);
        if !build_of(&host).is_some_and(|build| build == self.build) {
            return Err("the new build is not the one that was announced".into());
        }
        runs(&host)?;
        let failed = |error: io::Error| format!("cannot save the new build: {error}");
        files::sync_dir(&self.part).map_err(failed)?;
        files::open_program_dir(&self.part).map_err(failed)?;
        if let Err(error) = fs::rename(&self.part, &self.target) {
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
        // Gone already when it got its name.
        let _ = fs::remove_dir_all(&self.part);
    }
}

/// Whether the Host at `program` can run on this computer at all, for example with its
/// system libraries.
fn runs(program: &Path) -> Result<(), String> {
    let mut tries = 0;
    let output = loop {
        let command = Command::new(program)
            .arg("--version")
            .stdin(Stdio::null())
            .output();
        match command {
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
