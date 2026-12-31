//! With the real npm and node, and a package server on this computer. What mise and Homebrew do
//! is played by small scripts that behave as they do.
use super::*;
use std::{
    collections::HashMap,
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::PathBuf,
    process::{Child, Stdio},
    sync::{Arc, Mutex},
};

/// An npm server with versions of Pi, which are given to it as they appear.
struct Registry {
    address: String,
    versions: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    /// Runs once, while a version is downloaded.
    meanwhile: Arc<Mutex<Meanwhile>>,
}

type Meanwhile = Option<Box<dyn FnOnce() + Send>>;

struct Place {
    folder: tempfile::TempDir,
    env: Env,
    npm: Registry,
}

const PI: Agent = Agent::Pi;

impl Registry {
    fn new() -> Self {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", server.local_addr().unwrap());
        let versions = Arc::new(Mutex::new(HashMap::<String, Vec<u8>>::new()));
        let (known, base) = (versions.clone(), address.clone());
        let meanwhile = Arc::new(Mutex::new(Meanwhile::None));
        let next = meanwhile.clone();
        std::thread::spawn(move || {
            for stream in server.incoming().flatten() {
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                let _ = reader.read_line(&mut line);
                let mut rest = String::new();
                while reader.read_line(&mut rest).is_ok_and(|read| read > 2) {
                    rest.clear();
                }
                let path = line.split(' ').nth(1).unwrap_or_default().to_owned();
                if let Some(run) = next
                    .lock()
                    .unwrap()
                    .take_if(|_| path.starts_with("/files/"))
                {
                    run();
                }
                let known = known.lock().unwrap();
                let body = match path.strip_prefix("/files/") {
                    Some(version) => known.get(version).cloned(),
                    None if path.to_lowercase().contains("pi-coding-agent") => {
                        let one = |version: &String| {
                            let it = serde_json::json!({
                                "name": PI.package(), "version": version, "bin": {"pi": "cli.js"},
                                "dist": {"tarball": format!("{base}/files/{version}")},
                            });
                            (version.clone(), it)
                        };
                        let all: serde_json::Map<_, _> = known.keys().map(one).collect();
                        let answer = serde_json::json!({"name": PI.package(), "dist-tags": {}, "versions": all});
                        Some(answer.to_string().into_bytes())
                    }
                    None => None,
                };
                let status = if body.is_some() {
                    "200 OK"
                } else {
                    "404 Not Found"
                };
                let body = body.unwrap_or_default();
                let mut stream = reader.into_inner();
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream
                    .write_all(head.as_bytes())
                    .and_then(|()| stream.write_all(&body));
            }
        });
        Self {
            address,
            versions,
            meanwhile,
        }
    }
}

