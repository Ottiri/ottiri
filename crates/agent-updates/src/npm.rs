//! Agents from npm. `npm install -g` replaces the files of a package where they are, and a
//! session that is open may still need them. So each version gets a folder inside the same npm
//! folder, and npm's package becomes a link to the newest one. For npm it stays its package:
//! `npm ls -g`, and an install or removal by hand, work as before.
//!
//! ```text
//! PREFIX/bin/pi                        -> ../lib/node_modules/PACKAGE/cli.js, as npm made it
//! PREFIX/lib/node_modules/PACKAGE      -> PREFIX/lib/ottiri/pi/1.12.0/lib/node_modules/PACKAGE
//! PREFIX/lib/ottiri/pi/1.12.0/         a whole prefix of npm
//! ```
//!
//! On Windows there is no `lib` and no `bin`, the commands are three small scripts, and the link
//! is a junction, which needs no rights.
use crate::{
    find::{self, may_write, version},
    run::{program_in, run, Env},
    Agent,
};
use ottiri_platform::files::canonical;
#[cfg(windows)]
use ottiri_platform::files::replace;
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

const INSTALL: Duration = Duration::from_secs(15 * 60);
/// A new version needs up to 300 MB, and a full disk harms more than an old agent.
const ROOM: u64 = 1 << 30;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Npm {
    pub agent: Agent,
    pub prefix: PathBuf,
}

/// Where a prefix keeps its packages.
fn packages(prefix: &Path) -> PathBuf {
    match cfg!(windows) {
        true => prefix.join("node_modules"),
        false => prefix.join("lib/node_modules"),
    }
}

/// Where it keeps its commands.
fn commands(prefix: &Path) -> PathBuf {
    match cfg!(windows) {
        true => prefix.into(),
        false => prefix.join("bin"),
    }
}

fn is_link(path: &Path) -> bool {
    // A junction is one too.
    fs::read_link(path).is_ok()
}

impl Npm {
    /// The npm folder that `command` starts `agent` from.
    pub(crate) fn of(agent: Agent, command: &Path, program: &Path) -> Option<Self> {
        let prefix = if cfg!(windows) {
            command.parent()?.to_owned()
        } else {
            // PREFIX/lib/node_modules/PACKAGE/…, or PREFIX/lib/ottiri/AGENT/VERSION/lib/…
            let end = Path::new("lib/node_modules").join(agent.package());
            let package = program.ancestors().find(|it| it.ends_with(&end))?;
            let own = package.ancestors().nth(end.components().count())?;
            let ours = own
                .parent()
                .filter(|it| it.ends_with(Path::new("lib/ottiri").join(agent.command())));
            match ours {
                Some(ours) => ours.ancestors().nth(3)?.to_owned(),
                None => own.to_owned(),
            }
        };
        let npm = Self { agent, prefix };
        // Another package manager can have such folders too. npm's own command leads there.
        let same = match cfg!(windows) {
            true => npm.package().exists(),
            false => canonical(npm.command()?).ok()? == program,
        };
        same.then_some(npm)
    }

    pub(crate) fn command(&self) -> Option<PathBuf> {
        program_in(&commands(&self.prefix), self.agent.command())
    }

    fn package(&self) -> PathBuf {
        packages(&self.prefix).join(self.agent.package())
    }

    fn ours(&self) -> PathBuf {
        let all = match cfg!(windows) {
            true => self.prefix.join("ottiri"),
            false => self.prefix.join("lib/ottiri"),
        };
        all.join(self.agent.command())
    }

    /// The folder of a version, if it is one of ours.
    pub(crate) fn folder(&self, version: &str) -> PathBuf {
        self.ours().join(version)
    }

    pub(crate) fn writable(&self) -> bool {
        may_write(&commands(&self.prefix)) && may_write(&packages(&self.prefix))
    }

    /// The version that npm's package is now, without starting it.
    fn installed(&self) -> Option<String> {
        let text = fs::read_to_string(self.package().join("package.json")).ok()?;
        let package: serde_json::Value = serde_json::from_str(&text).ok()?;
        Some(package["version"].as_str()?.to_owned())
    }

    /// The version that new sessions start.
    pub(crate) fn current(&self) -> Option<String> {
        let straight = self.command().and_then(|it| self.leads_to(&it));
        straight.or_else(|| self.installed())
    }

    /// All files of this version are there.
    pub(crate) fn has(&self, version: &str) -> bool {
        let folder = self.folder(version);
        let package = packages(&folder).join(self.agent.package());
        package.join("package.json").is_file()
            && program_in(&commands(&folder), self.agent.command()).is_some()
    }

    pub(crate) fn starts(&self, version: &str, env: &Env) -> Result<(), String> {
        let command = program_in(&commands(&self.folder(version)), self.agent.command());
        let command = command.ok_or("the version before is not whole any more")?;
        find::version(&command, &self.node(env)).map(drop)
    }

