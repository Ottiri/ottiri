//! The Ottiri desktop app.
// Else Windows opens a console beside the window.
#![cfg_attr(windows, windows_subsystem = "windows")]
mod access;
mod attended;
mod attention;
#[cfg(target_os = "linux")]
mod clipboard;
#[cfg(not(target_os = "linux"))]
#[path = "clipboard_other.rs"]
mod clipboard;
mod conversation;
#[cfg(windows)]
mod frame_windows;
mod hosts;
mod markdown;
mod outside;
mod overview;
mod project;
mod projects;
mod ring;
mod saved;
mod search;
mod sessions;
mod signals;
mod steps;
mod talks;
mod tools;
mod transport;
mod typed;
mod updates;
mod workspace;

use anyhow::{Context, Result, bail, ensure};
use ottiri_client::Client;
use ottiri_pair::{change, startup};
use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
};
use uuid::Uuid;

const USAGE: &str = "ottiri [--host]\n\
    ottiri [--user-shell-env] --profile /absolute/path [list | new PROJECT [SHELL] | attach UUID | end UUID | dismiss UUID | back]";

/// The folder of the profile in the home folder, for a person who just opens Ottiri.
const OWN: &str = ".ottiri-local";

/// Opened without words, as an app is, or with `--host` when the user signs in.
fn own_profile() -> bool {
    env::args_os().nth(1).is_none_or(|arg| arg == "--host") && env::args_os().nth(2).is_none()
}

fn user_shell_env() -> bool {
    own_profile()
        || env::args_os()
            .nth(1)
            .is_some_and(|arg| arg == "--user-shell-env")
}

fn open_intent(root: &Path, id: Uuid) -> Result<PathBuf> {
    // Never allocate a replacement ID on timeout. A fresh list can reconcile this ID.
    let path = root.join(format!("opening-{id}"));
    let mut f = fs::File::create_new(&path)?;
    writeln!(f, "{id}")?;
    f.sync_all()?;
    ottiri_platform::files::sync_dir(root)?;
    Ok(path)
}