impl Place {
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let npm = Registry::new();
        let home = folder.path().join("home");
        fs::create_dir(&home).unwrap();
        let mut env = Env {
            vars: std::env::vars_os().collect(),
            home: home.clone(),
        };
        env.vars
            .retain(|it| !it.0.to_string_lossy().to_lowercase().starts_with("npm_"));
        let path = home.to_string_lossy().into_owned();
        let prefix = folder.path().join("npm");
        let commands = if cfg!(windows) {
            prefix.clone()
        } else {
            prefix.join("bin")
        };
        let env = env
            .with("HOME", &path)
            .with("USERPROFILE", &path)
            .with("npm_config_registry", &npm.address)
            .with("npm_config_fetch_retries", "0")
            .with(
                "npm_config_cache",
                &folder.path().join("cache").to_string_lossy(),
            )
            .with("npm_config_update_notifier", "false")
            .first(commands);
        Self { folder, env, npm }
    }

    fn prefix(&self) -> PathBuf {
        self.folder.path().join("npm")
    }

    /// Offer a version. `says` is what it calls itself, and it fails when that is empty.
    fn offer(&self, version: &str, says: &str) {
        let source = self.folder.path().join(format!("source-{version}"));
        fs::create_dir(&source).unwrap();
        let package = serde_json::json!({"name": PI.package(), "version": version, "type": "module", "bin": {"pi": "cli.js"}});
        fs::write(source.join("package.json"), package.to_string()).unwrap();
        fs::write(
            source.join("later.js"),
            format!("console.log('later {version}');"),
        )
        .unwrap();
        fs::write(
            source.join("cli.js"),
            format!(
                "#!/usr/bin/env node\nif ('{says}' === '') {{ console.error('Cannot find module'); process.exit(1); }}\n\
                 if (process.argv[2] === 'session') {{ console.log('open'); process.stdin.once('data', () => import('./later.js').then(() => process.exit(0))); }}\n\
                 else console.log('{says}');\n"
            ),
        )
        .unwrap();
        let mut pack = self.env.command(self.env.which("npm").unwrap());
        pack.current_dir(&source).args(["pack", "--silent"]);
        run(pack, std::time::Duration::from_secs(60)).unwrap();
        let file = fs::read_dir(&source).unwrap().flatten().map(|it| it.path());
        let file = file
            .into_iter()
            .find(|it| it.extension().is_some_and(|it| it == "tgz"))
            .unwrap();
        self.npm
            .versions
            .lock()
            .unwrap()
            .insert(version.into(), fs::read(file).unwrap());
    }

    /// What a person does.
    fn install_by_hand(&self, version: &str) {
        let mut install = self.env.command(self.env.which("npm").unwrap());
        install
            .args(["install", "-g", "--prefix"])
            .arg(self.prefix());
        install.arg(format!("{}@{version}", PI.package()));
        run(install, std::time::Duration::from_secs(60)).unwrap();
    }

    fn listed(&self) -> String {
        let mut list = self.env.command(self.env.which("npm").unwrap());
        list.args(["ls", "-g", "--prefix"]).arg(self.prefix());
        run(list, std::time::Duration::from_secs(60)).unwrap()
    }

    fn pi(&self) -> Install {
        find(PI, &self.env).unwrap()
    }

    fn runs(&self) -> String {
        self.pi().version.unwrap()
    }

    fn session(&self) -> Session {
        Session::new(self.env.command(self.pi().command))
    }

    fn versions(&self) -> Vec<String> {
        let ours = self.prefix().join(if cfg!(windows) {
            "ottiri/pi"
        } else {
            "lib/ottiri/pi"
        });
        let all = fs::read_dir(ours).into_iter().flatten().flatten();
        let mut all: Vec<_> = all
            .map(|it| it.file_name().into_string().unwrap())
            .collect();
        all.sort();
        all
    }
}

struct Session(Child, BufReader<std::process::ChildStdout>);

impl Session {
    fn new(mut command: std::process::Command) -> Self {
        command
            .arg("session")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        let mut child = command.spawn().unwrap();
        let mut said = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        said.read_line(&mut line).unwrap();
        assert_eq!(line.trim(), "open");
        Session(child, said)
    }

    /// It loads a file of its version only now.
    fn goes_on(mut self) -> String {
        self.0.stdin.take().unwrap().write_all(b"go\n").unwrap();
        let mut said = String::new();
        self.1.read_to_string(&mut said).unwrap();
        self.0.wait().unwrap();
        said.trim().into()
    }
}

