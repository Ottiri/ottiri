#[path = "ottirid/bridge.rs"]
mod bridge;
#[path = "ottirid/build_pin.rs"]
mod build_pin;
#[path = "ottirid/moving.rs"]
mod moving;

use ottiri_pair::feed::LOCAL_FEED_ENV;
use ottiri_protocol::ring::relay::transport::{
    is_refused, restrict_to_local_relay, LOCAL_RELAY_ENV,
};
use std::ffi::OsString;
use std::path::PathBuf;

const INTERNAL_PROFILE: &str = "OTTIRID_INTERNAL_PROFILE";
const INTERNAL_PID: &str = "OTTIRID_INTERNAL_PID";
const INTERNAL_USER_SHELL_ENV: &str = "OTTIRID_INTERNAL_USER_SHELL_ENV";
const INTERNAL_LOCAL_RELAY: &str = "OTTIRID_INTERNAL_LOCAL_RELAY";
const INTERNAL_LOCAL_FEED: &str = "OTTIRID_INTERNAL_LOCAL_UPDATES";
const USAGE: &str = "usage: ottirid [--user-shell-env] --profile ABSOLUTE_PATH serve\n       ottirid --profile ABSOLUTE_PATH upgrade --from ORIGINAL_OTTIRID\n       ottirid --profile ABSOLUTE_PATH update\n       ottirid --profile ABSOLUTE_PATH rollback --to ORIGINAL_OTTIRID\n       ottirid --profile ABSOLUTE_PATH pair --relay wss://RELAY\n       ottirid connect\n       ottirid --version\n       ottirid licenses";
const RESTORED_VARIABLES: [(&str, &str, &str); 7] = [
    (
        ottiri_platform::HOME,
        "OTTIRID_INTERNAL_ORIGINAL_HOME_SET",
        "OTTIRID_INTERNAL_ORIGINAL_HOME",
    ),
    (
        "XDG_RUNTIME_DIR",
        "OTTIRID_INTERNAL_ORIGINAL_XDG_RUNTIME_DIR_SET",
        "OTTIRID_INTERNAL_ORIGINAL_XDG_RUNTIME_DIR",
    ),
    (
        "XDG_CONFIG_HOME",
        "OTTIRID_INTERNAL_ORIGINAL_XDG_CONFIG_HOME_SET",
        "OTTIRID_INTERNAL_ORIGINAL_XDG_CONFIG_HOME",
    ),
    (
        "XDG_DATA_HOME",
        "OTTIRID_INTERNAL_ORIGINAL_XDG_DATA_HOME_SET",
        "OTTIRID_INTERNAL_ORIGINAL_XDG_DATA_HOME",
    ),
    (
        "XDG_CACHE_HOME",
        "OTTIRID_INTERNAL_ORIGINAL_XDG_CACHE_HOME_SET",
        "OTTIRID_INTERNAL_ORIGINAL_XDG_CACHE_HOME",
    ),
    (
        "XDG_STATE_HOME",
        "OTTIRID_INTERNAL_ORIGINAL_XDG_STATE_HOME_SET",
        "OTTIRID_INTERNAL_ORIGINAL_XDG_STATE_HOME",
    ),
    (
        "NO_PROXY",
        "OTTIRID_INTERNAL_ORIGINAL_NO_PROXY_SET",
        "OTTIRID_INTERNAL_ORIGINAL_NO_PROXY",
    ),
];

/// The commands a Host starts itself with inside its Terminals: agent status hooks, the
/// agents' MCP server and the link opener. Only with the Host's socket given: without one
/// they would look for the Host of the user's home, which can be another one.
fn is_terminal_helper(args: &[OsString], in_terminal: bool) -> bool {
    let Some(command) = args.first().and_then(|command| command.to_str()) else {
        return false;
    };
    let options = args[1..].iter().take_while(|arg| *arg != "--");
    matches!(command, "event" | "inbox" | "mcp" | "open-url")
        && (in_terminal || options.clone().any(|arg| arg == "--socket"))
}

type OriginalEnvironment = Vec<(OsString, Option<OsString>)>;