/// Whether `c` may be shown in a label. Controls that reorder text could make a command read
/// as another one.
fn printable(c: char) -> bool {
    !c.is_control()
        && !matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

fn label(s: &str) -> String {
    // Titles of several lines keep the space between their words.
    s.trim()
        .chars()
        .map(|c| if matches!(c, '\n' | '\t') { ' ' } else { c })
        .filter(|c| printable(*c))
        .take(256)
        .collect()
}

fn connect(root: &Path) -> Result<Client> {
    let (pid, socket) = startup::endpoint(root, user_shell_env())?;
    Client::connect(&socket, pid).context("Cannot reach this profile's ottirid")
}

fn checked_shell(path: PathBuf) -> Result<PathBuf> {
    ensure!(
        path.is_absolute() && ottiri_platform::files::is_program(&path),
        "Specify an absolute executable shell path"
    );
    Ok(path)
}

fn shell() -> Result<PathBuf> {
    checked_shell(
        env::var_os("SHELL")
            .map(PathBuf::from)
            .unwrap_or_else(ottiri_platform::process::usual_shell),
    )
}

/// The window of the profile at `root`.
fn open(root: &Path) -> Result<()> {
    signals::take()?;
    if let Some(window) = change::rightful(root, user_shell_env())? {
        return Err(change::reopen(root, user_shell_env(), &window));
    }
    startup::ensure_host(root, user_shell_env())?;
    startup::adopt(root, user_shell_env());
    match workspace::run(root)? {
        // The Host runs the new build already. This one ends here.
        Some(window) => Err(change::reopen(root, user_shell_env(), &window)),
        None => Ok(()),
    }
}

/// Start the Host of the profile at `root` without a window, so that other computers and phones
/// reach this one. Before the first window there is nothing to start.
fn start_host(root: &Path) -> Result<()> {
    if !root.try_exists()? {
        return Ok(());
    }
    match change::rightful(root, true)? {
        Some(window) => {
            startup::ensure_host_of(root, true, window.with_file_name(ottiri_pair::HOST))
        }
        None => startup::ensure_host(root, true),
    }
}

fn main() -> Result<()> {
    let done = run();
    // Nobody asked for the Host that starts by itself: the next window says what is wrong.
    #[cfg(windows)]
    if let Err(error) = &done
        && env::args_os().nth(1).is_none_or(|arg| arg != "--host")
    {
        ottiri_platform::process::tell("Ottiri", &format!("{error:#}"));
    }
    done
}

fn run() -> Result<()> {
    if own_profile() {
        ottiri_platform::process::take_user_environment();
        let home = env::var_os(ottiri_platform::HOME).context("The home folder is not known")?;
        let root = ottiri_platform::files::canonical(home)?.join(OWN);
        if env::args_os().nth(1).is_some() {
            return start_host(&root);
        }
        #[cfg(target_os = "macos")]
        if let Err(error) = ottiri_pair::app::start_at_login() {
            eprintln!("ottiri: the Host will not start at login: {error:#}");
        }
        return open(&root);
    }
    let args: Vec<_> = env::args_os()
        .skip(if user_shell_env() { 2 } else { 1 })
        .map(|arg| {
            arg.into_string()
                .map_err(|_| anyhow::anyhow!("Only UTF-8 paths are supported"))
        })
        .collect::<Result<_>>()?;
    if let [flag, profile] = args.as_slice() {
        let root = PathBuf::from(profile);
        ensure!(flag == "--profile" && root.is_absolute(), USAGE);
        return open(&root);
    }
    if matches!(args.as_slice(), [flag] if flag=="--help" || flag=="-h") {
        println!("{USAGE}");
        return Ok(());
    }
    let [flag, profile, cmd, rest @ ..] = args.as_slice() else {
        bail!(USAGE)
    };
    ensure!(
        flag == "--profile" && Path::new(profile).is_absolute(),
        USAGE
    );
    let root = Path::new(profile);
    // The way back when the newer window cannot be used at all.
    if cmd == "back" && rest.is_empty() {
        let user = startup::shell_mode(root)?;
        let before = change::look(root, user).before;
        let pair = before.context(
            "Nothing was changed: this profile was not upgraded, or the build from before is \
             not beside this one",
        )?;
        change::change(root, user, &pair, change::Way::Back)?;
        println!(
            "Now open {}",
            pair.folder.join(ottiri_pair::WINDOW).display()
        );
        return Ok(());
    }
    let mut client = connect(root)?;
    let state = ottiri_profile::inspect(root)?.xdg_state;
    let id = match (cmd.as_str(), rest) {
        ("dismiss", [id]) => {
            let id = Uuid::parse_str(id)?;
            fs::remove_file(state.join(format!("opening-{id}"))).context("No such open record")?;
            return Ok(());
        }
        ("list", []) => {
            let sessions = client.list()?;
            for session in &sessions {
                println!(
                    "{}\t{}\t{}\t{}",
                    session.id,
                    if session.running { "running" } else { "ended" },
                    label(&session.title),
                    label(&session.cwd)
                );
            }
            for entry in fs::read_dir(&state)? {
                let name = entry?.file_name();
                if let Some(id) = name
                    .to_string_lossy()
                    .strip_prefix("opening-")
                    .and_then(|v| Uuid::parse_str(v).ok())
                {
                    if sessions.iter().any(|session| session.id == id) {
                        let _ = fs::remove_file(state.join(&name));
                        continue;
                    }
                    eprintln!(
                        "Unconfirmed open: {id}. Check the list before starting another shell."
                    );
                }
            }
            return Ok(());
        }
        ("end", [id]) => {
            client
                .close(Uuid::parse_str(id)?)
                .map_err(|error| match format!("{error:#}") {
                    said if said.contains(ottiri_protocol::msg::PERSISTENT) => {
                        error.context("Not ended. To end it anyway: end SESSION --persistent")
                    }
                    _ => error,
                })?;
            return Ok(());
        }
        ("end", [id, sure]) if sure == "--persistent" => {
            client.end_persistent(Uuid::parse_str(id)?)?;
            return Ok(());
        }
        ("attach", [id]) => Uuid::parse_str(id)?,
        ("new", [dir] | [dir, _]) => {
            let cwd =
                ottiri_platform::files::canonical(dir).context("Project directory not found")?;
            ensure!(cwd.is_dir(), "Project is not a directory");
            let shell = match rest.get(1) {
                Some(path) => checked_shell(PathBuf::from(path))?,
                None => shell()?,
            };
            let id = Uuid::new_v4();
            let intent = open_intent(&state, id)?;
            eprintln!("Opening {id}");
            if let Err(error) = client.open_shell(id, &cwd, &shell) {
                if error.is::<ottiri_client::Refused>() {
                    let _ = fs::remove_file(intent);
                    return Err(error.context("Host refused the new terminal"));
                }
                return Err(
                    error.context(format!("Could not confirm {id}. Check list; not retried"))
                );
            }
            if let Err(e) = fs::remove_file(intent)
                && e.kind() != std::io::ErrorKind::NotFound
            {
                eprintln!("Opened {id}; cannot remove recovery record: {e}");
            }
            id
        }
        _ => bail!(USAGE),
    };
    let (reader, writer) = client
        .attach(id)
        .context("Cannot attach to this Terminal")?;
    ottiri_terminal::run(&format!("Ottiri · {id}"), move |wake| {
        Ok(Box::new(transport::Connection::new(reader, writer, wake)))
    })
    .map_err(|e| anyhow::anyhow!("Terminal {id} detached: {e}"))
}

#[cfg(test)]
#[path = "main_properties.rs"]
mod properties;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn open_intent_cannot_be_overwritten() {
        let id = Uuid::new_v4();
        let root = env::temp_dir().join(id.to_string());
        fs::create_dir(&root).unwrap();
        let path = open_intent(&root, id).unwrap();
        assert!(open_intent(&root, id).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap().trim(), id.to_string());
        fs::remove_file(path).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
