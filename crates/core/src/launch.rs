use crate::agent_status::{
    hook_agent, HookAgent, EVENT_EXE_ENV, EVENT_SOCKET_ENV, TERMINAL_ID_ENV, TERMINAL_KEY_ENV,
};
pub use crate::agent_surface::AgentSurface;
use crate::claude::encode_project_name;
use crate::ctx::HostCtx;
use crate::startup_params::{self, Refusal, RefusalCode};
use portable_pty::CommandBuilder;
use std::path::{Path, PathBuf};

pub use crate::agent_status::TerminalHooks;
pub use ottiri_protocol::msg::FIRST_MESSAGE_MAX_BYTES;
pub use ottiri_protocol::LaunchSpec;

/// The process a [`LaunchSpec`] resolves to, as plain data. `env` holds only the variables
/// Ottiri sets on top of the inherited environment, in the order they are set.
#[derive(Debug, Clone, PartialEq)]
pub struct CommandPlan {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub cwd: String,
}

impl CommandPlan {
    /// The PTY command for this plan. `CommandBuilder::new` copies the process environment,
    /// so the plan's `env` entries are overrides on top of it.
    pub fn to_command_builder(&self) -> CommandBuilder {
        let mut cmd = CommandBuilder::new(&self.program);
        // On Windows it takes the variables of the registry instead of those of this process.
        #[cfg(windows)]
        {
            cmd.env_clear();
            let all = ottiri_platform::process::environment_for_terminals();
            all.iter().for_each(|(name, value)| cmd.env(name, value));
        }
        for a in &self.args {
            cmd.arg(a);
        }
        clear_inherited_hooks(&mut cmd);
        for (k, v) in &self.env {
            cmd.env(k, v);
        }
        cmd.cwd(&self.cwd);
        cmd
    }
}

/// The variables the AppImage runtime sets for the app it starts, inherited by its children.
pub const APPIMAGE_ENV: [&str; 3] = ["APPIMAGE", "APPDIR", "OWD"];

/// Drops the hook variables this process may have inherited (Ottiri started from a Terminal
/// of another Ottiri): a Terminal without hooks would otherwise report to the outer one. A
/// hooked plan sets its own in `env`. Also drops the AppImage runtime's variables
/// ([`APPIMAGE_ENV`]): a Terminal is not the Ottiri app, and a program in it must never look
/// like it (the Daemon recognises this machine's Ottiri app by `APPIMAGE`).
pub fn clear_inherited_hooks(cmd: &mut CommandBuilder) {
    for k in APPIMAGE_ENV {
        cmd.env_remove(k);
    }
    cmd.env_remove(TERMINAL_ID_ENV);
    cmd.env_remove(TERMINAL_KEY_ENV);
    cmd.env_remove(EVENT_SOCKET_ENV);
    cmd.env_remove(EVENT_EXE_ENV);
    cmd.env_remove(crate::open_url::BROWSER_ID_ENV);
}

/// The program of the agent a spec names (Claude Code when it names none).
pub fn agent_binary(agent: Option<&str>) -> &'static str {
    match agent {
        Some("codex") => "codex",
        Some("pi") => "pi",
        Some("cursor") => "cursor-agent",
        Some("opencode") => "opencode",
        Some("antigravity") => "agy",
        _ => "claude",
    }
}

/// The flag that makes an agent CLI run tools without asking, for the agents that have one.
pub fn permission_flag(agent_bin: &str) -> Option<&'static str> {
    match agent_bin {
        "claude" => Some("--dangerously-skip-permissions"),
        "codex" => Some("--dangerously-bypass-approvals-and-sandbox"),
        _ => None,
    }
}

/// What a Relaunch changes (`term.relaunch`): each setting `None` keeps the Terminal's value,
/// `Some` replaces it. `startup_parameters: Some(vec![])` clears them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RelaunchChange {
    pub skip_permissions: Option<bool>,
    pub startup_parameters: Option<Vec<String>>,
}

impl RelaunchChange {
    /// A change of `skipPermissions` only.
    pub fn skip(skip: bool) -> Self {
        Self {
            skip_permissions: Some(skip),
            startup_parameters: None,
        }
    }
}

/// The spec a Relaunch starts: `spec` with `change` applied. Refused when `change` names no
/// setting, for raw shells, for Terminals with no session to resume (a Relaunch that cannot
/// resume would silently drop the conversation), for turning skip-permissions on (or
/// changing nothing else) on an agent without a [`permission_flag`], and when the resulting
/// Startup Parameters are refused ([`check_startup_parameters`]).
pub fn relaunch_spec(spec: &LaunchSpec, change: &RelaunchChange) -> Result<LaunchSpec, String> {
    if change.skip_permissions.is_none() && change.startup_parameters.is_none() {
        return Err("term.relaunch needs skipPermissions or startupParameters".into());
    }
    if spec.shell_mode.as_deref() == Some("raw") {
        if let Some(first) = change.startup_parameters.iter().flatten().next() {
            return Err(shell_refusal(first));
        }
        return Err("a raw shell has no permission prompts to skip".into());
    }
    if spec.session_id.as_deref().is_none_or(str::is_empty) {
        return Err("no session to resume".into());
    }
    let agent_bin = agent_binary(spec.agent.as_deref());
    let has_flag = permission_flag(agent_bin).is_some();
    if !has_flag && (change.skip_permissions == Some(true) || change.startup_parameters.is_none()) {
        return Err(format!(
            "{agent_bin} has no flag to skip permission prompts"
        ));
    }
    let next = LaunchSpec {
        skip_permissions: match change.skip_permissions {
            Some(skip) if has_flag => Some(skip),
            _ => spec.skip_permissions,
        },
        startup_parameters: match &change.startup_parameters {
            Some(list) => startup_params::normalize(Some(list.clone())),
            None => spec.startup_parameters.clone(),
        },
        ..spec.clone()
    };
    check_startup_parameters(&next)?;
    Ok(next)
}

/// `entry` as a refusal may show it: a recognized credential option of any agent is
/// redacted, whatever the refusal is for.
fn redacted(entry: &str) -> String {
    ["claude", "codex", "pi"]
        .iter()
        .map(|a| startup_params::shown(a, entry))
        .find(|s| s != entry.trim())
        .unwrap_or_else(|| entry.trim().to_string())
}

fn shell_refusal(first: &str) -> String {
    Refusal::new(
        redacted(first),
        RefusalCode::Shell,
        "a shell has no Startup Parameters",
    )
    .into()
}

/// Check `spec`'s Startup Parameters as the planner will: a shell has none, then the entries
/// and the agent's rules (`startup_params::words`). `Ok` without parameters. The Daemon calls
/// it to refuse early.
pub fn check_startup_parameters(spec: &LaunchSpec) -> Result<(), String> {
    parameter_words(spec).map(|_| ())
}

/// The argv words of `spec`'s Startup Parameters.
fn parameter_words(spec: &LaunchSpec) -> Result<Vec<String>, String> {
    let entries = spec.startup_parameters.as_deref().unwrap_or_default();
    let Some(first) = entries.first() else {
        return Ok(Vec::new());
    };
    if spec.shell_mode.as_deref() == Some("raw") {
        return Err(shell_refusal(first));
    }
    Ok(startup_params::words(
        agent_binary(spec.agent.as_deref()),
        entries,
    )?)
}

// Resume args per agent:
//  - Claude: new chats arrive with a pre-allocated UUID and no JSONL on disk → use
//    `--session-id` so Claude creates the session under our UUID (leaving customTitle
//    empty so ai-title can fire). Existing sessions have a JSONL → `--resume`.
//  - Codex:  `codex resume <id>`.
//  - Cursor: `cursor-agent --resume=<id>`.
//  - opencode: `opencode --session <id>` (resolved against the project cwd we spawn in).
//  - Antigravity: `agy --conversation <id>` (conversations are workspace-scoped, so the
//    project cwd we spawn in must match the conversation's recorded workspace — it does,
//    since the session row carries that workspace as its project path).
// Pi 1.3+: --session-id creates or resumes that exact project-scoped ID.
// Other new non-Claude chats carry no session_id (they start unlinked) → spawn bare.
pub fn resume_args(
    ctx: &HostCtx,
    agent_bin: &str,
    session_id: Option<&str>,
    cwd: &str,
) -> Vec<String> {
    resume_args_with(agent_bin, session_id, cwd, &|cwd, sid| {
        claude_jsonl_exists(ctx, cwd, sid)
    })
}

/// Where Claude Code keeps session `sid` of the Project `cwd`; `None` without a home.
pub fn claude_session_file(ctx: &HostCtx, cwd: &str, sid: &str) -> Option<PathBuf> {
    ctx.claude_projects_dir().map(|d| {
        d.join(encode_project_name(cwd))
            .join(format!("{sid}.jsonl"))
    })
}

