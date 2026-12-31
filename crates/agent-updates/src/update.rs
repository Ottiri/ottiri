use crate::{
    find::{find, version, ASK},
    is_newer,
    npm::Npm,
    run::{run, Env},
    Agent, Install, Kind,
};
use ottiri_platform::{files::canonical, process};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

const UPDATE: Duration = Duration::from_secs(15 * 60);

/// A process, so that another one with its number is not taken for it.
pub type User = (i32, u64);

/// A version that new sessions do not start any more. Its files stay while one of `users` runs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Replaced {
    pub agent: Agent,
    pub version: String,
    pub by: By,
    pub users: Vec<User>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum By {
    Npm(Npm),
    Mise { mise: PathBuf, tool: String },
    Brew { brew: PathBuf, name: String },
}

/// Every process that may run `agent` from `install`.
fn users(agent: Agent, install: &Install) -> Vec<User> {
    let tree = install.tree();
    let inside = |path: &Path| canonical(path).is_ok_and(|path| path.starts_with(&tree));
    let named = |path: &Path| path.file_stem().is_some_and(|it| it == agent.command());
    let runs = |pid: i32| {
        let program = process::program(pid).unwrap_or_default();
        let all = process::arguments(pid).unwrap_or_default();
        let words = all.iter().map(Path::new).filter(|it| it.is_absolute());
        let words: Vec<_> = words.collect();
        if inside(&program) || words.iter().any(|it| inside(it)) {
            return true;
        }
        // A program in Node can give itself a name, and then its words are gone. Rather one too
        // many: a session that loses its files breaks.
        let node = program
            .file_stem()
            .is_some_and(|it| it == "node" || it == "bun");
        // On a Mac only its words can say the name.
        let calls_itself = match all.first() {
            Some(first) => first.to_string_lossy().split(' ').next() == Some(agent.command()),
            None => cfg!(target_os = "macos"),
        };
        node && !words.iter().any(|it| named(it))
            && (calls_itself || process::name(pid).is_some_and(|it| it == agent.command()))
    };
    let all = process::all().into_iter().filter(|pid| runs(*pid));
    all.filter_map(|pid| Some((pid, process::start(pid)?)))
        .collect()
}

fn in_use(replaced: &Replaced) -> bool {
    let mut users = replaced.users.iter();
    users.any(|(pid, start)| process::start(*pid) == Some(*start))
}

/// Remember `one`. The same version is there only once, with everything that uses it.
pub fn add(all: &mut Vec<Replaced>, mut one: Replaced) {
    let same =
        |it: &Replaced| it.agent == one.agent && it.by == one.by && it.version == one.version;
    let (before, rest): (Vec<_>, Vec<_>) = std::mem::take(all).into_iter().partition(same);
    let users = before.into_iter().flat_map(|it| it.users);
    let users: Vec<_> = users.filter(|it| !one.users.contains(it)).collect();
    one.users.extend(users);
    *all = rest;
    all.push(one);
}

/// Bring `install` to `new`. `keep` gets what is replaced, to be given to [`add`] and later to
/// [`tidy`]; with npm already before the command moves, so that nothing is forgotten when this
/// program is ended. An error leaves the working version in place.
pub fn update(
    agent: Agent,
    install: &Install,
    new: &str,
    env: &Env,
    keep: &mut dyn FnMut(Replaced),
) -> Result<(), String> {
    let old = install.version.clone().unwrap_or_default();
    let replaced = |by, users| Replaced {
        agent,
        version: old.clone(),
        by,
        users,
    };
    let before = users(agent, install);
    let by = match &install.kind {
        Kind::Own => {
            let mut own = env.command(&install.command);
            own.arg("update");
            run(own, UPDATE)?;
            None
        }
        Kind::Npm(npm) => {
            npm.fetch(new, env)?;
            // Not before: a session can start while it is fetched.
            let by = By::Npm(npm.clone());
            keep(replaced(by.clone(), users(agent, install)));
            let moved = npm.switch(new);
            moved.map_err(|error| format!("the command cannot be changed: {error}"))?;
            Some(by)
        }
        Kind::Mise { mise, tool } => {
            let ask = |words: &[&str], limit| {
                // It remembers for hours what the newest version is.
                let mut ask = env
                    .with("MISE_FETCH_REMOTE_VERSIONS_CACHE", "0s")
                    .command(mise);
                ask.args(words);
                run(ask, limit)
            };
            // Not `upgrade`, which can remove the version that sessions still use.
            ask(&["install", "--yes", &format!("{tool}@latest")], UPDATE)?;
            if let Err(why) = version(&install.command, env) {
                // Without it, mise starts the one before again.
                let _ = ask(&["uninstall", "--yes", &format!("{tool}@{new}")], ASK);
                return Err(format!("version {new} does not start: {why}"));
            }
            Some(By::Mise {
                mise: mise.clone(),
                tool: tool.clone(),
            })
        }
        Kind::Brew { brew, name, cask } => {
            let mut upgrade = env
                // Sessions may still use the version before.
                .with("HOMEBREW_NO_INSTALL_CLEANUP", "1")
                .with("HOMEBREW_NO_INSTALLED_DEPENDENTS_CHECK", "1")
                .with("NONINTERACTIVE", "1")
                .command(brew);
            upgrade.args(["upgrade", if *cask { "--cask" } else { "--formula" }, name]);
            run(upgrade, UPDATE)?;
            Some(By::Brew {
                brew: brew.clone(),
                name: name.clone(),
            })
        }
        Kind::System(_) | Kind::Unknown => {
            return Err(format!("it was installed by {}", install.kind.words()));
        }
    };
    let now = version(&install.command, env)?;
    if let Some(by) = by.filter(|_| is_newer(&now, &old)) {
        let mut all = users(agent, install);
        all.extend(
            before
                .into_iter()
                .filter(|it| !all.contains(it))
                .collect::<Vec<_>>(),
        );
        keep(replaced(by, all));
    }
    Ok(())
}

