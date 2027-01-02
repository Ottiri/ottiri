//! Version skew: what this app does with a Host, by the capabilities its Daemon
//! advertises in `hello`, and what this app advertises in its own.
//!
//! - **Fields degrade by their absence.** An older Daemon never sends `agentStatus` or
//!   `lastLine`, so the Inbox shows "No status reported" and the Terminal's title without
//!   asking about `agent.status` or `agent.last-line`. Fields are never gated on a capability.
//! - **Requests, subscriptions and offered actions are gated through [`HostFeatures`]**, the
//!   only place that maps capability names to features. The Rust side (subscribe, attach,
//!   requests) and the app (which views and buttons it offers) read the same record.
//! - **[`MOBILE_CAPABILITIES`]** go in the Mobile's own `hello`: only what this app version
//!   actually handles. A capability is added here with its consumer, never before.
//! - **No protocol overlap** is not a capability: the Host session is `NeedsUpdate`.

use ottiri_protocol::cap;

/// `cap::TERM_FIRST_MESSAGE`.
pub(crate) const TERM_FIRST_MESSAGE: &str = cap::TERM_FIRST_MESSAGE;
/// `cap::TERM_SUBMIT`.
pub(crate) const TERM_SUBMIT: &str = cap::TERM_SUBMIT;
/// `cap::TERM_SUBMIT_FILES`, spelled out: that constant exists only where ottiri-protocol is
/// built for Unix.
pub(crate) const TERM_SUBMIT_FILES: &str = "term.submit-files";

/// What this app version handles, sent in its `hello`. Each entry has a consumer in this
/// version (`caps::tests::every_advertised_capability_has_a_consumer`): `push` comes with
/// push registration, `term.relaunch` with Relaunch, `agent.prompt` with the
/// Permission Prompt buttons, `term.submit` with Chat View replies,
/// `project.sessions` with past sessions, `term.submit-files` with photos,
/// `term.open-existing` with resuming through the Daemon's atomic open,
/// `term.custom-title.mobile` with Rename and Use automatic name,
/// `term.rights.mobile` with Agent access (rights.rs; in effect only when
/// both hellos list it), `push.asks-access` with the push status `asks-access` (the Daemon
/// stores `triggers.asksAccess` only from a connection whose hello lists it).
pub(crate) const MOBILE_CAPABILITIES: &[&str] = &[
    cap::CALL,
    cap::TERM,
    cap::AGENT_STATUS,
    cap::AGENT_LAST_LINE,
    cap::SESSION_STREAM,
    cap::TERM_MOBILE,
    TERM_FIRST_MESSAGE,
    cap::TERM_RELAUNCH,
    cap::AGENT_PROMPT,
    TERM_SUBMIT,
    cap::PROJECT_SESSIONS,
    TERM_SUBMIT_FILES,
    cap::TERM_OPEN_EXISTING,
    cap::PUSH,
    cap::TERM_COMPLETION_ATTENTION,
    cap::TERM_CUSTOM_TITLE_MOBILE,
    cap::TERM_RIGHTS_MOBILE,
    cap::PUSH_ASKS_ACCESS,
    cap::ARTIFACT,
    cap::TERM_STOP,
    cap::TERM_COMMANDS,
    cap::TERM_PERSISTENT,
    cap::PROJECTS,
    cap::ROLES,
    cap::MANAGER,
    cap::AGENT_PI,
    cap::PUSH_NOTICE,
    // An iPhone shows a text for each push and cannot take one that just removes. The tests on a
    // computer stand for Android.
    #[cfg(not(target_os = "ios"))]
    cap::PUSH_SEEN,
];