/// Where Claude Code may keep session `sid` of a Terminal working in `cwd`: under the
/// Project key of `cwd` as given, then of its real path when that differs (Claude Code
/// works in the real directory of a Terminal started through a symlink).
pub fn claude_session_files(ctx: &HostCtx, cwd: &str, sid: &str) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = claude_session_file(ctx, cwd, sid).into_iter().collect();
    if let Ok(real) = ottiri_platform::files::canonical(cwd) {
        let real = real.to_string_lossy();
        if real != cwd {
            if let Some(p) = claude_session_file(ctx, &real, sid) {
                if !v.contains(&p) {
                    v.push(p);
                }
            }
        }
    }
    v
}

/// Whether Claude Code has a session file for `sid` in the Project `cwd` (as given or its
/// real path).
fn claude_jsonl_exists(ctx: &HostCtx, cwd: &str, sid: &str) -> bool {
    claude_session_files(ctx, cwd, sid)
        .iter()
        .any(|p| p.exists())
}

/// [`resume_args`], asking `jsonl_exists(cwd, sid)` whether a Claude session file exists.
fn resume_args_with(
    agent_bin: &str,
    session_id: Option<&str>,
    cwd: &str,
    jsonl_exists: &dyn Fn(&str, &str) -> bool,
) -> Vec<String> {
    let mut v = Vec::new();
    if let Some(sid) = session_id {
        match agent_bin {
            "pi" => {
                v.push("--session-id".into());
                v.push(sid.to_string());
            }
            "codex" => {
                v.push("resume".into());
                v.push(sid.to_string());
            }
            "cursor-agent" => {
                v.push(format!("--resume={}", sid));
            }
            "opencode" => {
                v.push("--session".into());
                v.push(sid.to_string());
            }
            "agy" => {
                v.push("--conversation".into());
                v.push(sid.to_string());
            }
            _ => {
                v.push(if jsonl_exists(cwd, sid) {
                    "--resume".into()
                } else {
                    "--session-id".into()
                });
                v.push(sid.to_string());
            }
        }
    }
    v
}

/// Resolve a terminal tab's launch request to the program, arguments, environment overrides
/// and working directory to spawn in its PTY.
pub fn plan_command(ctx: &HostCtx, spec: &LaunchSpec) -> Result<CommandPlan, String> {
    plan_command_with(ctx, spec, None)
}

/// The words a new chat's first message adds at the end of the agent's argv: `--`, which
/// ends option parsing, then the message. Refused unless `spec` runs Claude Code, Codex or Pi as
/// a new chat (Claude Code: no session or a session with no JSONL yet; Codex: no session),
/// and unless the message is not blank, at most [`FIRST_MESSAGE_MAX_BYTES`] and free of NUL.
///
/// A message without whitespace gets one trailing space: Claude Code's parser (Commander)
/// still runs a subcommand named by the first word after `--` (`claude -- update` updates),
/// and no subcommand name contains whitespace.
///
/// The Daemon calls this to refuse early; the planner checks again against the resume
/// arguments it builds the command from (see [`plan_command_first`]).
pub fn first_message_args(
    ctx: &HostCtx,
    spec: &LaunchSpec,
    msg: &str,
) -> Result<Vec<String>, String> {
    let agent_bin = agent_binary(spec.agent.as_deref());
    let resume = resume_args(ctx, agent_bin, spec.session_id.as_deref(), &spec.cwd);
    first_words(ctx, spec, &resume, msg)
}

/// [`first_message_args`] against `resume`, the resume arguments already resolved for `spec`.
fn first_words(
    ctx: &HostCtx,
    spec: &LaunchSpec,
    resume: &[String],
    msg: &str,
) -> Result<Vec<String>, String> {
    let agent_bin = match spec.direct_agent() {
        Some(a @ ("claude" | "codex" | "pi")) => a,
        _ => return Err("a first message needs Claude Code, Codex or Pi, run directly".into()),
    };
    // Pi opens an existing session and a new one with the same words.
    let exists =
        agent_bin == "pi" && crate::chat::session_file_within(ctx, spec, 100_000).is_some();
    if exists || !(resume.is_empty() || agent_bin != "codex" && resume[0] == "--session-id") {
        return Err("a first message needs a new chat".into());
    }
    if msg.trim().is_empty() {
        return Err("a first message must not be blank".into());
    }
    if msg.len() > FIRST_MESSAGE_MAX_BYTES {
        return Err(format!(
            "a first message is longer than {FIRST_MESSAGE_MAX_BYTES} bytes"
        ));
    }
    if msg.contains('\0') {
        return Err("a first message must not contain NUL".into());
    }
    let mut word = msg.to_string();
    if !word.chars().any(char::is_whitespace) {
        word.push(' ');
    }
    // Pi takes it for a file to read in, also after `--`.
    if agent_bin == "pi" && word.starts_with('@') {
        word.insert(0, ' ');
    }
    Ok(vec!["--".into(), word])
}

/// [`plan_command`], with the agent set up to report its Agent Status through `hooks`. Only
/// agents with hooks (Claude Code, Codex, Pi) outside raw shells get them; the rest plan as
/// without. Claude Code gets `--settings <hooks file>`, Codex its `-c` overrides, both the
/// `OTTIRI_TERMINAL_ID`/`OTTIRI_EVENT_SOCKET` variables. Pi gets its owned `--extension`
/// and helper executable environment.
pub fn plan_command_with(
    ctx: &HostCtx,
    spec: &LaunchSpec,
    hooks: Option<TerminalHooks>,
) -> Result<CommandPlan, String> {
    plan_command_first(ctx, spec, hooks, None)
}

/// [`plan_command_with`], with the agent started on `first`, a new chat's first message
/// (see [`first_message_args`]). Its words come last, after the hook arguments. `first` is
/// not part of `spec`, so it is never persisted, restored or relaunched.
pub fn plan_command_first(
    ctx: &HostCtx,
    spec: &LaunchSpec,
    hooks: Option<TerminalHooks>,
    first: Option<&str>,
) -> Result<CommandPlan, String> {
    plan_command_agent(ctx, spec, hooks, None, first)
}

/// [`plan_command_first`], with the agent given the Ottiri MCP server of `surface`
/// when it takes one ([`AgentSurface::takes`]: Claude Code and Codex). Its arguments go after
/// the hook arguments and before the Startup Parameters, so the user's own options come later.
pub fn plan_command_agent(
    ctx: &HostCtx,
    spec: &LaunchSpec,
    hooks: Option<TerminalHooks>,
    surface: Option<&AgentSurface>,
    first: Option<&str>,
) -> Result<CommandPlan, String> {
    plan_command_inner(ctx, spec, hooks, surface, first, &|cwd, sid| {
        claude_jsonl_exists(ctx, cwd, sid)
    })
}