/// Update with the commands that a person set for it, one after the other in the shell.
pub fn by_commands(commands: &[String], env: &Env) -> Result<(), String> {
    for line in commands.iter().filter(|it| !it.trim().is_empty()) {
        #[cfg(unix)]
        let command = {
            let mut command = env.command("/bin/sh");
            command.args(["-c", line]);
            command
        };
        #[cfg(windows)]
        let command = {
            use std::os::windows::process::CommandExt;
            let mut command = env.command("cmd");
            command.raw_arg(format!("/D /S /C \"{line}\""));
            command
        };
        run(command, UPDATE).map_err(|why| format!("\"{}\": {why}", line.trim()))?;
    }
    Ok(())
}

/// The version that [`back`] would start again: the last one before the present one.
pub fn may_go_back(agent: Agent, install: &Install, all: &[Replaced]) -> Option<String> {
    let last = all.iter().rev().find(|it| it.agent == agent)?;
    let (By::Npm(npm), Kind::Npm(now)) = (&last.by, &install.kind) else {
        return None;
    };
    let there = npm == now && npm.has(&last.version);
    (there && install.version.as_ref() != Some(&last.version)).then(|| last.version.clone())
}

/// New sessions start the version before again. `keep` is the same as for [`update`].
pub fn back(
    agent: Agent,
    env: &Env,
    all: &[Replaced],
    keep: &mut dyn FnMut(Replaced),
) -> Result<(), String> {
    let gone = "the version before is not here any more";
    let install = find(agent, env).ok_or("it is not installed here")?;
    let version = may_go_back(agent, &install, all).ok_or(gone)?;
    let Kind::Npm(npm) = &install.kind else {
        return Err(gone.into());
    };
    npm.starts(&version, env)?;
    if let Some(left) = install.version.clone() {
        keep(Replaced {
            agent,
            version: left,
            by: By::Npm(npm.clone()),
            users: users(agent, &install),
        });
    }
    npm.switch(&version).map_err(|error| error.to_string())
}

/// Remove what was replaced and no session uses any more. The last one of each agent stays as
/// the way back.
pub fn tidy(env: &Env, all: &mut Vec<Replaced>) {
    let mut whole = std::mem::take(all);
    // One that new sessions start again is not replaced.
    whole.retain(|it| match &it.by {
        By::Npm(npm) => npm.current().as_ref() != Some(&it.version),
        _ => true,
    });
    for (at, one) in whole.iter().enumerate() {
        let last = !whole[at + 1..].iter().any(|it| it.agent == one.agent);
        let quiet = |words: &[&str], program: &Path| {
            let mut command = env.command(program);
            command.args(words);
            let _ = run(command, UPDATE);
        };
        // A manager cleans up all versions at once, so none of them may be used.
        let shared = !matches!(one.by, By::Npm(_));
        let mut same = whole.iter().filter(|it| shared && it.by == one.by);
        if in_use(one) || same.any(in_use) {
            all.push(one.clone());
            continue;
        }
        match &one.by {
            By::Npm(npm) => {
                let done = npm.settle(&one.version);
                let done = done.and_then(|()| {
                    if last {
                        Ok(())
                    } else {
                        npm.remove(&one.version)
                    }
                });
                if last || done.is_err() {
                    all.push(one.clone());
                }
            }
            By::Mise { mise, tool } => {
                // Not `uninstall`: a project can still ask for that version.
                quiet(&["prune", "--yes", tool], mise);
            }
            By::Brew { brew, name } => quiet(&["cleanup", name], brew),
        }
    }
}