/// The Mobile features a Host's Daemon supports, from the capabilities in its `hello`. One
/// bool per feature with a consumer; each says what the app does without it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, uniffi::Record)]
pub struct HostFeatures {
    /// The Chat View (`session.stream`). Without it the app offers the Terminal View, or
    /// says to use Ottiri on a computer; the phone never subscribes.
    pub chat_view: bool,
    /// The Terminal View (`term.mobile`). Without it the view says to update Ottiri; the
    /// phone never attaches.
    pub terminal_view: bool,
    /// A new chat with a first message (`term.first-message`, Unix Hosts only). Without it
    /// the Host is not offered for a new chat.
    pub new_chat: bool,
    /// Relaunch (`term.relaunch`). Without it the action is not offered.
    pub relaunch: bool,
    /// Permission Prompt buttons (`agent.prompt`). Without it the Chat View says the agent is
    /// waiting and offers the Terminal View; nothing is sent.
    pub prompt_buttons: bool,
    /// Replies from the Chat View (`term.submit`, Unix Hosts only). Without it the composer
    /// is not offered.
    pub reply: bool,
    /// A Project's past sessions (`project.sessions`). Without it the past-sessions screen
    /// says to update Ottiri; resuming from the Inbox still works.
    pub past_sessions: bool,
    /// A photo with a Chat View reply (`term.submit` and `term.submit-files`, Unix Hosts
    /// only). Without it the photo button is not offered; text replies still are.
    pub photo: bool,
    /// Resuming a past session through the Daemon's atomic open (`term.open-existing`): the
    /// resume asks for the Terminal that already runs the session and opens that one.
    /// Without it the resume is a plain open; the phone's own check of the Host's list is
    /// all that keeps a second agent off the session.
    pub atomic_resume: bool,
    /// Push notifications from the Host (`push`): this phone registers with it on every
    /// session. Without it the Host sends this phone no notifications; Settings names it.
    pub push: bool,
    /// Exact completion identity and best-effort unsent input acknowledgement.
    pub completion_attention: bool,
    /// Renaming a Terminal and restoring its automatic name (`term.custom-title.mobile`).
    /// Without it the actions are not offered; an older Daemon refuses them.
    pub rename: bool,
    /// Rights per Terminal (`agent.control`): the Daemon keeps Links, Control and access
    /// requests and lists them (`TerminalView::rights`). Without it Agent access says to
    /// update ottiri.
    pub rights: bool,
    /// Changing rights from this phone (`term.rights.mobile`). Without it
    /// Agent access is read-only and says to update Ottiri; nothing is sent.
    pub rights_edit: bool,
    /// Artifacts (`artifact`): pages the agents made, listed with their Terminal
    /// (`TerminalView::artifacts`). Without it there are none, and a link says to update Ottiri.
    pub artifacts: bool,
    /// Stopping an agent's turn from the Chat View (`term.stop`). Without it no Stop is offered.
    pub stop: bool,
    /// The skills an agent offers can be listed (`term.commands`).
    pub commands: bool,
    /// Marking a Terminal as persistent (`term.persistent`). Without it the switch is not offered.
    pub persistent: bool,
    /// Projects across Hosts (`projects`). Without it the Host's Terminals are shown by folder,
    /// and they cannot be moved.
    pub projects: bool,
    /// The roles of agents (`roles`). Without it the Host's agents have none and get none.
    pub roles: bool,
    /// An agent can be the project manager (`project-manager`).
    pub manager: bool,
    /// Pi as the other agents (`agent.pi`): its Chat View, a new chat, past sessions. Without
    /// it a Terminal of Pi has the Terminal View only.
    pub pi: bool,
    /// The Host says what the user is told about its sessions, and hears what they saw (`notice`).
    /// Without it the app goes by the Agent Status.
    pub notices: bool,
}

impl HostFeatures {
    /// The features of a Daemon that advertises `caps`.
    pub(crate) fn of(caps: &[String]) -> HostFeatures {
        let has = |c: &str| caps.iter().any(|x| x == c);
        HostFeatures {
            chat_view: has(cap::SESSION_STREAM),
            terminal_view: has(cap::TERM_MOBILE),
            new_chat: has(TERM_FIRST_MESSAGE),
            relaunch: has(cap::TERM_RELAUNCH),
            prompt_buttons: has(cap::AGENT_PROMPT),
            reply: has(TERM_SUBMIT),
            past_sessions: has(cap::PROJECT_SESSIONS),
            // A photo goes with a reply: both are needed (an older Daemon would ignore the
            // files of a `term.submit`).
            photo: has(TERM_SUBMIT) && has(TERM_SUBMIT_FILES),
            atomic_resume: has(cap::TERM_OPEN_EXISTING),
            push: has(cap::PUSH),
            completion_attention: has(cap::TERM_COMPLETION_ATTENTION),
            rename: has(cap::TERM_CUSTOM_TITLE_MOBILE),
            rights: has(cap::AGENT_CONTROL),
            // Rights the phone cannot read cannot be changed from it.
            rights_edit: has(cap::AGENT_CONTROL) && has(cap::TERM_RIGHTS_MOBILE),
            artifacts: has(cap::ARTIFACT),
            stop: has(cap::TERM_STOP),
            commands: has(cap::TERM_COMMANDS),
            persistent: has(cap::TERM_PERSISTENT),
            projects: has(cap::PROJECTS),
            roles: has(cap::ROLES),
            manager: has(cap::MANAGER),
            pi: has(cap::AGENT_PI),
            notices: has(cap::NOTICE),
        }
    }

