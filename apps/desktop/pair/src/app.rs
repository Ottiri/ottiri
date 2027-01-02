//! A build on a Mac is an app: a folder that holds the programs in `Contents/MacOS` and what
//! belongs to its signature around them. The installed one stands alone among other apps, so
//! newer builds go to a folder of their own, each as a whole app. The installed one stays as
//! the way in and the way back.
use std::path::{Path, PathBuf};

/// The app of a build.
const APP: &str = "Ottiri.app";
const PROGRAMS: &str = "Contents/MacOS";
/// Its files beside the programs: the name in the description of a build, and the place seen
/// from the folder of the programs.
pub const PARTS: &[(&str, &str)] = &[
    ("Info.plist", "../Info.plist"),
    ("ottiri.icns", "../Resources/ottiri.icns"),
    ("CodeResources", "../_CodeSignature/CodeResources"),
];

/// Where the file `name` lies, seen from the folder of the programs.
pub fn place(name: &str) -> &Path {
    let part = PARTS.iter().find(|(part, _)| *part == name);
    Path::new(part.map_or(name, |(_, place)| place))
}

/// The app that the programs in `own` belong to.
pub fn around(own: &Path) -> Option<&Path> {
    let app = own.parent()?.parent()?;
    (own.ends_with(PROGRAMS) && app.extension()? == "app").then_some(app)
}

/// The folder of the programs in the app of the build that lies in `folder`.
pub fn programs(folder: &Path) -> PathBuf {
    folder.join(APP).join(PROGRAMS)
}

/// The user's own home, where `HOME` names the one of the profile.
static USER_HOME: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// For a Host: its `HOME` is a folder of the profile, and the window looks for builds in the home
/// of the user.
pub fn of_user(home: PathBuf) {
    let _ = USER_HOME.set(home);
}

fn home() -> Option<PathBuf> {
    let own = USER_HOME.get().cloned();
    own.or_else(|| std::env::var_os("HOME").map(PathBuf::from))
}

/// Where newer builds go.
pub fn builds() -> Option<PathBuf> {
    let home = home()?;
    let builds = home.join("Library/Application Support/Ottiri/builds");
    home.is_absolute().then_some(builds)
}

/// The places where a person puts an app.
pub fn installed() -> Vec<PathBuf> {
    let folders = home().into_iter().chain([PathBuf::from("/")]);
    folders
        .map(|it| programs(&it.join("Applications")))
        .collect()
}

/// Lets the system start the Host when the user signs in. Only for the app that a person
/// installed: a disk image goes away, and a newer build is found from the installed one. The
/// user can switch it off in the settings of the system, and this does not switch it on again.
#[cfg(target_os = "macos")]
pub fn start_at_login() -> anyhow::Result<()> {
    use anyhow::Context;
    let program = std::env::current_exe()?.canonicalize()?;
    let own = program.parent().context("the program has no folder")?;
    if !installed()
        .iter()
        .any(|it| it.canonicalize().is_ok_and(|it| it == own))
    {
        return Ok(());
    }
    let home = std::env::var_os("HOME").context("HOME is not set")?;
    let file = Path::new(&home).join("Library/LaunchAgents/com.ottiri.desktop.plist");
    let entry = login_entry(program.to_str().context("its path is not UTF-8")?);
    if std::fs::read_to_string(&file).is_ok_and(|now| now == entry) {
        return Ok(());
    }
    std::fs::create_dir_all(file.parent().context("no folder")?)?;
    let part = file.with_extension(format!("part-{}", std::process::id()));
    std::fs::write(&part, entry)?;
    Ok(std::fs::rename(&part, &file)?)
}

/// Without `AbandonProcessGroup` the system would end the Host as soon as the program that
/// started it is done, and without `ProcessType` it would slow down everything in its Terminals.
#[cfg(any(target_os = "macos", test))]
fn login_entry(program: &str) -> String {
    let program = program.replace('&', "&amp;").replace('<', "&lt;");
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key><string>com.ottiri.desktop</string>
	<key>AssociatedBundleIdentifiers</key><string>com.ottiri.desktop</string>
	<key>ProgramArguments</key><array><string>{program}</string><string>--host</string></array>
	<key>RunAtLoad</key><true/>
	<key>AbandonProcessGroup</key><true/>
	<key>ProcessType</key><string>Interactive</string>
</dict>
</plist>
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_entry_for_the_login_names_the_program_whatever_its_folder_is_called() {
        let entry = login_entry("/Users/a & <b>/Applications/Ottiri.app/Contents/MacOS/ottiri");
        assert!(entry.contains("<string>/Users/a &amp; &lt;b>/Applications/Ottiri.app/Contents/MacOS/ottiri</string><string>--host</string>"));
    }

    #[test]
    fn an_app_is_known_by_its_form() {
        let programs = programs(Path::new("/b/0123456789ab"));
        assert_eq!(
            around(&programs),
            Some(Path::new("/b/0123456789ab/Ottiri.app"))
        );
        for other in [
            "/b/Contents/MacOS",
            "/b/x/Contents/MacOS",
            "/b/Ottiri.app/MacOS",
            "/",
            "/x",
        ] {
            assert_eq!(around(Path::new(other)), None, "{other}");
        }
        assert_eq!(place("ottirid"), Path::new("ottirid"));
        assert_eq!(place("Info.plist"), Path::new("../Info.plist"));
    }
}