fn main() {
    std::process::exit(run());
}

fn run() -> i32 {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    if std::env::current_exe().is_ok_and(|it| ottiri_core::open_url::is_browser(&it)) {
        return ottiri_host::cli::terminal_command("open-url", &args).unwrap_or(2);
    }
    if args == [OsString::from("connect")] {
        return bridge::run();
    }
    if is_terminal_helper(&args, std::env::var_os("OTTIRI_EVENT_SOCKET").is_some()) {
        let command = args[0].to_string_lossy();
        return ottiri_host::cli::terminal_command(&command, &args[1..]).unwrap_or(2);
    }
    if let (Some(root), Some(pid), Some(user)) = (
        std::env::var_os(INTERNAL_PROFILE),
        std::env::var_os(INTERNAL_PID),
        std::env::var_os(INTERNAL_USER_SHELL_ENV),
    ) {
        let expected = std::process::id().to_string();
        if args == [OsString::from("serve")] && pid == OsString::from(expected) {
            let user = match user.to_str() {
                Some("0") => false,
                Some("1") => true,
                _ => {
                    eprintln!("ottirid: invalid internal shell environment mode");
                    return 1;
                }
            };
            let original = match read_original_environment() {
                Ok(original) => original,
                Err(error) => {
                    eprintln!("ottirid: {error}");
                    return 1;
                }
            };
            return start(PathBuf::from(root), user, original);
        }
    }

    match args.as_slice() {
        [version] if version == "--version" => {
            let build = serde_json::to_string(&*ottiri_host::build_id::BUILD);
            println!(
                "{{\"version\":\"{}\",\"build\":{}}}",
                env!("CARGO_PKG_VERSION"),
                build.unwrap_or_else(|_| "null".into())
            );
            return 0;
        }
        [licenses] if licenses == "licenses" => {
            print!("{}", ottiri_host::TERMINAL_LICENSES);
            return 0;
        }
        [profile, root, pair, flag, relay]
            if profile == "--profile" && pair == "pair" && flag == "--relay" =>
        {
            return match start_pairing(&PathBuf::from(root), relay) {
                Ok(code) => code,
                Err(error) => {
                    eprintln!("ottirid: cannot pair this profile: {error}");
                    1
                }
            };
        }
        [profile, root, upgrade, from, original]
            if profile == "--profile" && upgrade == "upgrade" && from == "--from" =>
        {
            return change_build(&PathBuf::from(root), |paths| {
                build_pin::upgrade(paths, original.as_ref())
            });
        }
        [profile, root, rollback, to, original]
            if profile == "--profile" && rollback == "rollback" && to == "--to" =>
        {
            return change_build(&PathBuf::from(root), |paths| {
                build_pin::rollback(paths, original.as_ref())
            });
        }
        [profile, root, update] if profile == "--profile" && update == "update" => {
            return moving::update(&PathBuf::from(root));
        }
        _ => {}
    }

    // Internal: this program takes over from an older one, or watches that.
    let (user, rest) = match args.split_first() {
        Some((flag, rest)) if flag == "--user-shell-env" => (true, rest),
        _ => (false, args.as_slice()),
    };
    match rest {
        [profile, root, take, old] if profile == "--profile" && take == moving::TAKE_OVER => {
            return moving::take_over(&PathBuf::from(root), user, old.as_ref());
        }
        [profile, root, watch, pid] if profile == "--profile" && watch == moving::WATCH => {
            return moving::watch(&PathBuf::from(root), user, pid);
        }
        _ => {}
    }

    let (user, root) = match args.as_slice() {
        [profile, root, serve] if profile == "--profile" && serve == "serve" => {
            (false, PathBuf::from(root))
        }
        [flag, profile, root, serve]
            if flag == "--user-shell-env" && profile == "--profile" && serve == "serve" =>
        {
            (true, PathBuf::from(root))
        }
        _ => {
            eprintln!("ottirid: {USAGE}");
            return 2;
        }
    };
    // An update that nobody finished is undone first.
    if let Some(program) = ottiri_pair::change::settle(&root) {
        return moving::become_host(&program, &root, user);
    }
    // An update moved the profile on, and whatever starts the Host still names this program.
    if let Some(program) = ottiri_pair::change::successor(&root) {
        return moving::become_host(&program, &root, user);
    }
    serve(root, user)
}