    /// Node and npm of this folder, where a manager of Node has several.
    fn node(&self, env: &Env) -> Env {
        let own = commands(&self.prefix);
        match own.join("npm").is_file() && !cfg!(windows) {
            true => env.first(own),
            false => env.clone(),
        }
    }

    /// Get `new` and try it. Sessions do not start it yet.
    pub(crate) fn fetch(&self, new: &str, env: &Env) -> Result<(), String> {
        let folder = self.folder(new);
        let env = &self.node(env);
        // What a Host left that was ended during a download.
        for left in fs::read_dir(self.ours()).into_iter().flatten().flatten() {
            if left.path().extension().is_some_and(|it| it == "part") {
                let _ = fs::remove_dir_all(left.path());
            }
        }
        // It is there after a way back, perhaps with sessions in it.
        if !self.has(new) {
            let part = self.ours().join(format!("{new}.part"));
            let got = self.get(new, &part, env).and_then(|()| {
                // Without its package nothing can run from it.
                let _ = fs::remove_dir_all(&folder);
                fs::rename(&part, &folder).map_err(|error| error.to_string())
            });
            // Whatever happened, half a version does not stay.
            let _ = fs::remove_dir_all(&part);
            got?;
        }
        Ok(())
    }

    fn get(&self, new: &str, part: &Path, env: &Env) -> Result<(), String> {
        let npm = env
            .which("npm")
            .ok_or("npm is not installed here any more")?;
        let _ = fs::remove_dir_all(part);
        fs::create_dir_all(part).map_err(|error| error.to_string())?;
        if ottiri_platform::files::free_space(part).is_ok_and(|free| free < ROOM) {
            return Err("less than 1 GB is free on this computer".into());
        }
        let mut install = env.command(npm);
        install.args(["install", "--global", "--no-audit", "--no-fund", "--prefix"]);
        install.arg(part);
        // npm's usual one can hold files of root, and then every install fails.
        let cache = part.join("cache");
        install.arg("--cache").arg(&cache);
        // Claude Code puts its program in place with one. The others need none.
        if self.agent != Agent::Claude {
            install.arg("--ignore-scripts");
        }
        install.arg(format!("{}@{new}", self.agent.package()));
        run(install, INSTALL)?;
        let _ = fs::remove_dir_all(cache);

        let command = program_in(&commands(part), self.agent.command());
        let command = command.ok_or("the new version has no command")?;
        let says =
            version(&command, env).map_err(|why| format!("version {new} does not start: {why}"))?;
        if says != new {
            return Err(format!("version {new} calls itself {says}"));
        }
        if self.agent == Agent::Pi {
            // This also loads the extensions. When they fail with both, it is not the update.
            let list = |command: PathBuf| {
                let mut list = env.command(command);
                list.arg("--list-models");
                run(list, Duration::from_secs(120))
            };
            if let Err(why) = list(command) {
                if self.command().is_some_and(|now| list(now).is_ok()) {
                    return Err(format!(
                        "version {new} does not work with the extensions here: {why}"
                    ));
                }
            }
        }
        Ok(())
    }

    /// New sessions start `version`, one of our folders.
    pub(crate) fn switch(&self, version: &str) -> io::Result<()> {
        let folder = self.folder(version);
        // First straight to the folder, so that the command leads somewhere at every moment.
        self.point(&folder, false)?;
        let package = self.package();
        if is_link(&package) || !package.exists() {
            link(&packages(&folder).join(self.agent.package()), &package)?;
            self.point(&folder, true)?;
        }
        Ok(())
    }

    /// Let the commands lead into `folder`, or to npm's package that is a link to it.
    fn point(&self, folder: &Path, by_package: bool) -> io::Result<()> {
        let name = self.agent.command();
        let (from, to) = (commands(folder), commands(&self.prefix));
        #[cfg(unix)]
        {
            let inside = fs::read_link(from.join(name))?;
            // npm made it from `bin`, so it begins with "../lib".
            let inside = inside.strip_prefix("..").map_err(io::Error::other)?;
            let lead = match by_package {
                true => Path::new("..").join(inside),
                false => {
                    let folder = folder
                        .strip_prefix(&self.prefix)
                        .map_err(io::Error::other)?;
                    Path::new("..").join(folder).join(inside)
                }
            };
            let new = to.join(format!(".{name}.ottiri"));
            let _ = fs::remove_file(&new);
            std::os::unix::fs::symlink(lead, &new)?;
            fs::rename(new, to.join(name))
        }
        #[cfg(windows)]
        {
            let version = folder.file_name().unwrap_or_default().to_string_lossy();
            // The script that is looked for first goes last.
            for end in ["", ".ps1", ".cmd"] {
                let script = format!("{name}{end}");
                let Ok(mut text) = fs::read_to_string(from.join(&script)) else {
                    continue;
                };
                if !by_package {
                    for slash in ['/', '\\'] {
                        let inside = format!(
                            "ottiri{slash}{name}{slash}{version}{slash}node_modules{slash}"
                        );
                        text = text.replace(&format!("node_modules{slash}"), &inside);
                    }
                }
                let new = to.join(format!(".{script}.ottiri"));
                fs::write(&new, text)?;
                replace(&new, &to.join(script))?;
            }
            Ok(())
        }
    }