#[test]
fn an_npm_agent_moves_on_while_its_sessions_keep_their_version() {
    let place = Place::new();
    for version in ["1.0.0", "1.1.0", "1.2.0"] {
        place.offer(version, version);
    }
    place.install_by_hand("1.0.0");
    let kind = place.pi().kind;
    assert!(matches!(kind, Kind::Npm(_)), "{kind:?}");
    let mut replaced = Vec::new();
    let update = |to: &str, replaced: &mut Vec<_>| {
        super::update(PI, &place.pi(), to, &place.env, &mut |it| add(replaced, it)).unwrap();
        assert_eq!(place.runs(), to);
    };

    let first = place.session();
    // One more opens during the download, and still starts the version before.
    let (late, command) = (Arc::default(), place.pi().command);
    let (opened, env) = (
        Arc::<Mutex<Option<Session>>>::clone(&late),
        place.env.clone(),
    );
    *place.npm.meanwhile.lock().unwrap() = Some(Box::new(move || {
        *opened.lock().unwrap() = Some(Session::new(env.command(command)));
    }));
    update("1.1.0", &mut replaced);
    let late = late.lock().unwrap().take().unwrap();
    let second = place.session();
    tidy(&place.env, &mut replaced);
    update("1.2.0", &mut replaced);
    tidy(&place.env, &mut replaced);
    assert_eq!(first.goes_on(), "later 1.0.0");
    tidy(&place.env, &mut replaced);
    assert_eq!(late.goes_on(), "later 1.0.0");
    assert_eq!(second.goes_on(), "later 1.1.0");

    // Only one copy is left beside the present one, and for npm it is its own package.
    tidy(&place.env, &mut replaced);
    assert_eq!(place.versions(), ["1.1.0", "1.2.0"]);
    assert_eq!(place.runs(), "1.2.0");
    assert!(
        place.listed().contains("pi-coding-agent@1.2.0"),
        "{}",
        place.listed()
    );

    assert_eq!(
        may_go_back(PI, &place.pi(), &replaced).as_deref(),
        Some("1.1.0")
    );
    let all = replaced.clone();
    back(PI, &place.env, &all, &mut |it| add(&mut replaced, it)).unwrap();
    assert_eq!(place.runs(), "1.1.0");
    update("1.2.0", &mut replaced);

    // npm itself still works there, and what it installs is found.
    place.install_by_hand("1.0.0");
    assert_eq!(place.runs(), "1.0.0");
    tidy(&place.env, &mut replaced);
    assert_eq!(place.runs(), "1.0.0");
    update("1.2.0", &mut replaced);

    // The same version again, now with a session: that it was replaced before does not matter.
    place.install_by_hand("1.0.0");
    let again = place.session();
    update("1.2.0", &mut replaced);
    tidy(&place.env, &mut replaced);
    assert_eq!(again.goes_on(), "later 1.0.0");
    tidy(&place.env, &mut replaced);
    assert_eq!(place.runs(), "1.2.0");
    assert_eq!(
        may_go_back(PI, &place.pi(), &replaced).as_deref(),
        Some("1.0.0")
    );
    let all = replaced.clone();
    let packages = if cfg!(windows) {
        "ottiri/pi/1.0.0/node_modules"
    } else {
        "lib/ottiri/pi/1.0.0/lib/node_modules"
    };
    let packages = place.prefix().join(packages);
    // One that does not start any more is no way back.
    fs::write(
        packages.join(PI.package()).join("cli.js"),
        "process.exit(1)",
    )
    .unwrap();
    assert!(back(PI, &place.env, &all, &mut |_| ()).is_err());
    assert_eq!(place.runs(), "1.2.0");
    fs::remove_dir_all(packages).unwrap();
    assert_eq!(may_go_back(PI, &place.pi(), &replaced), None);
}

#[test]
fn a_failed_npm_update_leaves_the_working_version() {
    let place = Place::new();
    place.offer("1.0.0", "1.0.0");
    place.offer("1.1.0", "");
    place.offer("1.2.0", "1.0.9");
    place.install_by_hand("1.0.0");
    for (to, why) in [
        ("1.1.0", "Cannot find module"),
        ("1.2.0", "calls itself 1.0.9"),
        ("1.3.0", "npm failed"),
    ] {
        let said = update(PI, &place.pi(), to, &place.env, &mut |_| ()).unwrap_err();
        assert!(said.contains(why), "{to}: {said}");
        assert_eq!(place.runs(), "1.0.0");
        assert_eq!(place.versions(), [""; 0], "{to}");
    }
}

#[test]
fn only_one_ottiri_updates_the_agents_of_an_account() {
    let place = Place::new();
    let first = alone(&place.env).unwrap();
    assert!(alone(&place.env).unwrap_err().contains("another Ottiri"));
    drop(first);
    alone(&place.env).unwrap();
}

#[test]
fn versions_are_read_and_compared_as_numbers() {
    for (said, version) in [
        ("2.1.358 (Claude Code)", "2.1.358"),
        ("codex-cli 0.180.0\n", "0.180.0"),
        ("v1.2.3-beta.4", "1.2.3"),
    ] {
        assert_eq!(version_in(said).as_deref(), Some(version));
    }
    assert_eq!(version_in("no version, only 1.2 and 1.2.3.4"), None);
    assert!(
        is_newer("0.180.0", "0.99.9") && !is_newer("1.2.3", "1.2.3") && !is_newer("x", "1.2.3")
    );
}

#[cfg(unix)]
mod managers {
    use super::*;
    use std::{path::Path, process::Command};