/// Windows tells nobody the environment of another program.
#[cfg(windows)]
fn take_environment(_: u32) -> anyhow::Result<()> {
    Ok(())
}

/// Take over the environment that the Host with this process ID was started with.
#[cfg(unix)]
fn take_environment(pid: u32) -> anyhow::Result<()> {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    let all: Vec<(OsString, OsString)> = ottiri_platform::process::environment(pid as i32)?
        .iter()
        .filter_map(|pair| {
            let pair = pair.as_bytes();
            let at = pair.iter().position(|&byte| byte == b'=')?;
            let text = |bytes: &[u8]| OsString::from_vec(bytes.to_vec());
            Some((text(&pair[..at]), text(&pair[at + 1..])))
        })
        .collect();
    for (name, _) in std::env::vars_os().collect::<Vec<_>>() {
        std::env::remove_var(name);
    }
    for (name, value) in all {
        std::env::set_var(name, value);
    }
    // A Host keeps what it changed for itself under names of its own.
    if std::env::var_os(INTERNAL_PROFILE).is_some() {
        let original = read_original_environment().map_err(anyhow::Error::msg)?;
        for (name, value) in original.into_iter().chain([
            (
                LOCAL_RELAY_ENV.into(),
                std::env::var_os(INTERNAL_LOCAL_RELAY),
            ),
            (LOCAL_FEED_ENV.into(), std::env::var_os(INTERNAL_LOCAL_FEED)),
        ]) {
            match value {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
    }
    let ours = |name: &OsString| name.to_string_lossy().starts_with("OTTIRID_INTERNAL_");
    let names: Vec<_> = std::env::vars_os().map(|(name, _)| name).collect();
    names
        .iter()
        .filter(|name| ours(name))
        .for_each(|name| std::env::remove_var(name));
    Ok(())
}

/// Set up the environment of the Host, and start it in this process.
fn serve(root: PathBuf, user: bool) -> i32 {
    let original = capture_original_environment();
    let local_relay = std::env::var_os(LOCAL_RELAY_ENV);
    let local_feed = std::env::var_os(LOCAL_FEED_ENV);
    ottiri_platform::process::many_files();
    let prepared = match ottiri_profile::prepare(&root) {
        Ok(profile) => profile,
        Err(error) => {
            eprintln!("ottirid: {error}");
            return 1;
        }
    };
    prepared.daemon_environment().apply_to_current_process();

    let executable = match std::env::current_exe() {
        Ok(path) => path,
        Err(error) => {
            eprintln!("ottirid: cannot locate executable: {error}");
            return 1;
        }
    };
    let mut command = std::process::Command::new(executable);
    command
        .arg("serve")
        .env(INTERNAL_PROFILE, &root)
        .env(INTERNAL_PID, std::process::id().to_string())
        .env(INTERNAL_USER_SHELL_ENV, if user { "1" } else { "0" });
    for (name, value) in [
        (INTERNAL_LOCAL_RELAY, local_relay),
        (INTERNAL_LOCAL_FEED, local_feed),
    ] {
        match value {
            Some(value) => command.env(name, value),
            None => command.env_remove(name),
        };
    }
    write_original_environment(&mut command, &original);
    // The program that takes this place locks the profile itself.
    drop(prepared);
    // Another process would not be the Host that a window started and waits for.
    #[cfg(windows)]
    {
        for (name, value) in command.get_envs() {
            match value {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
        start(root, user, original)
    }
    #[cfg(unix)]
    {
        let error = ottiri_platform::process::replace(&mut command);
        eprintln!("ottirid: cannot enter daemon: {error}");
        1
    }
}

/// Pair this profile's Host as a standalone Ring member with its own new identity: shows a
/// Device Code, which a Desktop or phone already in the Ring approves. A running Host picks
/// the membership up at once. Without one, the lease keeps a Host from starting meanwhile.
fn start_pairing(root: &std::path::Path, relay: &std::ffi::OsStr) -> Result<i32, String> {
    let relay = relay.to_str().ok_or("the Relay address is not text")?;
    let parsed =
        ottiri_protocol::ring::url::RelayUrl::parse(relay).map_err(|error| error.to_string())?;
    if let Some(value) = std::env::var_os(LOCAL_RELAY_ENV) {
        restrict_to_local_relay(&value)?;
    }
    if is_refused(&parsed) {
        return Err("only a Relay on this machine may be used here".into());
    }
    let paths = ottiri_profile::inspect(root).map_err(|error| error.to_string())?;
    // Until this command ends, the profile's build cannot change, Host or no Host.
    let Some(_ring) = ottiri_profile::try_lock_ring(&paths).map_err(|error| error.to_string())?
    else {
        eprintln!("{}", ottiri_host::pair::ALREADY_RUNNING);
        return Ok(1);
    };
    if !build_pin::is_pinned(&paths).map_err(|error| error.to_string())? {
        return Err("start this build's Host on the profile first".into());
    }
    let lease = match ottiri_profile::prepare(root) {
        Ok(prepared) => Some(prepared),
        Err(error) if error.is_live() => None,
        Err(error) => return Err(error.to_string()),
    };
    ottiri_profile::permit_enrollment(&paths, relay).map_err(|error| error.to_string())?;
    ottiri_profile::DaemonEnvironment::for_paths(&paths).apply_to_current_process();
    let host = ottiri_host::paths::resolve(
        &paths.home,
        Some(&paths.xdg_runtime),
        Some(&paths.daemon_socket),
    );
    let options = ottiri_host::cli::Opts {
        relay: Some(relay.into()),
        profile: Some(root.into()),
        ..Default::default()
    };
    let code = ottiri_host::pair::run_pair(&options, &host);
    drop(lease);
    Ok(code)
}

/// Run one offline build change under the profile's exclusive lease. Never creates a profile
/// and never starts a Host.
fn change_build(
    root: &std::path::Path,
    change: impl FnOnce(&ottiri_profile::ProfilePaths) -> std::io::Result<String>,
) -> i32 {
    let result = ottiri_profile::inspect(root)
        .and_then(|_| ottiri_profile::prepare(root))
        .map_err(|e| e.to_string())
        .and_then(|prepared| {
            let _ring = ottiri_profile::lock_ring(prepared.paths()).map_err(|e| e.to_string())?;
            change(prepared.paths()).map_err(|e| e.to_string())
        });
    match result {
        Ok(report) => {
            println!("{report}");
            0
        }
        Err(error) => {
            eprintln!("ottirid: cannot change the profile build: {error}");
            1
        }
    }
}

fn capture_original_environment() -> OriginalEnvironment {
    RESTORED_VARIABLES
        .iter()
        .map(|(name, _, _)| (OsString::from(name), std::env::var_os(name)))
        .collect()
}

fn write_original_environment(command: &mut std::process::Command, original: &OriginalEnvironment) {
    for ((_, present_name, value_name), (_, value)) in RESTORED_VARIABLES.iter().zip(original) {
        match value {
            Some(value) => {
                command.env(present_name, "1").env(value_name, value);
            }
            None => {
                command.env(present_name, "0").env_remove(value_name);
            }
        }
    }
}

fn read_original_environment() -> Result<OriginalEnvironment, String> {
    RESTORED_VARIABLES
        .iter()
        .map(|(name, present_name, value_name)| {
            let value = match std::env::var_os(present_name).as_deref() {
                Some(value) if value == "0" => None,
                Some(value) if value == "1" => Some(
                    std::env::var_os(value_name)
                        .ok_or_else(|| format!("missing internal original {name}"))?,
                ),
                _ => return Err(format!("invalid internal original {name}")),
            };
            Ok((OsString::from(name), value))
        })
        .collect()
}

fn start(root: PathBuf, user: bool, original: OriginalEnvironment) -> i32 {
    // First: the profile's environment has no OTTIRI variables, and no thread may read them.
    let local_relay = std::env::var_os(INTERNAL_LOCAL_RELAY);
    if let Some(value) = &local_relay {
        std::env::remove_var(INTERNAL_LOCAL_RELAY);
        if let Err(error) = restrict_to_local_relay(value) {
            eprintln!("ottirid: {error}");
            return 1;
        }
    }
    let local_feed = std::env::var_os(INTERNAL_LOCAL_FEED);
    std::env::remove_var(INTERNAL_LOCAL_FEED);
    let setting = local_feed.as_ref().and_then(|value| value.to_str());
    ottiri_pair::feed::restrict(setting.map(str::to_owned), local_relay.is_some());
    ottiri_platform::process::many_files();
    let home = original
        .iter()
        .find(|(name, _)| name == ottiri_platform::HOME);
    if let Some((_, Some(home))) = home {
        ottiri_pair::app::of_user(home.into());
    }
    let prepared = match ottiri_profile::prepare(&root) {
        Ok(profile) => profile,
        Err(error) => {
            eprintln!("ottirid: {error}");
            return 1;
        }
    };
    prepared.daemon_environment().apply_to_current_process();
    if let Err(error) = build_pin::check(prepared.paths()) {
        eprintln!("ottirid: cannot use this profile: {error}");
        return 1;
    }
    if let Err(error) = ottiri_profile::activate_shell_mode(prepared.paths(), user, &original) {
        eprintln!("ottirid: {error}");
        return 1;
    }
    if let Err(error) = write_host_identity(prepared.paths()) {
        eprintln!("ottirid: cannot write Host identity: {error}");
        return 1;
    }
    std::env::remove_var(INTERNAL_PROFILE);
    std::env::remove_var(INTERNAL_PID);
    std::env::remove_var(INTERNAL_USER_SHELL_ENV);
    for (_, present_name, value_name) in RESTORED_VARIABLES {
        std::env::remove_var(present_name);
        std::env::remove_var(value_name);
    }

    if let Err(error) = bridge::write_receipt(prepared.paths()) {
        eprintln!("ottirid: cannot write the running receipt: {error}");
        return 1;
    }
    ottiri_host::server::host_update::enable(&root);
    ottiri_host::server::agent_updates::enable(&prepared.paths().xdg_config);
    let code = ottiri_host::serve(&ottiri_host::cli::Opts {
        home: Some(prepared.paths().home.clone()),
        socket: Some(prepared.paths().daemon_socket.clone()),
        ..Default::default()
    });
    // Held as long as the Host served.
    drop(prepared);
    let Some((folder, ring)) = ottiri_host::server::host_update::next() else {
        if code == 0 {
            // Somebody stopped it. A build on trial has not failed by that.
            ottiri_pair::change::end_trial(&root);
        }
        return code;
    };
    // The sessions ended and the locks are free. The new build goes on in this process, with
    // the environment that this one was started with.
    for (name, value) in original.into_iter().chain([
        (LOCAL_RELAY_ENV.into(), local_relay),
        (LOCAL_FEED_ENV.into(), local_feed),
    ]) {
        match value {
            Some(value) => std::env::set_var(name, value),
            None => std::env::remove_var(name),
        }
    }
    moving::go_on(&folder, ring, &root, user)
}

fn write_host_identity(paths: &ottiri_profile::ProfilePaths) -> std::io::Result<()> {
    use ottiri_platform::files::{self, Open as _};
    use std::io::Write;
    use std::time::{SystemTime, UNIX_EPOCH};

    let own = ottiri_platform::process::program(std::process::id() as i32)?;
    let (volume, number) = files::identity(&std::fs::File::open(own)?)?;
    let body = format!("{} {volume} {number}\n", std::process::id());
    let receipt = paths.xdg_state.join("host.identity");
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let temporary = paths
        .xdg_state
        .join(format!(".host.identity.{}.{nonce}.tmp", std::process::id()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .private()
        .no_follow()
        .open(&temporary)?;
    let result = (|| {
        file.write_all(body.as_bytes())?;
        file.sync_all()?;
        ottiri_platform::files::replace(&temporary, &receipt)?;
        files::sync_dir(&paths.xdg_state)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}