    /// Once no session uses npm's own copy of `version` any more, it moves to our folders and a
    /// link takes its place.
    pub(crate) fn settle(&self, version: &str) -> io::Result<()> {
        let package = self.package();
        if is_link(&package) || self.installed().as_deref() != Some(version) {
            return Ok(());
        }
        // Somebody may have installed it again: then the command leads to it, and it stays.
        let command = self.command().ok_or(io::ErrorKind::NotFound)?;
        let Some(now) = self.leads_to(&command) else {
            return Ok(());
        };
        let place = packages(&self.folder(version)).join(self.agent.package());
        if self.has(version) {
            fs::remove_dir_all(&package)?;
        } else {
            let _ = fs::remove_dir_all(&place);
            fs::create_dir_all(place.parent().unwrap_or(&place))?;
            self.keep_commands(version)?;
            fs::rename(&package, &place)?;
        }
        self.switch(&now)
    }

    /// The version of ours that `command` leads straight to.
    fn leads_to(&self, command: &Path) -> Option<String> {
        let ours = self.ours();
        let versions = fs::read_dir(&ours).ok()?.flatten();
        let versions = versions.filter_map(|it| it.file_name().into_string().ok());
        let mut versions = versions.filter(|it| !it.ends_with(".part"));
        if cfg!(windows) {
            let text = fs::read_to_string(command).ok()?;
            return versions
                .find(|it| text.contains(&format!("ottiri\\{}\\{it}\\", self.agent.command())));
        }
        let program = canonical(command).ok()?;
        versions.find(|it| canonical(ours.join(it)).is_ok_and(|it| program.starts_with(it)))
    }

    /// The commands of npm's own copy, before it becomes one of our folders. They are those of
    /// npm, which lead into the package by a path that is the same in every prefix.
    fn keep_commands(&self, version: &str) -> io::Result<()> {
        let to = commands(&self.folder(version));
        fs::create_dir_all(&to)?;
        let name = self.agent.command();
        #[cfg(unix)]
        {
            let text = fs::read_to_string(self.package().join("package.json"))?;
            let package: serde_json::Value = serde_json::from_str(&text)?;
            let bin = &package["bin"];
            let file = bin[name]
                .as_str()
                .or(bin.as_str())
                .ok_or(io::ErrorKind::NotFound)?;
            let lead = Path::new("../lib/node_modules").join(self.agent.package());
            let lead = lead.join(file.trim_start_matches("./"));
            let _ = fs::remove_file(to.join(name));
            std::os::unix::fs::symlink(lead, to.join(name))
        }
        #[cfg(windows)]
        {
            let now = self
                .command()
                .and_then(|it| self.leads_to(&it))
                .unwrap_or_default();
            for end in ["", ".ps1", ".cmd"] {
                let script = format!("{name}{end}");
                let Ok(mut text) = fs::read_to_string(commands(&self.prefix).join(&script)) else {
                    continue;
                };
                for slash in ['/', '\\'] {
                    let inside =
                        format!("ottiri{slash}{name}{slash}{now}{slash}node_modules{slash}");
                    text = text.replace(&inside, &format!("node_modules{slash}"));
                }
                fs::write(to.join(script), text)?;
            }
            Ok(())
        }
    }

    /// Remove a version that nobody uses. Never the one that new sessions start.
    pub(crate) fn remove(&self, version: &str) -> io::Result<()> {
        let folder = self.folder(version);
        let now = self.command().and_then(|it| canonical(it).ok());
        let package = canonical(self.package()).ok();
        let used = |it: &PathBuf| canonical(&folder).is_ok_and(|folder| it.starts_with(folder));
        if !folder.exists()
            || self.current().as_deref() == Some(version)
            || now.iter().chain(&package).any(used)
        {
            return Ok(());
        }
        fs::remove_dir_all(folder)
    }
}

/// Let `link` lead to the folder `to`, whatever link was there.
fn link(to: &Path, link: &Path) -> io::Result<()> {
    if let Some(folder) = link.parent() {
        fs::create_dir_all(folder)?;
    }
    #[cfg(unix)]
    {
        let name = link.file_name().unwrap_or_default().to_string_lossy();
        // npm passes over names that begin with a dot.
        let new = link.with_file_name(format!(".{name}.ottiri"));
        let _ = fs::remove_file(&new);
        std::os::unix::fs::symlink(to, &new)?;
        fs::rename(new, link)
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        if is_link(link) {
            fs::remove_dir(link)?;
        }
        let mut make = std::process::Command::new("cmd");
        make.raw_arg(format!(
            "/D /C mklink /J \"{}\" \"{}\"",
            link.display(),
            to.display()
        ));
        run(make, Duration::from_secs(30))
            .map(drop)
            .map_err(io::Error::other)
    }
}