    /// Whether the feature that capability `c` gates is on, for request paths that name the
    /// capability they need (`request::target`). A name without a feature here is never
    /// allowed: a new gate is added to [`HostFeatures`] first.
    pub(crate) fn allows(&self, c: &str) -> bool {
        match c {
            cap::SESSION_STREAM => self.chat_view,
            cap::TERM_MOBILE => self.terminal_view,
            TERM_FIRST_MESSAGE => self.new_chat,
            cap::TERM_RELAUNCH => self.relaunch,
            cap::AGENT_PROMPT => self.prompt_buttons,
            cap::TERM_STOP => self.stop,
            cap::TERM_COMMANDS => self.commands,
            cap::TERM_PERSISTENT => self.persistent,
            cap::PROJECTS => self.projects,
            cap::ROLES => self.roles,
            cap::MANAGER => self.manager,
            cap::AGENT_PI => self.pi,
            cap::NOTICE => self.notices,
            TERM_SUBMIT => self.reply,
            cap::PROJECT_SESSIONS => self.past_sessions,
            TERM_SUBMIT_FILES => self.photo,
            cap::TERM_OPEN_EXISTING => self.atomic_resume,
            cap::PUSH => self.push,
            cap::TERM_COMPLETION_ATTENTION => self.completion_attention,
            cap::TERM_CUSTOM_TITLE_MOBILE => self.rename,
            cap::AGENT_CONTROL => self.rights,
            cap::TERM_RIGHTS_MOBILE => self.rights_edit,
            cap::ARTIFACT => self.artifacts,
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channel::mobile_sends;
    use crate::types::TerminalView;
    use ottiri_protocol::msg::{AgentStatus, ClientMsg, LastLine, Speaker, TerminalInfo};
    use ottiri_protocol::LaunchSpec;

    fn caps(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    #[cfg(unix)]
    #[test]
    fn first_message_is_the_protocol_name() {
        assert_eq!(TERM_FIRST_MESSAGE, cap::TERM_FIRST_MESSAGE);
        assert_eq!(TERM_SUBMIT, cap::TERM_SUBMIT);
        assert_eq!(TERM_SUBMIT_FILES, cap::TERM_SUBMIT_FILES);
    }

    #[test]
    fn mobile_capabilities_are_protocol_names() {
        for c in MOBILE_CAPABILITIES {
            let known = ottiri_protocol::CAPABILITIES.contains(c)
                // A Mobile's own: never in a Daemon's hello.
                || *c == cap::PUSH_ASKS_ACCESS
                || *c == cap::PUSH_NOTICE
                || *c == cap::PUSH_SEEN
                || *c == TERM_FIRST_MESSAGE
                || *c == TERM_SUBMIT
                || *c == TERM_SUBMIT_FILES;
            assert!(known, "{c} is not an ottiri-protocol capability");
        }
    }

    #[test]
    fn mobile_capabilities_exclude_desktop_only() {
        for c in [cap::HOST_UPDATE, cap::RING, cap::RING_ADMIN] {
            assert!(!MOBILE_CAPABILITIES.contains(&c), "{c}");
        }
    }

    #[test]
    fn features_follow_capabilities() {
        let none = HostFeatures::default();
        let table: [(&[&str], HostFeatures); 22] = [
            (&[], none),
            (
                &[cap::PROJECTS],
                HostFeatures {
                    projects: true,
                    ..none
                },
            ),
            (
                &[cap::ROLES],
                HostFeatures {
                    roles: true,
                    ..none
                },
            ),
            (
                &[cap::MANAGER],
                HostFeatures {
                    manager: true,
                    ..none
                },
            ),
            (
                &[cap::ARTIFACT],
                HostFeatures {
                    artifacts: true,
                    ..none
                },
            ),
            (
                &[cap::AGENT_CONTROL],
                HostFeatures {
                    rights: true,
                    ..none
                },
            ),
            // Editing needs the rights to be listed too.
            (&[cap::TERM_RIGHTS_MOBILE], none),
            (
                &[cap::AGENT_CONTROL, cap::TERM_RIGHTS_MOBILE],
                HostFeatures {
                    rights: true,
                    rights_edit: true,
                    ..none
                },
            ),
            (
                &[cap::TERM_CUSTOM_TITLE_MOBILE],
                HostFeatures {
                    rename: true,
                    ..none
                },
            ),
            (
                &[cap::TERM_COMPLETION_ATTENTION],
                HostFeatures {
                    completion_attention: true,
                    ..none
                },
            ),
            (
                &[cap::SESSION_STREAM],
                HostFeatures {
                    chat_view: true,
                    ..none
                },
            ),
            (
                &[cap::TERM_MOBILE],
                HostFeatures {
                    terminal_view: true,
                    ..none
                },
            ),
            (
                &[TERM_FIRST_MESSAGE],
                HostFeatures {
                    new_chat: true,
                    ..none
                },
            ),
            (
                &[cap::TERM_RELAUNCH],
                HostFeatures {
                    relaunch: true,
                    ..none
                },
            ),
            (
                &[cap::AGENT_PROMPT],
                HostFeatures {
                    prompt_buttons: true,
                    ..none
                },
            ),
            (
                &[TERM_SUBMIT],
                HostFeatures {
                    reply: true,
                    ..none
                },
            ),
            (
                &[cap::PROJECT_SESSIONS],
                HostFeatures {
                    past_sessions: true,
                    ..none
                },
            ),
            (
                &[cap::TERM_OPEN_EXISTING],
                HostFeatures {
                    atomic_resume: true,
                    ..none
                },
            ),
            (&[cap::PUSH], HostFeatures { push: true, ..none }),
            // A photo needs both: files without replies is nothing, replies without files
            // is text only.
            (&[TERM_SUBMIT_FILES], none),
            (
                &[TERM_SUBMIT, TERM_SUBMIT_FILES],
                HostFeatures {
                    reply: true,
                    photo: true,
                    ..none
                },
            ),
            // Unknown and field-only names turn nothing on.
            (
                &[cap::AGENT_STATUS, cap::AGENT_LAST_LINE, "future.thing"],
                none,
            ),
        ];
        for (names, want) in table {
            assert_eq!(HostFeatures::of(&caps(names)), want, "{names:?}");
        }
        let all = HostFeatures::of(&caps(ottiri_protocol::CAPABILITIES));
        assert!(all.chat_view && all.terminal_view && all.relaunch && all.prompt_buttons);
        assert!(all.past_sessions && all.atomic_resume && all.push);
        assert!(all.rights && all.rights_edit);
        #[cfg(unix)]
        assert!(all.new_chat && all.reply && all.photo);
    }

    #[test]
    fn allows_reads_the_features() {
        let f = HostFeatures::of(&caps(&[cap::SESSION_STREAM, TERM_FIRST_MESSAGE]));
        assert!(f.allows(cap::SESSION_STREAM));
        assert!(f.allows(TERM_FIRST_MESSAGE));
        assert!(!f.allows(cap::TERM_MOBILE));
        assert!(!f.allows(cap::TERM_RELAUNCH));
        assert!(!f.allows(cap::AGENT_PROMPT));
        assert!(!f.allows(TERM_SUBMIT));
        let f = HostFeatures::of(&caps(&[TERM_SUBMIT]));
        assert!(f.allows(TERM_SUBMIT));
        assert!(!f.allows(TERM_SUBMIT_FILES));
        assert!(!f.allows(cap::AGENT_PROMPT));
        let f = HostFeatures::of(&caps(&[TERM_SUBMIT, TERM_SUBMIT_FILES]));
        assert!(f.allows(TERM_SUBMIT) && f.allows(TERM_SUBMIT_FILES));
        assert!(!HostFeatures::of(&caps(&[TERM_SUBMIT_FILES])).allows(TERM_SUBMIT_FILES));
        let f = HostFeatures::of(&caps(&[cap::AGENT_PROMPT]));
        assert!(f.allows(cap::AGENT_PROMPT));
        assert!(!f.allows(cap::SESSION_STREAM));
        assert!(!f.allows(cap::PROJECT_SESSIONS));
        assert!(HostFeatures::of(&caps(&[cap::PROJECT_SESSIONS])).allows(cap::PROJECT_SESSIONS));
        assert!(HostFeatures::of(&caps(&[cap::TERM_OPEN_EXISTING])).allows(cap::TERM_OPEN_EXISTING));
        assert!(!f.allows(cap::TERM_OPEN_EXISTING));
        assert!(HostFeatures::of(&caps(&[cap::PUSH])).allows(cap::PUSH));
        assert!(!f.allows(cap::PUSH));
        assert!(HostFeatures::of(&caps(&[cap::TERM_CUSTOM_TITLE_MOBILE]))
            .allows(cap::TERM_CUSTOM_TITLE_MOBILE));
        assert!(!f.allows(cap::TERM_CUSTOM_TITLE_MOBILE));
        let f = HostFeatures::of(&caps(&[cap::AGENT_CONTROL, cap::TERM_RIGHTS_MOBILE]));
        assert!(f.allows(cap::AGENT_CONTROL) && f.allows(cap::TERM_RIGHTS_MOBILE));
        assert!(
            !HostFeatures::of(&caps(&[cap::TERM_RIGHTS_MOBILE])).allows(cap::TERM_RIGHTS_MOBILE)
        );
        // Not a gate the Mobile knows: refused even when advertised.
        let f = HostFeatures::of(&caps(&[cap::HOST_UPDATE]));
        assert!(!f.allows(cap::HOST_UPDATE));
    }

    /// What uses an advertised capability in this app version.
    enum Consumer {
        /// A [`HostFeatures`] gate.
        Feature(fn(&HostFeatures) -> bool),
        /// A [`HostFeatures`] gate that also needs these other capabilities.
        FeatureWith(fn(&HostFeatures) -> bool, &'static [&'static str]),
        /// Requests the Mobile sends (the Daemon gates them on the capability).
        Requests(Vec<ClientMsg>),
        /// A Terminal field the app shows when present.
        Field(fn(&TerminalView) -> bool),
        /// Something this app reads that the Daemon sends only after this capability
        /// (checked by the function).
        Reads(fn() -> bool),
    }

    fn consumer(c: &str) -> Option<Consumer> {
        let t = uuid::Uuid::nil();
        Some(match c {
            cap::SESSION_STREAM => Consumer::Feature(|f| f.chat_view),
            cap::TERM_MOBILE => Consumer::Feature(|f| f.terminal_view),
            TERM_FIRST_MESSAGE => Consumer::Feature(|f| f.new_chat),
            // The skip-permissions switch (control.rs).
            cap::TERM_RELAUNCH => Consumer::Feature(|f| f.relaunch),
            // The Permission Prompt buttons (prompt.rs): `term.answer` and the
            // `permissionPrompt` field, both behind this one gate.
            cap::AGENT_PROMPT => Consumer::Feature(|f| f.prompt_buttons),
            // The Stop of the Chat View (stop.rs): `term.stop`.
            cap::TERM_STOP => Consumer::Feature(|f| f.stop),
            // What completes a reply (commands.rs): `term.commands`.
            cap::TERM_COMMANDS => Consumer::Feature(|f| f.commands),
            // The mark, and the end of a Terminal that has it (control.rs).
            cap::TERM_PERSISTENT => Consumer::Feature(|f| f.persistent),
            // The list, the choice and the suggestions (projects.rs).
            cap::PROJECTS => Consumer::Feature(|f| f.projects),
            // The list and the choice (roles.rs).
            cap::ROLES => Consumer::Feature(|f| f.roles),
            // One more role (roles.rs), the switch and who started a session (projects.rs).
            cap::MANAGER => Consumer::Feature(|f| f.manager),
            // Its chat, a new one and past ones (newchat.rs, history.rs).
            cap::AGENT_PI => Consumer::Feature(|f| f.pi),
            // Chat View replies (reply.rs): `term.submit`, behind this one gate.
            TERM_SUBMIT => Consumer::Feature(|f| f.reply),
            // A photo with a reply (reply.rs): `term.submit` with `files`.
            TERM_SUBMIT_FILES => Consumer::FeatureWith(|f| f.photo, &[TERM_SUBMIT]),
            // The past-sessions screen (history.rs).
            cap::PROJECT_SESSIONS => Consumer::Feature(|f| f.past_sessions),
            // A resume asks for the Terminal that already runs the session (history.rs).
            cap::TERM_OPEN_EXISTING => Consumer::Feature(|f| f.atomic_resume),
            // Push registration on every session (push/mod.rs): `push.register` and
            // `push.unregister`, behind this one gate.
            cap::PUSH => Consumer::Feature(|f| f.push),
            cap::TERM_COMPLETION_ATTENTION => Consumer::Feature(|f| f.completion_attention),
            // Rename and Use automatic name (rename.rs).
            cap::TERM_CUSTOM_TITLE_MOBILE => Consumer::Feature(|f| f.rename),
            // Agent access (rights.rs): `term.rights`, behind this gate.
            cap::TERM_RIGHTS_MOBILE => {
                Consumer::FeatureWith(|f| f.rights_edit, &[cap::AGENT_CONTROL])
            }
            // The push status `asks-access` opens and formats (push/open.rs).
            cap::PUSH_ASKS_ACCESS => Consumer::Reads(crate::push::open::formats_asks_access),
            // The words of a notice in a notification (push/open.rs).
            cap::PUSH_NOTICE => Consumer::Reads(crate::push::open::formats_a_notice),
            // The notification that goes (push/open.rs).
            cap::PUSH_SEEN => Consumer::Reads(crate::push::open::removes_what_was_seen),
            // The pages agents made (artifact.rs).
            cap::ARTIFACT => Consumer::Feature(|f| f.artifacts),
            // Project lists for a new chat.
            cap::CALL => Consumer::Requests(vec![ClientMsg::Call {
                method: "list_claude_projects".into(),
                params: serde_json::Value::Null,
            }]),
            // The Terminal View's attach, input and resize; Close.
            cap::TERM => Consumer::Requests(vec![
                ClientMsg::TermClose { terminal: t },
                ClientMsg::TermAttach { terminal: t },
                ClientMsg::TermInput {
                    handled_completion_id: None,
                    terminal: t,
                    data: String::new(),
                    typed: None,
                },
                ClientMsg::TermResize {
                    terminal: t,
                    cols: 80,
                    rows: 24,
                },
            ]),
            cap::AGENT_STATUS => Consumer::Field(|v| v.agent_status.is_some()),
            cap::AGENT_LAST_LINE => Consumer::Field(|v| v.last_line.is_some()),
            _ => return None,
        })
    }

    fn info() -> TerminalInfo {
        TerminalInfo {
            notices: Vec::new(),
            waits_for: None,
            rights: None,
            terminal: uuid::Uuid::nil(),
            spec: LaunchSpec {
                agent: Some("claude".into()),
                cwd: "/p".into(),
                ..LaunchSpec::default()
            },
            meta: Default::default(),
            created_at_ms: 0,
            pid: None,
            exit_code: None,
            agent_status: None,
            background: None,
            status_at_ms: None,
            completion_attention: None,
            last_line: None,
            artifacts: Vec::new(),
            permission_prompt: None,
            input_refused: false,
            input_held: false,
            own_screen: false,
            conversation: None,
            older_agent: None,
            place: None,
            projects: None,
            quiet: false,
        }
    }

    #[test]
    fn every_advertised_capability_has_a_consumer() {
        for c in MOBILE_CAPABILITIES {
            match consumer(c).unwrap_or_else(|| panic!("{c} is advertised without a consumer")) {
                Consumer::Feature(on) => {
                    assert!(
                        on(&HostFeatures::of(&caps(&[c]))),
                        "{c} turns its feature on"
                    );
                    assert!(!on(&HostFeatures::default()), "{c}: off without it");
                }
                Consumer::FeatureWith(on, with) => {
                    let mut all: Vec<&str> = with.to_vec();
                    assert!(!on(&HostFeatures::of(&caps(&all))), "{c}: off without it");
                    all.push(c);
                    assert!(on(&HostFeatures::of(&caps(&all))), "{c} turns it on");
                }
                Consumer::Requests(msgs) => {
                    for m in msgs {
                        assert!(mobile_sends(&m), "{c}: the Mobile sends {m:?}");
                    }
                }
                Consumer::Reads(reads) => assert!(reads(), "{c}: read by this app"),
                Consumer::Field(shown) => {
                    let mut i = info();
                    assert!(!shown(&TerminalView::from(&i)), "{c}: absent by default");
                    i.agent_status = Some(AgentStatus::Working);
                    i.status_at_ms = Some(1);
                    i.last_line = Some(LastLine {
                        from: Speaker::Agent,
                        text: "x".into(),
                        sender: None,
                    });
                    assert!(shown(&TerminalView::from(&i)), "{c}: shown when sent");
                }
            }
        }
    }
}
