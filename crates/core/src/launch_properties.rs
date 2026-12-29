//! Properties of starting a Terminal that fixed bugs left behind.

use super::*;
#[cfg(unix)]
use crate::testutil::path_str;
use crate::testutil::Fixture;
use proptest::prelude::*;

fn agent() -> impl Strategy<Value = Option<String>> {
    proptest::option::of(prop::sample::select(vec![
        "claude",
        "codex",
        "pi",
        "cursor",
        "opencode",
        "antigravity",
    ]))
    .prop_map(|a| a.map(str::to_string))
}

/// The file that npm makes for it.
const CLAUDE: &str = if cfg!(windows) {
    "claude.cmd"
} else {
    "claude"
};

proptest! {
    /// Bug: a Terminal of a Host that runs without a terminal had no TERM: no colours, and
    /// `clear` failed. Every Terminal says what it is, whatever it runs.
    #[test]
    fn every_terminal_names_its_kind(
        agent in agent(), raw in any::<bool>(), session in proptest::option::of("[a-f0-9]{8}"),
        skip in proptest::option::of(any::<bool>()),
    ) {
        let fx = Fixture::new();
        let spec = LaunchSpec {
            agent, session_id: session, skip_permissions: skip, cwd: "/p".into(),
            shell_mode: raw.then(|| "raw".into()), ..Default::default()
        };
        let plan = plan_command(&fx.ctx(), &spec).unwrap();
        // Not by what this test itself inherited.
        prop_assert!(plan.env.contains(&("TERM".into(), "xterm-256color".into())));
        let cmd = plan.to_command_builder();
        prop_assert_eq!(cmd.get_env("TERM").unwrap(), "xterm-256color");
        prop_assert_eq!(cmd.get_env("COLORTERM").unwrap(), "truecolor");
    }

    /// Bug: Ottiri started inside a Terminal of another Ottiri passed that Terminal's variables
    /// on, so its own shells reported to the outer one. None of them get through, and nothing else
    /// is lost.
    #[test]
    fn a_terminal_inherits_nothing_of_an_outer_ottiri(
        own in proptest::collection::vec((prop::sample::select(vec![
            TERMINAL_ID_ENV, TERMINAL_KEY_ENV, EVENT_SOCKET_ENV, EVENT_EXE_ENV,
            crate::open_url::BROWSER_ID_ENV, "APPIMAGE", "APPDIR", "OWD"]), "[a-z0-9.]{1,12}"), 0..8),
        other in proptest::collection::hash_map("MY_[A-Z]{1,6}", "[a-z]{0,6}", 0..4),
    ) {
        let mut cmd = CommandBuilder::new("bash");
        for (k, v) in &own {
            cmd.env(k, v);
        }
        for (k, v) in &other {
            cmd.env(k, v);
        }
        clear_inherited_hooks(&mut cmd);
        for (k, _) in &own {
            prop_assert!(cmd.get_env(k).is_none(), "{k}");
        }
        for (k, v) in &other {
            prop_assert_eq!(cmd.get_env(k).unwrap(), v.as_str());
        }
    }

    /// Bug: a first message of one word, such as `update`, ran the agent's command of that name,
    /// and one that begins with a dash was read as an option. The message is the last argument,
    /// behind `--`, never a bare word, and the agent gets all of it.
    #[test]
    fn a_first_message_is_never_a_command(
        codex in any::<bool>(), skip in any::<bool>(),
        message in prop_oneof!["update|resume|mcp|exec|--version|-c", "-{0,2}[a-zä]{1,8}", "[^\0]{1,20}"],
    ) {
        prop_assume!(!message.trim().is_empty());
        let fx = Fixture::new();
        let spec = LaunchSpec {
            agent: Some(if codex { "codex" } else { "claude" }.into()), cwd: "/p".into(),
            skip_permissions: Some(skip), ..Default::default()
        };
        let plan = plan_command_first(&fx.ctx(), &spec, None, Some(&message)).unwrap();
        let [.., separator, word] = &plan.args[..] else { panic!("{:?}", plan.args) };
        prop_assert_eq!(separator, "--");
        prop_assert_eq!(plan.args.iter().filter(|a| *a == "--").count(), 1);
        prop_assert!(word.contains(char::is_whitespace));
        let rest = word.strip_prefix(message.as_str());
        prop_assert!(matches!(rest, Some("" | " ")), "{word:?}");
    }

    /// Bug: a Claude Code session of a project opened through a link was not found, because Claude
    /// Code files it under the real folder, and the Terminal began a new one. It resumes by either
    /// path, and a session that is nowhere is new.
    #[cfg(unix)]
    #[test]
    fn a_session_is_found_through_a_link(
        folder in "[a-zA-Z0-9._ ä-]{0,8}[a-z]", link in "[A-Z]{1,8}", real in any::<bool>(), exists in any::<bool>(),
    ) {
        let fx = Fixture::new();
        let root = fx.home().canonicalize().unwrap().join("w");
        let (folder, link) = (root.join(folder), root.join("links").join(link));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&folder, &link).unwrap();
        if exists {
            let filed = encode_project_name(&path_str(if real { &folder } else { &link }));
            fx.write(format!("home/.claude/projects/{filed}/abc.jsonl"), "");
        }
        let args = resume_args(&fx.ctx(), "claude", Some("abc"), &path_str(&link));
        prop_assert_eq!(args, vec![if exists { "--resume" } else { "--session-id" }, "abc"]);
    }

    /// Bug: an agent that another agent opened ran whatever `claude` the project had, when PATH
    /// held a relative entry. Only a full path in PATH counts, and the first one that has it.
    #[test]
    fn an_opened_agent_runs_from_a_full_path(
        entries in proptest::collection::vec((prop_oneof![if cfg!(windows) { "C:(/[a-c]{1,2}){1,2}" } else { "(/[a-c]{1,2}){1,2}" }, "(\\./)?[a-c]{0,2}", "\\.\\."], any::<bool>()), 0..8),
    ) {
        let has = |p: &Path| entries.iter().any(|(dir, has)| *has && Path::new(dir).join(CLAUDE) == p);
        let found = resolve_on_path("claude", entries.iter().map(|e| PathBuf::from(&e.0)), &has);
        let want = entries.iter().map(|e| Path::new(&e.0)).filter(|d| d.is_absolute())
            .map(|d| d.join(CLAUDE)).find(|p| has(p));
        prop_assert_eq!(found.ok().map(PathBuf::from), want);
    }
}