    fn script(path: &Path, text: &str) {
        use std::os::unix::fs::PermissionsExt;
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, format!("#!/bin/sh\n{text}\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn env(home: &Path, folders: &[&str]) -> Env {
        let mut path: Vec<_> = folders.iter().map(|it| home.join(it)).collect();
        path.extend(["/usr/bin".into(), "/bin".into()]);
        let path = std::env::join_paths(path).unwrap();
        Env {
            vars: vec![("PATH".into(), path), ("HOME".into(), home.into())],
            home: home.into(),
        }
    }

    /// `installs/claude/VERSION`, the link `latest`, and shims that lead to mise itself.
    const MISE: &str = r#"
        all="$HOME/.local/share/mise/installs/claude"; now=$(readlink "$all/latest")
        if [ "${0##*/}" = claude ]; then exec "$all/latest/claude" "$@"; fi
        case "$1 $2 $3" in
          "which claude ") echo "$all/latest/claude" ;;
          "ls --json ") echo "{\"node\":[],\"aqua:claude\":[{\"install_path\":\"$all/$now\"}]}" ;;
          "install --yes aqua:claude@latest") to=$(cat "$HOME/to"); mkdir "$all/$to"
            printf '#!/bin/sh\necho %s' "$(cat "$HOME/next")" > "$all/$to/claude"; chmod +x "$all/$to/claude"; ln -sfn "$to" "$all/latest" ;;
          "uninstall --yes aqua:claude@2.0.0") rm -r "$all/2.0.0"; ln -sfn 1.0.0 "$all/latest" ;;
          "prune --yes aqua:claude") for it in "$all"/*.*; do [ "${it##*/}" = "$now" ] || rm -r "$it"; done ;;
          *) echo "unexpected: $*" >&2; exit 1 ;;
        esac"#;

    #[test]
    fn mise_installs_beside_the_version_that_sessions_use() {
        let folder = tempfile::tempdir().unwrap();
        let home = &folder.path().canonicalize().unwrap();
        let mise = home.join(".local/share/mise");
        script(
            &mise.join("installs/claude/1.0.0/claude"),
            "case $1 in wait) read x; echo went on;; *) echo 1.0.0;; esac",
        );
        std::os::unix::fs::symlink("1.0.0", mise.join("installs/claude/latest")).unwrap();
        script(&home.join("bin/mise"), MISE);
        fs::create_dir(mise.join("shims")).unwrap();
        std::os::unix::fs::symlink(home.join("bin/mise"), mise.join("shims/claude")).unwrap();
        let env = env(home, &[".local/share/mise/shims", "bin"]);
        let install = || find(Agent::Claude, &env).unwrap();
        assert_eq!(
            install().kind,
            Kind::Mise {
                mise: home.join("bin/mise"),
                tool: "aqua:claude".into()
            }
        );

        // One that does not start goes away again.
        fs::write(home.join("to"), "2.0.0").unwrap();
        fs::write(home.join("next"), "broken").unwrap();
        assert!(update(Agent::Claude, &install(), "2.0.0", &env, &mut |_| ()).is_err());
        assert_eq!(install().version.as_deref(), Some("1.0.0"));

        let mut open = Command::new(home.join(".local/share/mise/installs/claude/1.0.0/claude"));
        let mut open = open.arg("wait").stdin(Stdio::piped()).spawn().unwrap();
        fs::write(home.join("next"), "2.0.0").unwrap();
        let mut replaced = Vec::new();
        update(Agent::Claude, &install(), "2.0.0", &env, &mut |it| {
            add(&mut replaced, it)
        })
        .unwrap();
        assert_eq!(install().version.as_deref(), Some("2.0.0"));
        // Nobody uses the one between, but mise removes all at once.
        for to in ["3.0.0", "4.0.0"] {
            fs::write(home.join("to"), to).unwrap();
            fs::write(home.join("next"), to).unwrap();
            update(Agent::Claude, &install(), to, &env, &mut |it| {
                add(&mut replaced, it)
            })
            .unwrap();
            assert_eq!(install().version.as_deref(), Some(to));
        }
        tidy(&env, &mut replaced);
        assert!(
            mise.join("installs/claude/1.0.0").exists(),
            "a session still uses it"
        );
        drop(open.stdin.take());
        open.wait().unwrap();
        tidy(&env, &mut replaced);
        assert!(!mise.join("installs/claude/1.0.0").exists() && replaced.is_empty());
    }

    /// A newer Node would start without the agent, so mise must not update "its" tool here.
    #[test]
    fn a_package_in_the_node_of_mise_belongs_to_npm() {
        let folder = tempfile::tempdir().unwrap();
        let home = &folder.path().canonicalize().unwrap();
        let node = home.join(".local/share/mise/installs/node/22.0.0");
        let inside = "lib/node_modules/@openai/codex/bin/codex.js";
        script(&node.join(inside), "echo codex-cli 1.0.0");
        fs::create_dir(node.join("bin")).unwrap();
        std::os::unix::fs::symlink(Path::new("..").join(inside), node.join("bin/codex")).unwrap();
        let text = format!(
            r#"case "$1 $2" in
              "which codex") echo "{0}/bin/codex" ;;
              "ls --json") echo '{{"node":[{{"install_path":"{0}"}}]}}' ;;
              *) exec "{0}/bin/codex" "$@" ;;
            esac"#,
            node.display()
        );
        script(&home.join("bin/mise"), &text);
        let shims = home.join(".local/share/mise/shims");
        fs::create_dir_all(&shims).unwrap();
        std::os::unix::fs::symlink(home.join("bin/mise"), shims.join("codex")).unwrap();
        for first in [
            ".local/share/mise/shims",
            ".local/share/mise/installs/node/22.0.0/bin",
        ] {
            let install = find(Agent::Codex, &env(home, &[first, "bin"])).unwrap();
            assert!(
                matches!(&install.kind, Kind::Npm(npm) if npm.prefix == node),
                "{install:?}"
            );
        }
    }

    #[test]
    fn homebrew_and_claude_update_with_their_own_command() {
        let folder = tempfile::tempdir().unwrap();
        let home = &folder.path().canonicalize().unwrap();
        // A cask, as Claude Code is one.
        script(
            &home.join("brew/Caskroom/claude-code/1.0.0/claude"),
            "echo 1.0.0",
        );
        script(
            &home.join("brew/bin/brew"),
            r#"[ "$*" = "upgrade --cask claude-code" ] && [ "$HOMEBREW_NO_INSTALL_CLEANUP" = 1 ] || exit 1
            printf '#!/bin/sh\necho 2.0.0' > "$HOME/brew/Caskroom/claude-code/1.0.0/claude""#,
        );
        std::os::unix::fs::symlink(
            "../Caskroom/claude-code/1.0.0/claude",
            home.join("brew/bin/claude"),
        )
        .unwrap();
        // The installer of Claude Code.
        script(
            &home.join(".local/share/claude/versions/1.0.0"),
            r#"[ "$1" = update ] && printf '#!/bin/sh\necho 2.0.0' > "$0" || echo 1.0.0"#,
        );
        fs::create_dir_all(home.join(".local/bin")).unwrap();
        std::os::unix::fs::symlink(
            "../share/claude/versions/1.0.0",
            home.join(".local/bin/claude"),
        )
        .unwrap();
        for (folder, words) in [
            ("brew/bin", "Homebrew"),
            (".local/bin", "its own installer"),
        ] {
            let env = env(home, &[folder]);
            let install = find(Agent::Claude, &env).unwrap();
            assert_eq!(
                (install.kind.words().as_str(), install.version.as_deref()),
                (words, Some("1.0.0"))
            );
            update(Agent::Claude, &install, "2.0.0", &env, &mut |_| ()).unwrap();
            assert_eq!(
                find(Agent::Claude, &env).unwrap().version.as_deref(),
                Some("2.0.0")
            );
        }
    }

    #[test]
    fn an_unknown_install_changes_only_by_the_commands_of_the_user() {
        let folder = tempfile::tempdir().unwrap();
        let home = &folder.path().canonicalize().unwrap();
        script(&home.join("tools/codex"), "echo codex-cli 1.0.0");
        let env = env(home, &["tools"]);
        let install = find(Agent::Codex, &env).unwrap();
        assert_eq!(install.kind, Kind::Unknown);
        assert!(update(Agent::Codex, &install, "2.0.0", &env, &mut |_| ()).is_err());
        let line = |it: &str| it.to_owned();
        let why = by_commands(
            &[
                line("true"),
                line("echo not today; false"),
                line("rm tools/codex"),
            ],
            &env,
        );
        assert!(why.unwrap_err().ends_with("not today"));
        by_commands(
            &[
                line("cd tools"),
                line(""),
                line("echo 'echo 2.0.0' >> tools/codex"),
            ],
            &env,
        )
        .unwrap();
        assert!(fs::read_to_string(home.join("tools/codex"))
            .unwrap()
            .contains("2.0.0"));
        assert_eq!(find(Agent::Pi, &env), None);
    }
}