/// [`plan_command_first`], asking `jsonl_exists` (once) whether a Claude session file exists.
fn plan_command_inner(
    ctx: &HostCtx,
    spec: &LaunchSpec,
    hooks: Option<TerminalHooks>,
    surface: Option<&AgentSurface>,
    first: Option<&str>,
    jsonl_exists: &dyn Fn(&str, &str) -> bool,
) -> Result<CommandPlan, String> {
    let raw = spec.shell_mode.as_deref() == Some("raw");
    let agent_bin = agent_binary(spec.agent.as_deref());
    // The resume check uses the raw cwd, before the empty-cwd fallback below. It is made
    // once: the first message is checked against the same resume arguments the command gets,
    // so a session file appearing meanwhile never pairs `--resume` with a first message.
    let mut agent_args = resume_args_with(
        agent_bin,
        spec.session_id.as_deref(),
        &spec.cwd,
        jsonl_exists,
    );
    let first_words = first
        .map(|msg| first_words(ctx, spec, &agent_args, msg))
        .transpose()?;
    // Startup Parameters: checked once, their words go after every argument Ottiri
    // sets and before a first message's `--`.
    let param_words = parameter_words(spec)?;
    if !raw && spec.skip_permissions == Some(true) {
        if let Some(flag) = permission_flag(agent_bin) {
            // `codex resume` is a subcommand with its own options, so the flag goes after it.
            let at = usize::from(agent_args.first().is_some_and(|a| a == "resume"));
            agent_args.insert(at, flag.to_string());
        }
    }
    let hooked = hook_agent(spec)
        .zip(hooks)
        .filter(|(agent, h)| *agent != HookAgent::Pi || h.hooks.pi_extension.is_some());
    match hooked {
        Some((HookAgent::Claude, h)) => {
            agent_args.push("--settings".into());
            agent_args.push(h.hooks.claude_settings.to_string_lossy().into_owned());
        }
        // Last: `codex resume [flag] <id>` takes `-c` after its positionals too.
        Some((HookAgent::Codex, h)) => agent_args.extend(h.hooks.codex_overrides()),
        Some((HookAgent::Pi, h)) => {
            if let Some(path) = &h.hooks.pi_extension {
                agent_args.push("--extension".into());
                agent_args.push(path.to_string_lossy().into_owned());
            }
        }
        None => {}
    }
    // The Ottiri MCP server, whether or not the hooks are set up.
    if let Some(s) = surface.filter(|_| !raw) {
        agent_args.extend(s.args_for(agent_bin));
    }
    agent_args.extend(param_words);
    // Last: everything after `--` is the message.
    if let Some(words) = first_words {
        agent_args.extend(words);
    }
    let (program, args) = if raw {
        let shell = spec.shell_command.as_deref().filter(|s| !s.is_empty());
        let usual = || match cfg!(windows) {
            true => ottiri_platform::process::usual_shell()
                .display()
                .to_string(),
            false => "bash".into(),
        };
        (shell.map_or_else(usual, str::to_string), vec![])
    } else if spec.exec_from_path == Some(true) {
        // An agent another agent opened (ADR-0012): the executable found on PATH, fully
        // qualified.
        (resolve_on_path_env(agent_bin)?, agent_args)
    } else {
        (agent_bin.to_string(), agent_args)
    };
    let mut env: Vec<(String, String)> = Vec::new();
    // Programs name the terminal they run in by it (Claude Code's telemetry does).
    env.push(("TERM_PROGRAM".into(), "ottiri".into()));
    // The Host inherits no TERM (or the one of the terminal that started it), and without one
    // terminfo consumers fall back to a dumb terminal: no colours, and `clear`/`tput` fail.
    env.push(("TERM".into(), "xterm-256color".into()));
    env.push(("COLORTERM".into(), "truecolor".into()));
    if !raw && agent_bin == "claude" {
        // Claude Code's renderer on the alternate screen, which does not flicker.
        env.push(("CLAUDE_CODE_NO_FLICKER".into(), "1".into()));
        // Synchronized output (DEC 2026): each frame is drawn whole. Claude Code does not
        // detect it for xterm-256color; needs 2.1.129 or later.
        env.push(("CLAUDE_CODE_FORCE_SYNC_OUTPUT".into(), "1".into()));
    }
    if let Some((agent, h)) = hooked {
        if agent == HookAgent::Pi {
            env.push((
                EVENT_EXE_ENV.into(),
                h.hooks.exe.to_string_lossy().into_owned(),
            ));
        }
        env.extend(h.env());
    }
    // Empty cwd → fall back to the user's home directory (raw shells launched from home view).
    let cwd = if spec.cwd.is_empty() {
        ctx.home
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| ".".to_string())
    } else {
        spec.cwd.clone()
    };
    Ok(CommandPlan {
        program,
        args,
        env,
        cwd,
    })
}

/// `bin` as the first executable file named so in the fully qualified `path_entries`, in
/// order: never the working directory, never an empty or relative entry (ADR-0012: an agent
/// another agent opens must not run a Project's planted `claude`).
fn resolve_on_path(
    bin: &str,
    path_entries: impl IntoIterator<Item = PathBuf>,
    is_exec: &dyn Fn(&Path) -> bool,
) -> Result<String, String> {
    path_entries
        .into_iter()
        .filter(|dir| dir.is_absolute())
        .flat_map(|dir| {
            let ends = ottiri_platform::files::PROGRAM_ENDS.iter();
            ends.map(move |end| dir.join(format!("{bin}{end}")))
        })
        .find(|p| is_exec(p))
        .and_then(|p| p.to_str().map(str::to_string))
        .ok_or_else(|| {
            format!("{bin} is not installed in a fully qualified PATH directory of this Host")
        })
}

/// [`resolve_on_path`] against the `PATH` that a Terminal gets.
pub(crate) fn resolve_on_path_env(bin: &str) -> Result<String, String> {
    let all = ottiri_platform::process::environment_for_terminals();
    let path = all.into_iter().find(|(name, _)| match cfg!(windows) {
        true => name.eq_ignore_ascii_case("PATH"),
        false => name == "PATH",
    });
    let path = path.map(|it| it.1).unwrap_or_default();
    resolve_on_path(
        bin,
        std::env::split_paths(&path),
        &ottiri_platform::files::is_program,
    )
}

#[cfg(test)]
#[path = "launch_properties.rs"]
mod properties;

#[cfg(test)]
mod tests {
    use super::*;

    use crate::testutil::Fixture;
    use std::ffi::{OsStr, OsString};

    fn spec(cwd: &str) -> LaunchSpec {
        LaunchSpec {
            cwd: cwd.to_string(),
            ..Default::default()
        }
    }

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn env(v: &[(&str, &str)]) -> Vec<(String, String)> {
        v.iter()
            .map(|(k, val)| (k.to_string(), val.to_string()))
            .collect()
    }

    #[test]
    fn a_plans_own_hook_variables_are_kept() {
        let plan = |env| CommandPlan {
            program: "sh".into(),
            args: vec![],
            env,
            cwd: "/".into(),
        };
        let hooked = plan(vec![
            (TERMINAL_ID_ENV.into(), "inner.2".into()),
            (EVENT_SOCKET_ENV.into(), "/inner.sock".into()),
        ])
        .to_command_builder();
        assert_eq!(hooked.get_env(TERMINAL_ID_ENV), Some(OsStr::new("inner.2")));
        assert_eq!(
            hooked.get_env(EVENT_SOCKET_ENV),
            Some(OsStr::new("/inner.sock"))
        );
    }

    /// Run as a child of [`a_hookless_plan_drops_hook_variables_inherited_by_the_process`],
    /// whose environment carries an outer Terminal's hook variables.
    #[test]
    fn hookless_plan_child() {
        if std::env::var_os("OTTIRI_TEST_HOOKLESS_CHILD").is_none() {
            return;
        }
        assert!(std::env::var_os(TERMINAL_ID_ENV).is_some());
        let cmd = CommandPlan {
            program: "sh".into(),
            args: vec![],
            env: vec![],
            cwd: "/".into(),
        }
        .to_command_builder();
        assert_eq!(cmd.get_env(TERMINAL_ID_ENV), None);
        assert_eq!(cmd.get_env(EVENT_SOCKET_ENV), None);
    }

    #[test]
    fn a_hookless_plan_drops_hook_variables_inherited_by_the_process() {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "launch::tests::hookless_plan_child",
                "--nocapture",
            ])
            .env("OTTIRI_TEST_HOOKLESS_CHILD", "1")
            .env(TERMINAL_ID_ENV, "outer.1")
            .env(EVENT_SOCKET_ENV, "/outer.sock")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "{text}");
        assert!(text.contains("1 passed"), "{text}");
    }

    // Every plan carries the terminal variables first, then `extra`.
    fn plan_env(extra: &[(&str, &str)]) -> Vec<(String, String)> {
        let mut v = env(&[
            ("TERM_PROGRAM", "ottiri"),
            ("TERM", "xterm-256color"),
            ("COLORTERM", "truecolor"),
        ]);
        v.extend(env(extra));
        v
    }

    const CLAUDE_ENV: &[(&str, &str)] = &[
        ("CLAUDE_CODE_NO_FLICKER", "1"),
        ("CLAUDE_CODE_FORCE_SYNC_OUTPUT", "1"),
    ];

    // Checks the PTY command built from a plan: argv is program + args, the cwd is set, and
    // every override is present. Inherited variables are not asserted either way.
    fn assert_builder(plan: &CommandPlan) {
        let cmd = plan.to_command_builder();
        let mut argv: Vec<OsString> = vec![OsString::from(&plan.program)];
        argv.extend(plan.args.iter().map(OsString::from));
        assert_eq!(cmd.get_argv(), &argv);
        assert_eq!(cmd.get_cwd(), Some(&OsString::from(&plan.cwd)));
        for (k, v) in &plan.env {
            assert_eq!(cmd.get_env(k), Some(OsStr::new(v)), "{k}");
        }
    }

    #[test]
    fn launch_claude_new_session_uses_session_id() {
        let fx = Fixture::new();
        let plan = plan_command(
            &fx.ctx(),
            &LaunchSpec {
                session_id: Some("sid-1".into()),
                ..spec("/work/app")
            },
        )
        .unwrap();
        assert_eq!(plan.program, "claude");
        assert_eq!(plan.args, strings(&["--session-id", "sid-1"]));
        assert_eq!(plan.env, plan_env(CLAUDE_ENV));
        assert_eq!(plan.cwd, "/work/app");
        assert_builder(&plan);
    }

    #[test]
    fn launch_claude_existing_session_uses_resume() {
        let fx = Fixture::new();
        let cwd = "/work/my_app";
        fx.write(
            format!(
                "home/.claude/projects/{}/sid-2.jsonl",
                encode_project_name(cwd)
            ),
            "{}\n",
        );
        let plan = plan_command(
            &fx.ctx(),
            &LaunchSpec {
                session_id: Some("sid-2".into()),
                ..spec(cwd)
            },
        )
        .unwrap();
        assert_eq!(plan.program, "claude");
        assert_eq!(plan.args, strings(&["--resume", "sid-2"]));
        assert_eq!(plan.env, plan_env(CLAUDE_ENV));
        assert_builder(&plan);
    }

    #[test]
    fn launch_resume_args_per_agent() {
        let fx = Fixture::new();
        let ctx = fx.ctx();
        let cases: &[(&str, &str, &[&str])] = &[
            ("codex", "codex", &["resume", "id1"]),
            ("cursor", "cursor-agent", &["--resume=id1"]),
            ("opencode", "opencode", &["--session", "id1"]),
            ("antigravity", "agy", &["--conversation", "id1"]),
        ];
        for (agent, bin, args) in cases {
            assert_eq!(agent_binary(Some(agent)), *bin);
            assert_eq!(
                resume_args(&ctx, bin, Some("id1"), "/w"),
                strings(args),
                "{agent}"
            );
            let plan = plan_command(
                &ctx,
                &LaunchSpec {
                    agent: Some(agent.to_string()),
                    session_id: Some("id1".into()),
                    ..spec("/w")
                },
            )
            .unwrap();
            // Only Claude reads the two renderer variables.
            assert_eq!(plan.env, plan_env(&[]), "{agent}");
            assert_eq!(plan.program, *bin);
            assert_eq!(plan.args, strings(args));
        }
        assert_eq!(agent_binary(None), "claude");
        assert_eq!(agent_binary(Some("unknown")), "claude");
        // New non-Claude chats carry no session id and spawn bare.
        assert!(resume_args(&ctx, "codex", None, "/w").is_empty());
    }

    #[test]
    fn launch_raw_mode_spawns_shell_directly() {
        let fx = Fixture::new();
        let ctx = fx.ctx();
        let raw = LaunchSpec {
            shell_mode: Some("raw".into()),
            session_id: Some("ignored".into()),
            ..spec("/w")
        };
        let plan = plan_command(
            &ctx,
            &LaunchSpec {
                shell_command: Some("zsh".into()),
                ..raw.clone()
            },
        )
        .unwrap();
        assert_eq!(plan.program, "zsh");
        assert!(plan.args.is_empty());
        // Raw shells host no claude process, so only the terminal variables are set.
        assert_eq!(plan.env, plan_env(&[]));
        assert_builder(&plan);

        let default = plan_command(&ctx, &raw).unwrap();
        let expected = match cfg!(windows) {
            true => ottiri_platform::process::usual_shell(),
            false => "bash".into(),
        };
        assert_eq!(default.program, expected);
        assert!(default.args.is_empty());
        assert_builder(&default);
    }

    #[test]
    fn launch_empty_cwd_falls_back_to_home_then_dot() {
        let fx = Fixture::new();
        let plan = plan_command(&fx.ctx(), &spec("")).unwrap();
        assert_eq!(plan.cwd, fx.home().to_string_lossy());
        assert_builder(&plan);

        let no_home = HostCtx {
            home: None,
            temp_dir: fx.dir.path().join("tmp"),
        };
        assert_eq!(plan_command(&no_home, &spec("")).unwrap().cwd, ".");
    }

    #[test]
    fn launch_spec_deserializes_frontend_shape() {
        // The `spawn_terminal` invoke arguments minus id, cols, rows and the channels.
        let v = serde_json::json!({
            "sessionId": "sid",
            "cwd": "/w",
            "shellMode": "claude",
            "shellCommand": "bash",
            "agent": "codex",
            "skipPermissions": true,
        });
        let s: LaunchSpec = serde_json::from_value(v).unwrap();
        assert_eq!(
            s,
            LaunchSpec {
                agent: Some("codex".into()),
                session_id: Some("sid".into()),
                cwd: "/w".into(),
                shell_mode: Some("claude".into()),
                shell_command: Some("bash".into()),
                skip_permissions: Some(true),
                startup_parameters: None,
                exec_from_path: None,
            }
        );
        // Optional fields may be missing.
        let s: LaunchSpec = serde_json::from_value(serde_json::json!({"cwd": ""})).unwrap();
        assert_eq!(s, LaunchSpec::default());
    }

    fn skipping(s: LaunchSpec) -> LaunchSpec {
        LaunchSpec {
            skip_permissions: Some(true),
            ..s
        }
    }

    #[test]
    fn launch_skip_permissions_claude_flag() {
        let fx = Fixture::new();
        let cwd = "/work/app";
        let s = skipping(LaunchSpec {
            session_id: Some("sid".into()),
            ..spec(cwd)
        });
        let plan = plan_command(&fx.ctx(), &s).unwrap();
        assert_eq!(
            plan.args,
            strings(&["--dangerously-skip-permissions", "--session-id", "sid"])
        );
        assert_builder(&plan);

        fx.write(
            format!(
                "home/.claude/projects/{}/sid.jsonl",
                encode_project_name(cwd)
            ),
            "{}\n",
        );
        let plan = plan_command(&fx.ctx(), &s).unwrap();
        assert_eq!(
            plan.args,
            strings(&["--dangerously-skip-permissions", "--resume", "sid"])
        );
    }

    #[test]
    fn launch_skip_permissions_codex_after_subcommand() {
        let fx = Fixture::new();
        let codex = |sid: Option<&str>| {
            plan_command(
                &fx.ctx(),
                &skipping(LaunchSpec {
                    agent: Some("codex".into()),
                    session_id: sid.map(str::to_string),
                    ..spec("/w")
                }),
            )
            .unwrap()
            .args
        };
        assert_eq!(
            codex(Some("id1")),
            strings(&[
                "resume",
                "--dangerously-bypass-approvals-and-sandbox",
                "id1"
            ])
        );
        // A new codex chat has no `resume` subcommand: the flag is the only argument.
        assert_eq!(
            codex(None),
            strings(&["--dangerously-bypass-approvals-and-sandbox"])
        );
    }

    #[test]
    fn launch_skip_permissions_ignored_unsupported_and_raw() {
        let fx = Fixture::new();
        let ctx = fx.ctx();
        for agent in ["cursor", "opencode", "antigravity"] {
            let s = LaunchSpec {
                agent: Some(agent.into()),
                session_id: Some("id1".into()),
                ..spec("/w")
            };
            assert_eq!(
                plan_command(&ctx, &skipping(s.clone())).unwrap(),
                plan_command(&ctx, &s).unwrap(),
                "{agent}"
            );
        }
        let raw = LaunchSpec {
            shell_mode: Some("raw".into()),
            shell_command: Some("zsh".into()),
            ..spec("/w")
        };
        let plan = plan_command(&ctx, &skipping(raw)).unwrap();
        assert_eq!(plan.program, "zsh");
        assert!(plan.args.is_empty());
    }

    #[test]
    fn launch_skip_permissions_false_none_unchanged() {
        let fx = Fixture::new();
        let ctx = fx.ctx();
        for agent in ["claude", "codex"] {
            let s = LaunchSpec {
                agent: Some(agent.into()),
                session_id: Some("id1".into()),
                ..spec("/w")
            };
            let off = LaunchSpec {
                skip_permissions: Some(false),
                ..s.clone()
            };
            let expected = resume_args(&ctx, agent_binary(Some(agent)), Some("id1"), "/w");
            assert_eq!(
                plan_command(&ctx, &s).unwrap(),
                plan_command(&ctx, &off).unwrap()
            );
            assert_eq!(plan_command(&ctx, &s).unwrap().args, expected, "{agent}");
        }
    }

    #[test]
    fn relaunch_spec_validation() {
        let base = LaunchSpec {
            agent: Some("codex".into()),
            session_id: Some("id1".into()),
            ..spec("/w")
        };
        assert_eq!(
            relaunch_spec(&base, &RelaunchChange::skip(true)),
            Ok(LaunchSpec {
                skip_permissions: Some(true),
                ..base.clone()
            })
        );
        assert_eq!(
            relaunch_spec(&skipping(base.clone()), &RelaunchChange::skip(false))
                .unwrap()
                .skip_permissions,
            Some(false)
        );
        // Claude is the default agent.
        let claude = LaunchSpec {
            agent: None,
            ..base.clone()
        };
        assert!(relaunch_spec(&claude, &RelaunchChange::skip(true)).is_ok());

        let refused = |s: LaunchSpec| relaunch_spec(&s, &RelaunchChange::skip(true)).unwrap_err();
        assert_eq!(
            refused(LaunchSpec {
                shell_mode: Some("raw".into()),
                ..base.clone()
            }),
            "a raw shell has no permission prompts to skip"
        );
        assert_eq!(
            refused(LaunchSpec {
                agent: Some("cursor".into()),
                ..base.clone()
            }),
            "cursor-agent has no flag to skip permission prompts"
        );
        for sid in [None, Some(String::new())] {
            assert_eq!(
                refused(LaunchSpec {
                    session_id: sid,
                    ..base.clone()
                }),
                "no session to resume"
            );
        }
    }

    // ── Agent hooks ──

    fn hooks() -> crate::agent_status::AgentHooks {
        crate::agent_status::AgentHooks {
            exe: "/opt/x ottiri/ottirid".into(),
            endpoint: "/run/x/daemon.sock".into(),
            claude_settings: "/h/.ottiri/daemon/claude-hooks.json".into(),
            pi_extension: None,
        }
    }

    #[test]
    fn pi_owned_extension_is_optional_and_argv_safe_across_launch_shapes() {
        let fx = Fixture::new();
        let plan_for = |spec: &LaunchSpec, h: &crate::agent_status::AgentHooks| {
            plan_command_inner(
                &fx.ctx(),
                spec,
                Some(TerminalHooks {
                    hooks: h,
                    terminal: TID.parse().unwrap(),
                    run: 3,
                }),
                None,
                None,
                &|_, _| false,
            )
            .unwrap()
        };
        let mut h = hooks();
        let base = LaunchSpec {
            agent: Some("pi".into()),
            session_id: Some("session".into()),
            ..spec("/w")
        };
        let unhooked = plan_for(&base, &h);
        assert!(!unhooked.args.iter().any(|a| a == "--extension"));
        assert!(!unhooked.env.iter().any(|(k, _)| k == EVENT_EXE_ENV));
        let path = "/private/a b/'q';$meta&/pi-status.js";
        h.pi_extension = Some(path.into());
        let plan = plan_for(&base, &h);
        assert!(plan.args.windows(2).any(|a| a == ["--extension", path]));
        assert!(plan.env.iter().any(|(key, _)| key == EVENT_EXE_ENV));

        let raw = plan_for(
            &LaunchSpec {
                shell_mode: Some("raw".into()),
                ..base.clone()
            },
            &h,
        );
        assert!(!raw.env.iter().any(|(k, _)| k == EVENT_EXE_ENV));
        let mut cmd = CommandBuilder::new("pi");
        cmd.env(EVENT_EXE_ENV, "outer-helper");
        clear_inherited_hooks(&mut cmd);
        assert_eq!(cmd.get_env(EVENT_EXE_ENV), None);
    }

    const TID: &str = "6f1c1a8e-0000-4000-8000-000000000001";

    fn hooked(ctx: &HostCtx, s: &LaunchSpec, h: &crate::agent_status::AgentHooks) -> CommandPlan {
        plan_command_with(
            ctx,
            s,
            Some(TerminalHooks {
                hooks: h,
                terminal: TID.parse().unwrap(),
                run: 3,
            }),
        )
        .unwrap()
    }

    fn hook_env() -> Vec<(String, String)> {
        env(&[
            ("OTTIRI_TERMINAL_ID", &format!("{TID}.3")),
            ("OTTIRI_EVENT_SOCKET", "/run/x/daemon.sock"),
        ])
    }

    fn codex_overrides() -> Vec<String> {
        hooks().codex_overrides()
    }

    #[test]
    fn launch_claude_with_hooks_adds_settings_and_env() {
        let fx = Fixture::new();
        let h = hooks();
        let plan = hooked(
            &fx.ctx(),
            &LaunchSpec {
                session_id: Some("sid".into()),
                ..spec("/w")
            },
            &h,
        );
        assert_eq!(plan.program, "claude");
        assert_eq!(
            plan.args,
            strings(&[
                "--session-id",
                "sid",
                "--settings",
                "/h/.ottiri/daemon/claude-hooks.json"
            ])
        );
        let mut want = plan_env(CLAUDE_ENV);
        want.extend(hook_env());
        assert_eq!(plan.env, want);
        assert_builder(&plan);
    }

    #[test]
    fn launch_codex_with_hooks_appends_overrides_after_resume() {
        let fx = Fixture::new();
        let h = hooks();
        let plan = hooked(
            &fx.ctx(),
            &LaunchSpec {
                agent: Some("codex".into()),
                session_id: Some("id1".into()),
                ..spec("/w")
            },
            &h,
        );
        let mut want = strings(&["resume", "id1"]);
        want.extend(codex_overrides());
        assert_eq!(plan.args, want);
        let mut env = plan_env(&[]);
        env.extend(hook_env());
        assert_eq!(plan.env, env);
        // A new chat: the overrides are the only arguments.
        let bare = hooked(
            &fx.ctx(),
            &LaunchSpec {
                agent: Some("codex".into()),
                ..spec("/w")
            },
            &h,
        );
        assert_eq!(bare.args, codex_overrides());
    }

    #[test]
    fn launch_codex_hooks_with_skip_permissions() {
        let fx = Fixture::new();
        let h = hooks();
        let plan = hooked(
            &fx.ctx(),
            &skipping(LaunchSpec {
                agent: Some("codex".into()),
                session_id: Some("id1".into()),
                ..spec("/w")
            }),
            &h,
        );
        let mut want = strings(&[
            "resume",
            "--dangerously-bypass-approvals-and-sandbox",
            "id1",
        ]);
        want.extend(codex_overrides());
        assert_eq!(plan.args, want);
        let claude = hooked(&fx.ctx(), &skipping(spec("/w")), &h);
        assert_eq!(
            claude.args,
            strings(&[
                "--dangerously-skip-permissions",
                "--settings",
                "/h/.ottiri/daemon/claude-hooks.json"
            ])
        );
    }

    #[test]
    fn launch_hooks_ignored_for_raw_and_other_agents() {
        let fx = Fixture::new();
        let ctx = fx.ctx();
        let h = hooks();
        let raw = LaunchSpec {
            shell_mode: Some("raw".into()),
            shell_command: Some("zsh".into()),
            ..spec("/w")
        };
        assert_eq!(hooked(&ctx, &raw, &h), plan_command(&ctx, &raw).unwrap());
        for agent in ["cursor", "opencode", "antigravity"] {
            let s = LaunchSpec {
                agent: Some(agent.into()),
                session_id: Some("id1".into()),
                ..spec("/w")
            };
            assert_eq!(
                hooked(&ctx, &s, &h),
                plan_command(&ctx, &s).unwrap(),
                "{agent}"
            );
        }
    }

    // ── First message ──

    fn first(
        ctx: &HostCtx,
        s: &LaunchSpec,
        h: Option<&crate::agent_status::AgentHooks>,
        msg: &str,
    ) -> CommandPlan {
        plan_command_first(
            ctx,
            s,
            h.map(|h| TerminalHooks {
                hooks: h,
                terminal: TID.parse().unwrap(),
                run: 3,
            }),
            Some(msg),
        )
        .unwrap()
    }

    #[test]
    fn first_message_appended_last_after_hooks() {
        let fx = Fixture::new();
        let ctx = fx.ctx();
        let h = hooks();
        let claude = LaunchSpec {
            session_id: Some("sid".into()),
            ..spec("/w")
        };
        let plan = first(&ctx, &skipping(claude.clone()), Some(&h), "fix the bug");
        assert_eq!(plan.program, "claude");
        assert_eq!(
            plan.args,
            strings(&[
                "--dangerously-skip-permissions",
                "--session-id",
                "sid",
                "--settings",
                "/h/.ottiri/daemon/claude-hooks.json",
                "--",
                "fix the bug"
            ])
        );
        assert_builder(&plan);
        // Without hooks, and with no session at all.
        assert_eq!(
            first(&ctx, &claude, None, "a b").args,
            strings(&["--session-id", "sid", "--", "a b"])
        );
        assert_eq!(
            first(&ctx, &spec("/w"), None, "a b").args,
            strings(&["--", "a b"])
        );
        let codex = LaunchSpec {
            agent: Some("codex".into()),
            ..spec("/w")
        };
        let plan = first(&ctx, &codex, Some(&h), "hello\nworld");
        assert_eq!(plan.program, "codex");
        let mut want = codex_overrides();
        want.extend(strings(&["--", "hello\nworld"]));
        assert_eq!(plan.args, want);
        assert_eq!(
            first(&ctx, &skipping(codex), None, "go on").args,
            strings(&["--dangerously-bypass-approvals-and-sandbox", "--", "go on"])
        );
        // The plan without a message is unchanged.
        assert_eq!(
            plan_command_first(&ctx, &claude, None, None).unwrap(),
            plan_command(&ctx, &claude).unwrap()
        );
    }

    #[test]
    fn first_message_single_word_gets_space() {
        let fx = Fixture::new();
        let ctx = fx.ctx();
        for agent in ["claude", "codex"] {
            let s = LaunchSpec {
                agent: Some(agent.into()),
                ..spec("/w")
            };
            assert_eq!(
                first(&ctx, &s, None, "update").args,
                strings(&["--", "update "]),
                "{agent}"
            );
            // Whitespace anywhere means no subcommand name matches: kept as given.
            assert_eq!(first(&ctx, &s, None, "update\t").args[1], "update\t");
            assert_eq!(first(&ctx, &s, None, " update").args[1], " update");
        }
    }

    #[test]
    fn first_message_leading_dash_after_separator() {
        let fx = Fixture::new();
        let ctx = fx.ctx();
        assert_eq!(
            first(&ctx, &spec("/w"), None, "-rf").args,
            strings(&["--", "-rf "])
        );
        assert_eq!(
            first(&ctx, &spec("/w"), None, "--version please").args,
            strings(&["--", "--version please"])
        );
    }

    #[test]
    fn first_message_refused_for_resume_shell_other_agents_blank_nul_oversize() {
        let fx = Fixture::new();
        let cwd = "/w";
        fx.write(
            format!(
                "home/.claude/projects/{}/old.jsonl",
                encode_project_name(cwd)
            ),
            "{}\n",
        );
        let ctx = fx.ctx();
        let refused = |s: LaunchSpec, msg: &str| {
            let e = first_message_args(&ctx, &s, msg).unwrap_err();
            // The plan is refused too, so nothing starts.
            assert_eq!(
                plan_command_first(&ctx, &s, None, Some(msg)).unwrap_err(),
                e
            );
            e
        };
        let new_chat = refused(
            LaunchSpec {
                session_id: Some("old".into()),
                ..spec(cwd)
            },
            "hi there",
        );
        assert_eq!(new_chat, "a first message needs a new chat");
        assert_eq!(
            refused(
                LaunchSpec {
                    agent: Some("codex".into()),
                    session_id: Some("id1".into()),
                    ..spec(cwd)
                },
                "hi there"
            ),
            "a first message needs a new chat"
        );
        let not_direct = [
            LaunchSpec {
                shell_mode: Some("raw".into()),
                ..spec(cwd)
            },
            LaunchSpec {
                agent: Some("cursor".into()),
                ..spec(cwd)
            },
            LaunchSpec {
                agent: Some("opencode".into()),
                ..spec(cwd)
            },
            LaunchSpec {
                agent: Some("antigravity".into()),
                ..spec(cwd)
            },
            LaunchSpec {
                agent: Some("something-else".into()),
                ..spec(cwd)
            },
        ];
        for s in not_direct {
            assert_eq!(
                refused(s.clone(), "hi there"),
                "a first message needs Claude Code, Codex or Pi, run directly",
                "{s:?}"
            );
        }
        let ok = spec(cwd);
        assert_eq!(refused(ok.clone(), ""), "a first message must not be blank");
        assert_eq!(
            refused(ok.clone(), " \n\t "),
            "a first message must not be blank"
        );
        assert_eq!(
            refused(ok.clone(), "a\0b c"),
            "a first message must not contain NUL"
        );
        let max = "x ".repeat(FIRST_MESSAGE_MAX_BYTES / 2);
        assert_eq!(max.len(), FIRST_MESSAGE_MAX_BYTES);
        assert_eq!(first_message_args(&ctx, &ok, &max).unwrap()[1], max);
        assert!(refused(ok, &format!("{max}x")).contains("longer than 16384 bytes"));
    }

    /// The message rules are the same on every OS (the Unix tests cover them through the
    /// planner).
    #[test]
    fn first_words_rules_unchanged() {
        let ok = spec("/w");
        let none: &[String] = &[];
        let ctx = HostCtx::with_home("/nonexistent-home", "/tmp");
        assert_eq!(
            first_words(&ctx, &ok, none, "a b"),
            Ok(strings(&["--", "a b"]))
        );
        assert_eq!(
            first_words(&ctx, &ok, none, "update"),
            Ok(strings(&["--", "update "]))
        );
        assert_eq!(
            first_words(&ctx, &ok, &strings(&["--session-id", "s"]), "a b"),
            Ok(strings(&["--", "a b"]))
        );
        assert_eq!(
            first_words(&ctx, &ok, &strings(&["--resume", "s"]), "a b").unwrap_err(),
            "a first message needs a new chat"
        );
        assert_eq!(
            first_words(&ctx, &ok, none, " \n").unwrap_err(),
            "a first message must not be blank"
        );
        assert_eq!(
            first_words(&ctx, &ok, none, "a\0 b").unwrap_err(),
            "a first message must not contain NUL"
        );
        let max = "x ".repeat(FIRST_MESSAGE_MAX_BYTES / 2);
        assert!(first_words(&ctx, &ok, none, &max).is_ok());
        assert!(first_words(&ctx, &ok, none, &format!("{max}x"))
            .unwrap_err()
            .contains("longer than 16384 bytes"));
    }

    /// The planner resolves the resume mode once and checks the first message against that
    /// same result, whatever the session file does in between.
    #[test]
    fn first_message_checked_against_the_resume_args_used() {
        let fx = Fixture::new();
        let ctx = fx.ctx();
        let s = LaunchSpec {
            session_id: Some("sid".into()),
            ..spec("/w")
        };
        // The session file "appears" right after the first look (and vanishes after the
        // second): every later look disagrees with the first.
        for first_answer in [false, true] {
            let looks = std::cell::Cell::new(0);
            let exists = |_: &str, _: &str| {
                looks.set(looks.get() + 1);
                if looks.get() == 1 {
                    first_answer
                } else {
                    !first_answer
                }
            };
            let r = plan_command_inner(&ctx, &s, None, None, Some("hi there"), &exists);
            assert_eq!(looks.get(), 1, "one look at the session file");
            if first_answer {
                assert_eq!(r.unwrap_err(), "a first message needs a new chat");
            } else {
                assert_eq!(
                    r.unwrap().args,
                    strings(&["--session-id", "sid", "--", "hi there"])
                );
            }
        }
        // The early check and the plan agree as the file appears.
        assert!(first_message_args(&ctx, &s, "hi there").is_ok());
        fx.write(
            format!(
                "home/.claude/projects/{}/sid.jsonl",
                encode_project_name("/w")
            ),
            "{}\n",
        );
        assert_eq!(
            plan_command_first(&ctx, &s, None, Some("hi there")).unwrap_err(),
            "a first message needs a new chat"
        );
    }
    #[test]
    fn launch_pi_new_and_resume_use_exact_session_id() {
        let fx = Fixture::new();
        let s = LaunchSpec {
            agent: Some("pi".into()),
            session_id: Some("custom-id".into()),
            ..spec("/work")
        };
        for exists in [false, true] {
            let p = plan_command_inner(&fx.ctx(), &s, None, None, None, &|_, _| exists).unwrap();
            assert_eq!(p.args, strings(&["--session-id", "custom-id"]));
        }
        assert_eq!(agent_binary(Some("pi")), "pi");
        assert!(resume_args(&fx.ctx(), "pi", None, "/work").is_empty());
    }

    #[test]
    fn pi_takes_a_first_message_has_no_bypass_and_missing_extension_adds_no_hooks() {
        let fx = Fixture::new();
        let s = LaunchSpec {
            agent: Some("pi".into()),
            skip_permissions: Some(true),
            ..spec("/work")
        };
        assert_eq!(permission_flag("pi"), None);
        let first = |words: &str| first_message_args(&fx.ctx(), &s, words);
        assert_eq!(first("hello there"), Ok(strings(&["--", "hello there"])));
        // Pi would read a file of that name.
        assert_eq!(first("@rea hello"), Ok(strings(&["--", " @rea hello"])));
        let p = plan_command_inner(
            &fx.ctx(),
            &s,
            Some(TerminalHooks {
                hooks: &hooks(),
                terminal: TID.parse().unwrap(),
                run: 3,
            }),
            None,
            None,
            &|_, _| false,
        )
        .unwrap();
        assert_eq!(p.env, plan_env(&[]));
        assert!(p.args.is_empty());
        assert!(relaunch_spec(&s, &RelaunchChange::skip(true)).is_err());
    }

    /// A Terminal started through a symlink: Claude Code keeps its sessions under the real
    /// directory's Project key, and the resume decision looks there too.
    #[cfg(unix)]
    #[test]
    fn claude_session_under_the_real_directory_of_a_symlinked_cwd() {
        let fx = Fixture::new();
        let real = fx.dir.path().join("proj");
        std::fs::create_dir_all(&real).unwrap();
        let link = fx.dir.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let (real, link) = (
            real.to_string_lossy().into_owned(),
            link.to_string_lossy().into_owned(),
        );
        let sid = "aaaaaaaa-0000-4000-8000-000000000001";
        assert!(!claude_jsonl_exists(&fx.ctx(), &link, sid));
        let files = claude_session_files(&fx.ctx(), &link, sid);
        assert_eq!(files.len(), 2);
        let under_real = claude_session_file(&fx.ctx(), &real, sid).unwrap();
        assert_eq!(files[1], under_real);
        std::fs::create_dir_all(under_real.parent().unwrap()).unwrap();
        std::fs::write(&under_real, "{}\n").unwrap();
        assert!(claude_jsonl_exists(&fx.ctx(), &link, sid));
        // A plain directory has one place.
        assert_eq!(
            claude_session_files(&fx.ctx(), &real, sid),
            vec![under_real]
        );
    }

    // ── Startup Parameters ──

    fn with_params(s: LaunchSpec, list: &[&str]) -> LaunchSpec {
        LaunchSpec {
            startup_parameters: Some(strings(list)),
            ..s
        }
    }

    fn plan_inner(
        ctx: &HostCtx,
        s: &LaunchSpec,
        first: Option<&str>,
        jsonl: bool,
    ) -> Result<CommandPlan, String> {
        let h = hooks();
        plan_command_inner(
            ctx,
            s,
            Some(TerminalHooks {
                hooks: &h,
                terminal: TID.parse().unwrap(),
                run: 3,
            }),
            None,
            first,
            &|_, _| jsonl,
        )
    }

    #[test]
    fn params_after_hooks_claude() {
        let fx = Fixture::new();
        let s = with_params(
            LaunchSpec {
                session_id: Some("SID".into()),
                skip_permissions: Some(true),
                ..spec("/w")
            },
            &["--model opus"],
        );
        let p = plan_inner(&fx.ctx(), &s, None, true).unwrap();
        assert_eq!(
            p.args,
            strings(&[
                "--dangerously-skip-permissions",
                "--resume",
                "SID",
                "--settings",
                "/h/.ottiri/daemon/claude-hooks.json",
                "--model",
                "opus"
            ])
        );
    }

    #[test]
    fn params_codex_new_and_resume() {
        let fx = Fixture::new();
        let base = with_params(
            LaunchSpec {
                agent: Some("codex".into()),
                skip_permissions: Some(true),
                ..spec("/w")
            },
            &["-m o3"],
        );
        let overrides = hooks().codex_overrides();
        let p = plan_inner(&fx.ctx(), &base, None, false).unwrap();
        let mut want = strings(&["--dangerously-bypass-approvals-and-sandbox"]);
        want.extend(overrides.clone());
        want.extend(strings(&["-m", "o3"]));
        assert_eq!(p.args, want);
        let resumed = LaunchSpec {
            session_id: Some("SID".into()),
            ..base
        };
        let p = plan_inner(&fx.ctx(), &resumed, None, false).unwrap();
        let mut want = strings(&[
            "resume",
            "--dangerously-bypass-approvals-and-sandbox",
            "SID",
        ]);
        want.extend(overrides);
        want.extend(strings(&["-m", "o3"]));
        assert_eq!(p.args, want);
    }

    #[test]
    fn params_pi_after_extension() {
        let fx = Fixture::new();
        let mut h = hooks();
        h.pi_extension = Some("/x/pi-status.js".into());
        let s = with_params(
            LaunchSpec {
                agent: Some("pi".into()),
                session_id: Some("SID".into()),
                ..spec("/w")
            },
            &["--thinking high"],
        );
        let p = plan_command_inner(
            &fx.ctx(),
            &s,
            Some(TerminalHooks {
                hooks: &h,
                terminal: TID.parse().unwrap(),
                run: 3,
            }),
            None,
            None,
            &|_, _| false,
        )
        .unwrap();
        assert_eq!(
            p.args,
            strings(&[
                "--session-id",
                "SID",
                "--extension",
                "/x/pi-status.js",
                "--thinking",
                "high"
            ])
        );
    }

    #[test]
    fn params_before_first_message() {
        let fx = Fixture::new();
        for agent in ["claude", "codex"] {
            let s = with_params(
                LaunchSpec {
                    agent: Some(agent.into()),
                    session_id: (agent == "claude").then(|| "SID".into()),
                    ..spec("/w")
                },
                &["--model opus"],
            );
            let p = plan_inner(&fx.ctx(), &s, Some("hi there"), false).unwrap();
            let n = p.args.len();
            assert_eq!(
                p.args[n - 4..],
                strings(&["--model", "opus", "--", "hi there"]),
                "{agent}"
            );
        }
    }

    #[test]
    fn params_raw_shell_refused() {
        let fx = Fixture::new();
        let s = with_params(
            LaunchSpec {
                shell_mode: Some("raw".into()),
                ..spec("/w")
            },
            &["--model x"],
        );
        let e = plan_inner(&fx.ctx(), &s, None, false).unwrap_err();
        assert_eq!(Refusal::parse(&e).unwrap().code, RefusalCode::Shell);
        let e = relaunch_spec(
            &LaunchSpec {
                session_id: Some("s".into()),
                ..s.clone()
            },
            &RelaunchChange {
                skip_permissions: None,
                startup_parameters: Some(strings(&["--model x"])),
            },
        )
        .unwrap_err();
        assert_eq!(Refusal::parse(&e).unwrap().code, RefusalCode::Shell);
    }

    #[test]
    fn params_refused_entry_fails_the_plan() {
        let fx = Fixture::new();
        let s = with_params(
            LaunchSpec {
                session_id: Some("SID".into()),
                ..spec("/w")
            },
            &["--model opus", "--resume x"],
        );
        let e = plan_inner(&fx.ctx(), &s, None, false).unwrap_err();
        let r = Refusal::parse(&e).unwrap();
        assert_eq!(
            (r.code, r.entry.as_str()),
            (RefusalCode::Managed, "--resume x")
        );
    }

    #[test]
    fn relaunch_spec_rules() {
        let claude = LaunchSpec {
            session_id: Some("SID".into()),
            startup_parameters: Some(strings(&["--model opus"])),
            ..spec("/w")
        };
        let change = |skip: Option<bool>, params: Option<&[&str]>| RelaunchChange {
            skip_permissions: skip,
            startup_parameters: params.map(strings),
        };
        // None keeps the parameters.
        let next = relaunch_spec(&claude, &change(Some(true), None)).unwrap();
        assert_eq!(next.startup_parameters, claude.startup_parameters);
        assert_eq!(next.skip_permissions, Some(true));
        // Some([]) clears to None; skip absent keeps the spec's.
        let next = relaunch_spec(&skipping(claude.clone()), &change(None, Some(&[]))).unwrap();
        assert_eq!(next.startup_parameters, None);
        assert_eq!(next.skip_permissions, Some(true));
        // Some replaces and trims.
        let next = relaunch_spec(&claude, &change(None, Some(&[" --effort high "]))).unwrap();
        assert_eq!(next.startup_parameters, Some(strings(&["--effort high"])));
        // Neither field: refused.
        assert!(relaunch_spec(&claude, &change(None, None)).is_err());
        // Pi: parameters only is allowed; skip true refused; nothing to change refused.
        let pi = LaunchSpec {
            agent: Some("pi".into()),
            ..claude.clone()
        };
        let next = relaunch_spec(&pi, &change(Some(false), Some(&["--thinking high"]))).unwrap();
        assert_eq!(next.startup_parameters, Some(strings(&["--thinking high"])));
        assert_eq!(next.skip_permissions, None);
        assert_eq!(
            relaunch_spec(&pi, &change(Some(true), Some(&["--thinking high"]))).unwrap_err(),
            "pi has no flag to skip permission prompts"
        );
        assert_eq!(
            relaunch_spec(&pi, &change(Some(false), None)).unwrap_err(),
            "pi has no flag to skip permission prompts"
        );
        // No session: refused.
        let new_chat = LaunchSpec {
            session_id: None,
            ..claude.clone()
        };
        assert_eq!(
            relaunch_spec(&new_chat, &change(None, Some(&["--a"]))).unwrap_err(),
            "no session to resume"
        );
        // A refused entry fails the Relaunch.
        let e = relaunch_spec(&claude, &change(None, Some(&["--resume x"]))).unwrap_err();
        assert_eq!(Refusal::parse(&e).unwrap().code, RefusalCode::Managed);
    }

    /// A raw shell's refusal never echoes a credential.
    #[test]
    fn a_raw_shells_refusal_redacts_credentials() {
        let fx = Fixture::new();
        let raw = with_params(
            LaunchSpec {
                agent: Some("pi".into()),
                session_id: Some("SID".into()),
                shell_mode: Some("raw".into()),
                shell_command: Some("/bin/bash".into()),
                ..spec("/w")
            },
            &["--session x --api-key KEY123"],
        );
        let e = plan_inner(&fx.ctx(), &raw, None, false).unwrap_err();
        assert!(!e.contains("KEY123"), "{e}");
        assert_eq!(Refusal::parse(&e).unwrap().entry, "--api-key …");
    }

    /// ADR-0012: an agent another agent opens runs the executable found on `PATH`, never by
    /// its bare name.
    #[test]
    fn an_agent_opened_by_an_agent_runs_the_resolved_executable() {
        let file = if cfg!(windows) {
            "claude.exe"
        } else {
            "claude"
        };
        let root = Path::new(if cfg!(windows) { r"C:\" } else { "/" });
        let planted = root.join("planted").join(file);
        let agents = root.join("agents");
        let entries = [
            PathBuf::new(),
            "relative".into(),
            root.join("planted"),
            agents.clone(),
        ];
        let is_exec = |p: &Path| p.ends_with(file) && p != planted;
        assert_eq!(
            resolve_on_path("claude", entries.clone(), &is_exec),
            Ok(agents.join(file).to_string_lossy().into_owned())
        );
        assert!(resolve_on_path("codex", entries, &is_exec).is_err());
        let fx = Fixture::new();
        let s = LaunchSpec {
            exec_from_path: Some(true),
            ..spec("/work")
        };
        if let Ok(p) = plan_command(&fx.ctx(), &s) {
            assert!(Path::new(&p.program).is_absolute(), "{}", p.program);
        }
    }

    // ── The Ottiri MCP server in agent launches ──

    fn surface() -> AgentSurface {
        AgentSurface {
            exe: "/opt/x ottiri/ottirid".into(),
            socket: "/run/x/daemon.sock".into(),
        }
    }

    const CLAUDE_MCP: &str = r#"--mcp-config={"mcpServers":{"ottiri":{"args":["mcp","--terminal-only","--socket","/run/x/daemon.sock"],"command":"/opt/x ottiri/ottirid","type":"stdio"}}}"#;

    fn codex_mcp() -> Vec<String> {
        strings(&[
            "-c",
            r#"mcp_servers.ottiri.command="/opt/x ottiri/ottirid""#,
            "-c",
            r#"mcp_servers.ottiri.args=["mcp","--terminal-only","--socket","/run/x/daemon.sock"]"#,
            "-c",
            r#"mcp_servers.ottiri.env_vars=["OTTIRI_TERMINAL_ID","OTTIRI_TERMINAL_KEY"]"#,
        ])
    }

    /// The planner with the surface and the test hooks; `jsonl`: the Claude session file
    /// exists (a resume).
    fn with_surface(
        ctx: &HostCtx,
        s: &LaunchSpec,
        hooked: bool,
        first: Option<&str>,
        jsonl: bool,
    ) -> Result<CommandPlan, String> {
        let h = hooks();
        let sf = surface();
        plan_command_inner(
            ctx,
            s,
            hooked.then_some(TerminalHooks {
                hooks: &h,
                terminal: TID.parse().unwrap(),
                run: 3,
            }),
            Some(&sf),
            first,
            &|_, _| jsonl,
        )
    }

    fn without_surface(
        ctx: &HostCtx,
        s: &LaunchSpec,
        hooked: bool,
        first: Option<&str>,
        jsonl: bool,
    ) -> Result<CommandPlan, String> {
        let h = hooks();
        plan_command_inner(
            ctx,
            s,
            hooked.then_some(TerminalHooks {
                hooks: &h,
                terminal: TID.parse().unwrap(),
                run: 3,
            }),
            None,
            first,
            &|_, _| jsonl,
        )
    }

    /// Claude Code: resume or session id, then the permission flag's place, then the hook
    /// settings, then the one inline `--mcp-config=` word, then the Startup Parameters (a
    /// user's own `--mcp-config` stays after ours, both load), then `--` and the message.
    #[test]
    fn mcp_claude_new_resume_skip_params_first() {
        let fx = Fixture::new();
        let ctx = fx.ctx();
        let s = LaunchSpec {
            session_id: Some("sid".into()),
            skip_permissions: Some(true),
            startup_parameters: Some(strings(&["--model opus", "--mcp-config ./mine.json"])),
            ..spec("/w")
        };
        let p = with_surface(&ctx, &s, true, Some("hi there"), false).unwrap();
        assert_eq!(p.program, "claude");
        assert_eq!(
            p.args,
            strings(&[
                "--dangerously-skip-permissions",
                "--session-id",
                "sid",
                "--settings",
                "/h/.ottiri/daemon/claude-hooks.json",
                CLAUDE_MCP,
                "--model",
                "opus",
                "--mcp-config",
                "./mine.json",
                "--",
                "hi there",
            ])
        );
        // The surface sets no variable: the identity is the Terminal's own environment.
        assert_eq!(
            p.env,
            without_surface(&ctx, &s, true, Some("hi there"), false)
                .unwrap()
                .env
        );
        assert_builder(&p);
        // A resume (Relaunch, restore) gets the same server.
        let p = with_surface(&ctx, &s, true, None, true).unwrap();
        assert_eq!(
            p.args,
            strings(&[
                "--dangerously-skip-permissions",
                "--resume",
                "sid",
                "--settings",
                "/h/.ottiri/daemon/claude-hooks.json",
                CLAUDE_MCP,
                "--model",
                "opus",
                "--mcp-config",
                "./mine.json",
            ])
        );
        // Without hooks (their file failed) the server is still there.
        let p = with_surface(&ctx, &spec("/w"), false, None, false).unwrap();
        assert_eq!(p.args, strings(&[CLAUDE_MCP]));
    }

    /// Codex: after `resume <id>` and the eight hook words come the six server words; a
    /// user's `-c mcp_servers.ottiri.enabled=false` comes last and wins (the opt-out).
    #[test]
    fn mcp_codex_after_resume_positionals() {
        let fx = Fixture::new();
        let ctx = fx.ctx();
        let s = LaunchSpec {
            agent: Some("codex".into()),
            session_id: Some("019a-sid".into()),
            skip_permissions: Some(true),
            startup_parameters: Some(strings(&["-c mcp_servers.ottiri.enabled=false"])),
            ..spec("/w")
        };
        let p = with_surface(&ctx, &s, true, None, false).unwrap();
        let hook_words = codex_overrides();
        assert_eq!(hook_words.len(), 8);
        let mut want = strings(&[
            "resume",
            "--dangerously-bypass-approvals-and-sandbox",
            "019a-sid",
        ]);
        want.extend(hook_words);
        want.extend(codex_mcp());
        want.extend(strings(&["-c", "mcp_servers.ottiri.enabled=false"]));
        assert_eq!(p.program, "codex");
        assert_eq!(p.args, want);
        // A new chat with a first message: the server words come before `--`.
        let s = LaunchSpec {
            agent: Some("codex".into()),
            ..spec("/w")
        };
        let p = with_surface(&ctx, &s, false, Some("go"), false).unwrap();
        let mut want = codex_mcp();
        want.extend(strings(&["--", "go "]));
        assert_eq!(p.args, want);
    }

    /// Agents without a verified per-launch MCP form, and raw shells, plan exactly as without.
    #[test]
    fn mcp_cursor_antigravity_opencode_pi_raw_unchanged() {
        let fx = Fixture::new();
        let ctx = fx.ctx();
        for agent in ["cursor", "antigravity", "opencode", "pi"] {
            let s = LaunchSpec {
                agent: Some(agent.into()),
                ..spec("/w")
            };
            let p = with_surface(&ctx, &s, true, None, false).unwrap();
            assert_eq!(
                p,
                without_surface(&ctx, &s, true, None, false).unwrap(),
                "{agent}"
            );
        }
        let raw = LaunchSpec {
            shell_mode: Some("raw".into()),
            shell_command: Some("bash".into()),
            ..spec("/w")
        };
        let p = with_surface(&ctx, &raw, true, None, false).unwrap();
        assert_eq!(p, without_surface(&ctx, &raw, true, None, false).unwrap());
    }
}
