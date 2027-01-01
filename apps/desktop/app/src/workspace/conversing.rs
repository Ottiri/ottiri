//! The Conversation of the session on the screen: what the agent and its people said, and a
//! box to reply. Only the one that is shown is followed.
use super::*;
use crate::{
    conversation::Thread,
    hosts::Heard,
    steps::Now,
    talks::{self, Talks},
};
use ottiri_protocol::{
    cap::{SESSION_STREAM, TERM_COMMANDS, TERM_STOP, TERM_SUBMIT},
    msg::{AgentCommand, ChatEntry, ChatItem, STOP_NOT_WORKING, SessionPage},
};
use slint::platform::WindowEvent;

/// A failed try to follow is repeated after this long.
const AGAIN: Duration = Duration::from_secs(3);
/// How often a Host is asked about replies that are under way.
const ASK: Duration = Duration::from_secs(1);

/// The list was drawn again after this long.
const PLACED: Duration = Duration::from_millis(20);

/// New rows have their places after this long.
const LAID_OUT: Duration = Duration::from_millis(50);

/// A Stop that changed nothing can be pressed again after this long.
const STOPPED: Duration = Duration::from_secs(5);

/// A command that was sent this long ago is not why the agent shows a screen now.
const CALLED: Duration = Duration::from_secs(30);

/// The skills of a session are asked for again after this long.
const COMMANDS: Duration = Duration::from_secs(20);

const PICTURE: &str = if cfg!(target_os = "macos") {
    "A picture goes in through the terminal: press Escape, then Cmd+V, and write your message there."
} else {
    "A picture goes in through the terminal: press Escape, then Ctrl+V, and write your message there."
};

/// The conversation this window asked its Host for.
pub(super) struct Followed {
    key: Key,
    follower: Uuid,
}

#[derive(Default)]
pub(super) struct Conversing {
    talks: Talks,
    thread: Thread,
    /// The session `thread` belongs to.
    of: Option<Key>,
    followed: Option<Followed>,
    /// Why following failed, and that only the person tries again.
    failed: Option<(String, bool)>,
    /// The connection that `followed` was asked for on. Another one may do what this refused.
    link: (u64, u64),
    /// The session on the screen, when it has a Conversation.
    can: Option<Key>,
    /// The session whose draft is in the box.
    typing: Option<Key>,
    /// What each Host offers: conversations, replies, and to stop an agent. Kept while it is
    /// offline.
    offers: HashMap<String, (bool, bool, bool)>,
    /// The sessions whose Host lists what the agent offers, what it was, and when the answer
    /// came. There is no time while the Host is asked.
    lists: HashSet<String>,
    commands: Option<(Key, Option<Instant>, Vec<AgentCommand>)>,
    /// What the list above the box fills in, in its order.
    fills: Vec<String>,
    /// The draft whose list was closed.
    closed: Option<String>,
    /// The last message was a command, which can open a screen of the agent's own.
    called: Option<(Key, Instant)>,
    /// The turn on the screen that can be stopped: its session, and since when it works.
    works: Option<(Key, u64)>,
    /// The turn that was told to stop, and why it was not.
    stopped: Option<((Key, u64), String)>,
    /// Sessions whose Host was asked about replies and has not answered.
    asking: HashSet<Key>,
    /// The next question is due.
    due: bool,
    saving: bool,
    prompt: String,
    /// What the agent on the screen is at.
    now: Now,
    /// When the step that runs began, on the clock of its Host.
    runs_since: Option<u64>,
    ticks: bool,
}

impl Conversing {
    /// Whether what this follower brings is still wanted.
    fn follows(&self, follower: Uuid) -> bool {
        self.followed.as_ref().map(|it| it.follower) == Some(follower)
    }

    pub fn load(root: &Path) -> Self {
        Self {
            talks: Talks::load(root),
            ..Default::default()
        }
    }
}

impl App {
    /// Whether the session on the screen shows its Conversation.
    pub(super) fn conversing(&self) -> bool {
        self.ui.get_view() == TERMINALS && self.ui.get_conversing()
    }

    /// Bring the Conversation up to date with what the Hosts report. `show_thread` comes after it.
    pub(super) fn converse(&self, hosts: &[HostSnapshot]) {
        let ui = &self.ui;
        let active = self.state.borrow().active.clone();
        let mut talk = self.talk.borrow_mut();
        for host in hosts.iter().filter(|host| host.status.usable()) {
            let has = |cap: &str| host.status.daemon_capabilities.iter().any(|it| it == cap);
            // The window that owns the connection can be older than this one.
            let asks = has(SESSION_STREAM) && self.hosts.takes_conversations(&host.status.host);
            let stops = asks && has(TERM_STOP) && self.hosts.takes_stops(&host.status.host);
            let offer = (asks, asks && has(TERM_SUBMIT), stops);
            talk.offers.insert(host.status.host.clone(), offer);
            match asks && has(TERM_COMMANDS) && self.hosts.takes_commands(&host.status.host) {
                true => talk.lists.insert(host.status.host.clone()),
                false => talk.lists.remove(&host.status.host),
            };
        }
        let find = |key: &Key| hosts.iter().find(|host| host.status.host == key.0);
        talk.talks.tidy(
            |key| {
                find(key).is_some_and(|host| {
                    let listed = host.terminals.as_ref().filter(|_| host.status.usable());
                    listed.is_some_and(|list| !list.iter().any(|info| info.terminal == key.1))
                })
            },
            // The one that is being created is not listed yet, and has nothing here either.
            |host| match hosts.iter().any(|known| known.status.host == host) {
                true => None,
                false => self.hosts.current(host),
            },
        );
        let host = active.as_ref().and_then(find);
        let online = host.is_some_and(|host| host.status.usable());
        let info = active.as_ref().zip(host).and_then(|(key, host)| {
            let mut list = host.terminals.iter().flatten();
            list.find(|info| info.terminal == key.1)
        });
        let offer = active.as_ref().and_then(|key| talk.offers.get(&key.0));
        let (reads, replies, stops) = offer.copied().unwrap_or_default();
        let replies = replies && info.is_none_or(|it| it.talks().is_some_and(|it| it.replies));
        // A connection that starts has no list for a moment. The session stays as it was.
        let known = host.is_some_and(|host| host.status.usable() && host.terminals.is_some());
        let can = match info {
            Some(info) => reads && info.talks().is_some(),
            None => !known && active.is_some() && active == talk.can,
        };
        talk.can = active.clone().filter(|_| can);
        ui.set_can_converse(can);
        let key = active.filter(|_| can);
        let chosen = key.as_ref().and_then(|key| talk.talks.get(key));
        let chosen = chosen.is_some_and(|talk| talk.chosen);
        let was = ui.get_conversing();
        ui.set_conversing(chosen);
        let key = key.filter(|_| chosen);
        let works = info.filter(|info| {
            stops
                && online
                && info.exit_code.is_none()
                && info.permission_prompt.is_none()
                && info.agent_status == Some(AgentStatus::Working)
                // Its turn is over: there is nothing to stop.
                && info.background.is_none()
        });
        let works = works.and_then(|info| info.status_at_ms);
        talk.works = key.clone().zip(works);
        if talk.stopped.as_ref().map(|it| &it.0) != talk.works.as_ref() {
            talk.stopped = None;
        }
        self.show_stop(&talk);

        if talk.typing != key {
            talk.typing = key.clone();
            let draft = key.as_ref().and_then(|key| talk.talks.get(key));
            ui.invoke_talk_write(draft.map(|talk| talk.draft.as_str()).unwrap_or("").into());
            post(App::complete);
        }
        talk.now = Now {
            works: info.is_some_and(|info| {
                info.exit_code.is_none()
                    && info.agent_status == Some(AgentStatus::Working)
                    && info.background.is_none()
            }),
            asks: info.is_some_and(|info| {
                info.permission_prompt.is_some() || info.agent_status == Some(AgentStatus::NeedsYou)
            }),
            cwd: info.map(|info| info.spec.cwd.clone()).unwrap_or_default(),
        };
        let mut elsewhere = false;
        let gate = match info {
            _ if !online => "Its Host is offline",
            Some(info) if info.exit_code.is_some() => "This session ended",
            Some(info)
                if info.permission_prompt.is_some()
                    || info.agent_status == Some(AgentStatus::NeedsYou) =>
            {
                let prompt = info.permission_prompt.as_ref();
                elsewhere = prompt.is_none_or(|prompt| prompt.options.is_empty());
                match prompt {
                    Some(_) if elsewhere => "Answer in the terminal first",
                    Some(_) => "Answer the question first",
                    None => "The agent asks something in the terminal",
                }
            }
            Some(info) if info.own_screen => "The agent shows a screen in the terminal",
            // The Host waits for an empty input. The person has to know what for.
            Some(info) if info.input_held => "The input in the terminal has unsent text",
            Some(_) => "",
            None => "Its Host is not ready yet",
        };
        let asks = info.is_some_and(|info| {
            info.permission_prompt.is_some() || info.agent_status == Some(AgentStatus::NeedsYou)
        });
        let held = match info.filter(|_| online && !asks) {
            Some(info) if info.own_screen => {
                "The agent shows a screen of its own in the terminal. Close it there first."
            }
            Some(info) if info.input_held => {
                "The input in the terminal has text that was not sent. Send or delete it there first."
            }
            _ => "",
        };
        ui.set_talk_held(held.into());
        // Only the terminal can show what the command opened.
        let opened = info.is_some_and(|info| info.own_screen);
        if opened
            && let Some((of, at)) = talk.called.take_if(|it| Some(&it.0) == key.as_ref())
            && at.elapsed() < CALLED
        {
            post(move |app| {
                if app.state.borrow().active.as_ref() == Some(&of) {
                    app.choose_conversation(false);
                }
            });
        }
        ui.set_talk_gate(gate.into());
        ui.set_talk_elsewhere(elsewhere);
        ui.set_talk_replies(replies);
        if key != talk.of {
            talk.of = key.clone();
            talk.thread = Thread::default();
            let columns = usize::try_from(ui.get_talk_columns()).unwrap_or(0);
            talk.thread.set_columns(columns);
            talk.failed = None;
            talk.prompt.clear();
        }

        let link = host.map(|host| (host.status.config_generation, host.status.link_generation));
        let link = link.unwrap_or(talk.link);
        if link != talk.link {
            talk.failed = None;
            talk.link = link;
        }

        // Follow what is on the screen, and nothing else.
        let wanted = key.filter(|_| ui.get_view() == TERMINALS);
        let kept = talk.followed.as_ref().map(|it| &it.key) == wanted.as_ref();
        if !kept && let Some(old) = talk.followed.take() {
            self.hosts.stop_conversing(&old.key, old.follower);
        }
        if let Some(key) = wanted
            && talk.followed.is_none()
            && talk.failed.is_none()
            && online
        {
            self.begin(&mut talk, key);
        }
        drop(talk);
        self.watch_replies(hosts);
        if was != ui.get_conversing() && ui.get_view() == TERMINALS {
            // The terminal was not drawn while it was hidden.
            post(|app| {
                app.render();
                app.ui.invoke_settle_focus();
            });
        }
    }

    fn begin(&self, talk: &mut Conversing, key: Key) {
        let follower = Uuid::new_v4();
        self.hosts.converse(&key, follower, move |heard| {
            post(move |app| app.heard(follower, heard));
        });
        talk.followed = Some(Followed { key, follower });
    }

    fn heard(&self, follower: Uuid, heard: Heard) {
        let mut talk = self.talk.borrow_mut();
        // Of one that is not followed any more.
        let Some(key) = talk
            .followed
            .as_ref()
            .filter(|it| it.follower == follower)
            .map(|it| it.key.clone())
        else {
            return;
        };
        match heard {
            Heard::Update(update) => {
                let said = |entry: &ChatEntry| matches!(entry.item, ChatItem::User { .. });
                let said = update.items.iter().any(said);
                let at_end = self.ui.get_talk_at_end();
                let first = !talk.thread.loaded;
                let Some(change) = talk.thread.apply(update) else {
                    return;
                };
                talk.failed = None;
                let Conversing { talks, thread, .. } = &mut *talk;
                talks.change(&key, |talk| talk.arrived(thread, change.other));
                if talk.thread.too_long(at_end) {
                    talk.thread.shed();
                    talk.followed = None;
                    self.hosts.stop_conversing(&key, follower);
                    self.begin(&mut talk, key);
                }
                drop(talk);
                self.show_thread(first || change.other);
                if said {
                    // It can be one that is shown as under way. The Host knows.
                    self.ask_hosts(&self.hosts.snapshot());
                }
            }
            Heard::Ended => {
                talk.followed = None;
                drop(talk);
                self.refresh();
            }
            Heard::Failed(error) => {
                talk.followed = None;
                // What the Host refuses stays refused. The rest is only the connection.
                let refused = refuses(&error);
                talk.failed = Some((label(&error.message), refused));
                drop(talk);
                self.show_thread(false);
                if !refused {
                    slint::Timer::single_shot(AGAIN, || post(App::converse_again));
                }
            }
        }
    }

    pub(super) fn converse_again(&self) {
        self.talk.borrow_mut().failed = None;
        self.refresh();
    }

    /// Show the thread and the replies below it. The end stays in view when it was.
    pub(super) fn show_thread(&self, to_end: bool) {
        let ui = &self.ui;
        let mut talk = self.talk.borrow_mut();
        let Some(key) = talk.of.clone() else {
            sync(&self.talk_rows, Vec::new());
            ui.set_talk_empty(Default::default());
            ui.set_talk_trouble(Default::default());
            return;
        };
        let agent = ui.get_session_kind();
        let kept = talk.talks.get(&key).cloned().unwrap_or_default();
        let item = ui.get_talk_item();
        let asks = !item.prompt.is_empty() && item.online;
        let prompt = match asks {
            true => item.prompt_id.to_string(),
            false => String::new(),
        };
        let rows = self.rows(&talk, &key, &agent);
        talk.runs_since = talk.thread.runs_since(&talk.now);
        let new_prompt = asks && talk.prompt != prompt;
        talk.prompt = prompt;
        ui.set_talk_trouble(match &talk.failed {
            Some((why, true)) => format!("The conversation is not up to date: {why}").into(),
            _ => Default::default(),
        });
        let online = self
            .hosts
            .host(&key.0)
            .is_ok_and(|host| host.status().usable());
        ui.set_talk_empty(match talk.thread.loaded {
            _ if !rows.is_empty() => Default::default(),
            true => "Nothing said yet. The conversation starts with the first message.".into(),
            false if !online || talk.failed.is_some() => "The conversation is not loaded.".into(),
            false => "Loading…".into(),
        });
        ui.set_talk_why(kept.why.as_str().into());
        drop(talk);
        let at_end = ui.get_talk_at_end();
        let few = (rows.len(), rows.iter().any(own));
        let changed = self.set_rows(rows);
        self.tick();
        // Nobody who reads a long question is moved without a reason.
        if to_end || new_prompt || (at_end && changed) {
            ui.invoke_talk_to_end();
            // Where a new row is gets known only when it was laid out, and a first look at a
            // long thread takes longer than one frame.
            for frames in [1, 4, 10] {
                slint::Timer::single_shot(LAID_OUT * frames, || {
                    post(|app| {
                        if app.ui.get_talk_at_end() {
                            app.ui.invoke_talk_to_end();
                        }
                    });
                });
            }
        }
        // Steps fold, so a page of them can be one line in an empty view.
        if online && self.talk.borrow_mut().thread.wants_more(few.0, few.1) {
            self.load_older();
        }
    }

    /// The thread, what is not in it yet, and the question that the agent asks.
    fn rows(&self, talk: &Conversing, key: &Key, agent: &str) -> Vec<TalkRow> {
        let kept = talk.talks.get(key);
        let replies = kept.map(|talk| talk.replies.as_slice()).unwrap_or_default();
        let mut rows = talk.thread.rows(agent, &talk.now, replies);
        let item = self.ui.get_talk_item();
        if !item.prompt.is_empty() && item.online {
            rows.pop_if(|row| row.kind == TalkKind::End);
            rows.push(TalkRow {
                kind: TalkKind::Question,
                id: item.prompt_id,
                ..Default::default()
            });
        }
        rows
    }

    /// Choose between the Terminal and the Conversation of the session on the screen.
    pub(super) fn choose_conversation(&self, chosen: bool) {
        self.activity();
        let Some(key) = self.state.borrow().active.clone() else {
            return;
        };
        if !self.ui.get_can_converse() || chosen == self.ui.get_conversing() {
            return self.ui.invoke_focus_terminal();
        }
        let mut talk = self.talk.borrow_mut();
        talk.talks.edit(&key).chosen = chosen;
        // Whoever went to look has seen it.
        talk.called = None;
        drop(talk);
        self.keep_talks();
        self.refresh();
        if !chosen {
            self.claim();
        }
        self.ui.invoke_focus_terminal();
    }

    pub(super) fn draft(&self, text: &str) {
        self.activity();
        let mut talk = self.talk.borrow_mut();
        if let Some(key) = talk.typing.clone() {
            let talk = talk.talks.edit(&key);
            talk.draft = text.into();
            // An empty box has nothing to lose.
            talk.why = match text.len() > talks::LARGE {
                true => "This draft is too long to be kept. Only this window has it.".into(),
                false => String::new(),
            };
            self.ui.set_talk_why(talk.why.as_str().into());
        }
        drop(talk);
        self.keep_talks();
        self.complete();
    }

    /// Show what completes the draft: the start of a skill, and nothing else in the box.
    fn complete(&self) {
        let mut talk = self.talk.borrow_mut();
        let draft = self.ui.get_talk_draft();
        let begins = draft.starts_with('/') || draft.starts_with('$');
        let begins = begins && !draft.contains(char::is_whitespace);
        let key = talk
            .typing
            .clone()
            .filter(|key| begins && talk.lists.contains(&key.0));
        if talk.closed.as_deref() != Some(draft.as_str()) {
            talk.closed = None;
        }
        let Some(key) = key else {
            talk.fills.clear();
            drop(talk);
            return sync(&self.talk_commands, Vec::new());
        };
        let known = talk.commands.as_ref().filter(|it| it.0 == key);
        if known.is_none_or(|it| it.1.is_some_and(|at| at.elapsed() > COMMANDS)) {
            // What is known stays while the Host looks again.
            let list = known.map(|it| it.2.clone()).unwrap_or_default();
            talk.commands = Some((key.clone(), None, list));
            let of = key.clone();
            self.hosts.commands(&of, move |list| {
                post(move |app| {
                    if let Some(known) = &mut app.talk.borrow_mut().commands
                        && known.0 == key
                    {
                        known.1 = Some(Instant::now());
                        if let Ok(list) = list {
                            known.2 = list;
                        }
                    }
                    app.complete();
                });
            });
        }
        let list = talk.commands.as_ref().map(|it| it.2.as_slice());
        let found = match talk.closed {
            Some(_) => Vec::new(),
            None => crate::conversation::completions(list.unwrap_or_default(), &draft),
        };
        let rows = found.iter().map(|it| TalkCommand {
            name: it.text.as_str().into(),
            about: it.about.as_str().into(),
        });
        let rows = rows.collect();
        let fills: Vec<_> = found.iter().map(|it| it.text.clone()).collect();
        let changed = fills != talk.fills;
        talk.fills = fills;
        drop(talk);
        if changed {
            self.ui.invoke_talk_pick(-1);
        }
        sync(&self.talk_commands, rows);
    }

    pub(super) fn fill_command(&self, at: i32) {
        let fill = usize::try_from(at).ok();
        let fill = fill.and_then(|at| self.talk.borrow().fills.get(at).cloned());
        if let Some(fill) = fill {
            // What it is about comes after it.
            let text = format!("{fill} ");
            self.ui.invoke_talk_write(text.as_str().into());
            self.draft(&text);
        }
    }

    pub(super) fn close_commands(&self) {
        self.talk.borrow_mut().closed = Some(self.ui.get_talk_draft().into());
        self.complete();
    }

    /// A key that came while something else in the Conversation had the focus. The box gets it
    /// as if it had been there, so that no character is lost.
    pub(super) fn type_reply(&self, text: &str, repeated: bool) -> bool {
        if !printable(text) {
            return false;
        }
        self.ui.invoke_talk_take_keys();
        let text = text.into();
        self.ui.window().dispatch_event(match repeated {
            true => WindowEvent::KeyPressRepeated { text },
            false => WindowEvent::KeyPressed { text },
        });
        true
    }

    /// Ctrl+V changed nothing. A picture cannot go this way: the Host types a message as text,
    /// and Claude would take the path out of it and wait. The terminal attaches it.
    pub(super) fn paste_other(&self) {
        self.activity();
        let Some(key) = self.talk.borrow().typing.clone() else {
            return;
        };
        self.outside.contents(move |found| {
            post(move |app| match found {
                // A large text can take longer than the box waits for it.
                Some(Ok(Found::Text(text))) => app.pasted(&key, &text),
                #[cfg(windows)]
                Some(Ok(Found::Files(files))) => {
                    let words = files.iter().map(|file| ottiri_terminal::as_word(file));
                    app.pasted(&key, &words.collect::<Vec<_>>().join(" "));
                }
                Some(Ok(Found::Image(..))) => app.not_pasted(&key, PICTURE),
                Some(Err(error)) => app.not_pasted(&key, &format!("Not pasted: {error:#}")),
                Some(Ok(Found::Other)) | None => app.outside.image(move |image| {
                    let why = match image {
                        Some(Ok(_)) => PICTURE.into(),
                        Some(Err(error)) => format!("Not pasted: {error:#}"),
                        None => "Not pasted: the clipboard holds no text".into(),
                    };
                    post(move |app| app.not_pasted(&key, &why));
                }),
            });
        });
    }

    fn pasted(&self, key: &Key, text: &str) {
        let draft = self.ui.get_talk_draft();
        let place = |at: i32| usize::try_from(at).unwrap_or(0).min(draft.len());
        let at = (
            place(self.ui.get_talk_anchor()),
            place(self.ui.get_talk_cursor()),
        );
        // It was pasted over the same words.
        let there = draft
            .get(..at.1)
            .is_some_and(|before| before.ends_with(text));
        if there || self.talk.borrow().typing.as_ref() != Some(key) {
            return;
        }
        let (draft, cursor) = put(&draft, at, text);
        self.ui.invoke_talk_write(draft.as_str().into());
        self.ui.invoke_talk_cursor_to(cursor as i32);
        self.draft(&draft);
    }

    fn not_pasted(&self, key: &Key, why: &str) {
        let mut talk = self.talk.borrow_mut();
        talk.talks.edit(key).why = why.into();
        if talk.typing.as_ref() == Some(key) {
            self.ui.set_talk_why(why.into());
        }
    }

    /// Save soon.
    fn keep_talks(&self) {
        if !std::mem::replace(&mut self.talk.borrow_mut().saving, true) {
            slint::Timer::single_shot(Duration::from_secs(1), || post(App::save_talks));
        }
    }

    pub(super) fn save_talks(&self) {
        let mut talk = self.talk.borrow_mut();
        talk.saving = false;
        if let Err(error) = talk.talks.save() {
            eprintln!("Drafts are not saved: {error}");
        }
    }

    /// The window goes.
    pub(super) fn close_talks(&self) {
        if let Err(error) = self.talk.borrow_mut().talks.close() {
            eprintln!("Drafts are not saved: {error}");
        }
    }

    /// The button beside the box, and why it did nothing.
    fn show_stop(&self, talk: &Conversing) {
        let (text, why) = match (&talk.works, &talk.stopped) {
            (None, _) => ("", ""),
            (_, None) => ("Stop", ""),
            (_, Some((_, why))) if why.is_empty() => ("Stopping…", ""),
            (_, Some((_, why))) => ("Stop", why.as_str()),
        };
        self.ui.set_talk_stop(text.into());
        self.ui.set_talk_stop_why(why.into());
    }

    /// Stop what the agent on the screen works on. The Host refuses when it is at something else.
    pub(super) fn stop_agent(&self) {
        self.activity();
        let mut talk = self.talk.borrow_mut();
        let Some(turn) = talk.works.clone() else {
            return;
        };
        if talk.stopped.as_ref().is_some_and(|it| it.1.is_empty()) {
            return;
        }
        talk.stopped = Some((turn.clone(), String::new()));
        self.show_stop(&talk);
        drop(talk);
        let ((host, id), at) = turn.clone();
        let asked = turn.clone();
        self.hosts.stop(&host, id, at, move |result| {
            // That it is over is what the status says too, in a moment.
            if let Err(error) = result
                && error.message != STOP_NOT_WORKING
            {
                let why = format!("Not stopped: {}", label(&error.message));
                post(move |app| app.not_stopped(&asked, why));
            }
        });
        slint::Timer::single_shot(STOPPED, move || {
            post(move |app| {
                app.not_stopped(&turn, "It still works. Stop it in the terminal.".into())
            });
        });
    }

    fn not_stopped(&self, turn: &(Key, u64), why: String) {
        let mut talk = self.talk.borrow_mut();
        if let Some((asked, said)) = &mut talk.stopped
            && asked == turn
            && said.is_empty()
        {
            *said = why;
            self.show_stop(&talk);
        }
    }

    pub(super) fn send_draft(&self) {
        self.activity();
        let mut talk = self.talk.borrow_mut();
        let Some(key) = talk.typing.clone() else {
            return;
        };
        if !self.ui.get_talk_gate().is_empty() || !self.ui.get_talk_replies() {
            return;
        }
        let Conversing { talks, thread, .. } = &mut *talk;
        let (id, text) = match talks.edit(&key).send(thread) {
            Ok(reply) => reply,
            Err(why) => {
                if !why.is_empty() {
                    // It stays until the text is changed.
                    self.ui.set_talk_why(why.as_str().into());
                    talks.edit(&key).why = why;
                }
                return;
            }
        };
        talk.called = text.starts_with('/').then(|| (key.clone(), Instant::now()));
        let name = text.split_whitespace().next();
        let there = talk.commands.as_ref().is_some_and(|(of, _, list)| {
            *of == key
                && list
                    .iter()
                    .any(|it| it.in_terminal && Some(it.text.as_str()) == name)
        });
        drop(talk);
        if there {
            let key = key.clone();
            post(move |app| {
                if app.state.borrow().active.as_ref() == Some(&key) {
                    app.choose_conversation(false);
                }
            });
        }
        self.ui.invoke_talk_write(Default::default());
        self.complete();
        // Before it leaves: a window that ends now must not forget that it did.
        self.save_talks();
        self.show_thread(true);
        let list = self.hosts.host(&key.0).ok();
        let list = list.and_then(|host| host.snapshot().terminals);
        let info = list.and_then(|list| list.into_iter().find(|info| info.terminal == key.1));
        let handled = info
            .filter(|info| info.agent_status == Some(AgentStatus::Finished))
            .and_then(|info| info.completion_attention)
            .map(|completion| completion.completion_id);
        let to = key.clone();
        self.hosts.reply(&to, (id, text), handled, move |result| {
            post(move |app| app.change_talk(&key, |talk| talk.sent(id, result.clone())));
        });
    }

    /// Change what is kept of a session, and show it.
    fn change_talk(&self, key: &Key, change: impl Fn(&mut crate::conversation::Talk)) {
        // The Host can have got another id meanwhile.
        let key = (self.hosts.current(&key.0).unwrap_or(key.0.clone()), key.1);
        let mut talk = self.talk.borrow_mut();
        if talk.talks.get(&key).is_none() {
            return;
        }
        let shown = talk.typing.as_ref() == Some(&key);
        let draft = |talk: &Conversing| talk.talks.get(&key).map(|talk| talk.draft.clone());
        let before = draft(&talk);
        let Conversing {
            talks, thread, of, ..
        } = &mut *talk;
        let here = of.as_ref() == Some(&key);
        let changed = talks.change(&key, |talk| {
            change(talk);
            if here {
                talk.arrived(thread, false);
            }
        });
        let draft = draft(&talk).filter(|draft| shown && before.as_ref() != Some(draft));
        drop(talk);
        if let Some(draft) = draft {
            self.ui.invoke_talk_write(draft.into());
            self.complete();
        }
        if shown && changed {
            self.show_thread(false);
        }
        self.watch_replies(&self.hosts.snapshot());
    }

    /// Ask the Hosts about replies that are under way, as long as there are any.
    fn watch_replies(&self, hosts: &[HostSnapshot]) {
        let mut talk = self.talk.borrow_mut();
        let reachable = |key: &Key| {
            let mut hosts = hosts.iter();
            hosts.any(|host| host.status.host == key.0 && host.status.usable())
        };
        let waits = talk.talks.waiting();
        if talk.due || !waits.iter().any(|(key, _)| reachable(key)) {
            return;
        }
        talk.due = true;
        slint::Timer::single_shot(ASK, || post(App::ask_about_replies));
    }

    fn ask_about_replies(&self) {
        let hosts = self.hosts.snapshot();
        self.talk.borrow_mut().due = false;
        self.ask_hosts(&hosts);
        self.watch_replies(&hosts);
    }

    fn ask_hosts(&self, hosts: &[HostSnapshot]) {
        let mut talk = self.talk.borrow_mut();
        for (key, replies) in talk.talks.waiting() {
            let mut known = hosts.iter();
            if !known.any(|host| host.status.host == key.0 && host.status.usable())
                || !talk.asking.insert(key.clone())
            {
                continue;
            }
            let of = key.clone();
            let asked = replies.clone();
            self.hosts.reply_states(&of, replies, move |states| {
                post(move |app| {
                    app.talk.borrow_mut().asking.remove(&key);
                    app.change_talk(&key, |talk| {
                        match &states {
                            Ok(states) => {
                                for entry in states {
                                    talk.now(entry.reply, entry.state.clone());
                                }
                            }
                            // It will not say more the next time.
                            Err(error) if refuses(error) => talk.unknowable(&asked),
                            Err(_) => {}
                        }
                    });
                });
            });
        }
    }

    /// 0: take back one that waits. 1: use its text again. 2: throw it away.
    pub(super) fn press_reply(&self, id: &str, what: i32) {
        self.activity();
        let Ok(id) = Uuid::parse_str(id) else {
            return;
        };
        let Some(key) = self.talk.borrow().typing.clone() else {
            return;
        };
        match what {
            0 => {
                let of = key.clone();
                self.change_talk(&key, |talk| talk.claim(id));
                self.hosts.take_back(&of, id, move |result| {
                    post(move |app| match result {
                        Ok(state) => app.change_talk(&key, |talk| talk.now(id, state.clone())),
                        Err(error) => app.hint(&format!("Not taken back: {}", error.message)),
                    });
                });
            }
            1 => self.change_talk(&key, |talk| talk.reuse(id)),
            _ => self.change_talk(&key, |talk| talk.dismiss(id)),
        }
        self.ui.invoke_focus_terminal();
    }

    pub(super) fn talk_link(&self, url: &str) {
        let Some(key) = self.talk.borrow().of.clone() else {
            return;
        };
        let link = match ottiri_terminal::link::from_url(url) {
            Some(path) => Link::File(Named {
                said: path.clone(),
                paths: ottiri_terminal::link::readings(path),
                printed: false,
            }),
            None => Link::Web(url.into()),
        };
        self.follow_link(&key, link);
    }

    /// Copy a message or a block of code, as the agent wrote it.
    pub(super) fn copy_said(&self, what: &str) {
        self.activity();
        if let Some(text) = self.talk.borrow().thread.copied(what) {
            self.outside.copy(text);
        }
    }

    /// The Conversation has room for this many characters of code in a line.
    pub(super) fn measure_talk(&self, columns: i32) {
        let columns = usize::try_from(columns).unwrap_or(0);
        if self.talk.borrow_mut().thread.set_columns(columns) {
            self.show_thread(false);
        }
    }

    pub(super) fn flip_tool(&self, id: &str, open: bool) {
        self.activity();
        let closed = self.talk.borrow_mut().thread.flip(id, open);
        // The line that was pressed stays where it is.
        self.show_rows_in_place();
        // Of a group that was closed at its end, the first line can be above.
        if closed && let Some(row) = self.talk_rows.iter().position(|row| row.id == id) {
            self.ui.invoke_talk_show_row(row as i32);
        }
        Self::look_again();
    }

    /// See whether the end is in view once the rows have their places.
    fn look_again() {
        slint::Timer::single_shot(LAID_OUT, || {
            post(|app| app.ui.invoke_talk_look());
        });
    }

    fn show_rows_in_place(&self) {
        let rows = {
            let talk = self.talk.borrow();
            let Some(key) = &talk.of else { return };
            self.rows(&talk, key, &self.ui.get_session_kind())
        };
        self.set_rows(rows);
    }

    /// Show `rows`, and say where the buttons over the list lead. Whether anything changed.
    fn set_rows(&self, rows: Vec<TalkRow>) -> bool {
        let place = |at: Option<usize>| at.map_or(-1, |at| at as i32);
        let failed = |row: &TalkRow| row.kind == TalkKind::Step && row.state == TalkState::Failed;
        self.ui.set_talk_first_own(place(rows.iter().position(own)));
        self.ui
            .set_talk_last_failed(place(rows.iter().rposition(failed)));
        splice(&self.talk_rows, rows)
    }

    /// The row of the person's message before or after another one. -1: there is none.
    pub(super) fn own_message(&self, row: i32, next: bool) -> i32 {
        let mut rows = self.talk_rows.iter().zip(0..);
        let found = match next {
            true => rows.find(|(it, at)| *at > row && own(it)),
            false => rows
                .take_while(|(_, at)| *at < row)
                .filter(|it| own(&it.0))
                .last(),
        };
        found.map_or(-1, |it| it.1)
    }

    /// Say how long the step that runs has been running, each second.
    fn tick(&self) {
        let mut talk = self.talk.borrow_mut();
        let since = talk.runs_since.filter(|_| self.conversing());
        let text = since.map(|since| lasted(now().saturating_sub(since)));
        self.ui
            .set_talk_running(text.unwrap_or_default().as_str().into());
        if since.is_some() && !std::mem::replace(&mut talk.ticks, true) {
            slint::Timer::single_shot(Duration::from_secs(1), || {
                post(|app| {
                    app.talk.borrow_mut().ticks = false;
                    app.tick();
                });
            });
        }
    }

    pub(super) fn older(&self) {
        self.activity();
        self.load_older();
    }

    fn load_older(&self) {
        let mut talk = self.talk.borrow_mut();
        let Some((key, follower)) = talk
            .followed
            .as_ref()
            .map(|it| (it.key.clone(), it.follower))
        else {
            return;
        };
        let Some(asked) = talk.thread.ask_older() else {
            return;
        };
        drop(talk);
        self.show_rows_in_place();
        self.hosts.older_page(&key, asked, move |page| {
            post(move |app| {
                // The list may show another session by now.
                if !app.talk.borrow().follows(follower) {
                    return;
                }
                // Who is at the end stays there. Everybody else keeps the line they read.
                if app.ui.get_talk_at_end() {
                    app.take_older(asked, page);
                    return app.show_thread(false);
                }
                app.ui.invoke_talk_before_older();
                slint::Timer::single_shot(PLACED, move || {
                    post(move |app| app.show_older(follower, asked, page));
                });
            });
        });
    }

    /// Whether it brought anything.
    fn take_older(&self, asked: (u64, u64), page: Result<SessionPage, HostError>) -> bool {
        if let Err(error) = &page
            && error.message != ottiri_protocol::msg::SESSION_CHANGED
        {
            self.hint(&format!("Earlier messages not loaded: {}", error.message));
        }
        let page = page.ok();
        let came = page.is_some();
        self.talk.borrow_mut().thread.older(asked, page);
        came
    }

    fn show_older(&self, follower: Uuid, asked: (u64, u64), page: Result<SessionPage, HostError>) {
        if !self.talk.borrow().follows(follower) {
            return;
        }
        let came = self.take_older(asked, page);
        let rows = {
            let talk = self.talk.borrow();
            let Some(key) = &talk.of else { return };
            self.rows(&talk, key, &self.ui.get_session_kind())
        };
        put_before(&self.talk_rows, &rows);
        self.set_rows(rows);
        self.ui.invoke_talk_after_older(came);
        Self::look_again();
    }
}

/// Put the rows that are new above the others into a model whose first row is one of its own.
/// The others stay the same items, so that the list keeps them where they are. The first group
/// of steps can have become part of a longer one: `splice` brings that up to date.
fn put_before(model: &VecModel<TalkRow>, rows: &[TalkRow]) {
    let old: Vec<_> = model.iter().collect();
    let ends = old.iter().rev().zip(rows.iter().rev());
    let same = ends.take_while(|(a, b)| a == b).count();
    if same == 0 || old.len() == rows.len() {
        return;
    }
    let (gone, new) = (old.len() - same, rows.len() - same);
    for (index, row) in rows[..new].iter().enumerate() {
        model.insert(index, row.clone());
    }
    for _ in 0..gone {
        model.remove(new);
    }
}

/// Where a message of the person starts.
fn own(row: &TalkRow) -> bool {
    row.starts && row.look == TalkLook::Mine
}

/// "0:07", "12:40" or "1:02:03".
fn lasted(ms: u64) -> String {
    let (minutes, seconds) = (ms / 60_000, ms / 1000 % 60);
    match minutes / 60 {
        0 => format!("{minutes}:{seconds:02}"),
        hours => format!("{hours}:{:02}:{seconds:02}", minutes % 60),
    }
}

/// Whether a key stands for text, not for a function, a modifier or a control character.
fn printable(text: &str) -> bool {
    let odd = |c: char| c.is_control() || ('\u{e000}'..='\u{f8ff}').contains(&c);
    !text.is_empty() && !text.contains(odd)
}

/// `text` in place of what is selected in `draft`, and the cursor after it.
fn put(draft: &str, (anchor, cursor): (usize, usize), text: &str) -> (String, usize) {
    let (start, end) = (anchor.min(cursor), anchor.max(cursor));
    let parts = draft.get(..start).zip(draft.get(end..));
    let (before, after) = parts.unwrap_or((draft, ""));
    (format!("{before}{text}{after}"), before.len() + text.len())
}

/// Whether the same question gets the same answer for as long as the connection lasts.
fn refuses(error: &HostError) -> bool {
    matches!(error.code, HostErrorCode::Remote | HostErrorCode::Invalid)
}

/// Bring a model up to date and keep the rows that are the same at both ends, so that what is
/// on the screen stays there when something is added before or after it.
/// Whether anything changed.
fn splice<T: Clone + PartialEq + 'static>(model: &VecModel<T>, rows: Vec<T>) -> bool {
    let old: Vec<T> = model.iter().collect();
    let start = old.iter().zip(&rows).take_while(|(a, b)| a == b).count();
    let ends = old[start..].iter().rev().zip(rows[start..].iter().rev());
    let end = ends.take_while(|(a, b)| a == b).count();
    let (gone, new) = (old.len() - start - end, rows.len() - start - end);
    for (index, row) in rows.into_iter().enumerate().skip(start).take(new) {
        if index < start + gone {
            model.set_row_data(index, row);
        } else {
            model.insert(index, row);
        }
    }
    for _ in new..gone {
        model.remove(start + new);
    }
    new + gone > 0
}

#[cfg(test)]
#[path = "conversing_properties.rs"]
mod properties;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn earlier_rows_come_before_the_others() {
        let row = |id: &str, note: &str| TalkRow {
            id: id.into(),
            note: note.into(),
            ..Default::default()
        };
        let model = VecModel::from(vec![row("older", ""), row("3", ""), row("4", "")]);
        let mut more = vec![row("older", ""), row("1", ""), row("2", "")];
        more.extend([row("3", ""), row("4", "")]);
        put_before(&model, &more);
        assert!(model.iter().eq(more));
        // The first group got more steps.
        let model = VecModel::from(vec![row("older", ""), row("3", "3 steps"), row("4", "")]);
        let all = vec![row("top", ""), row("1", "5 steps"), row("4", "")];
        put_before(&model, &all);
        splice(&model, all.clone());
        assert!(model.iter().eq(all.clone()));
        // It was emptied meanwhile.
        let model = VecModel::default();
        put_before(&model, &all);
        splice(&model, all.clone());
        assert!(model.iter().eq(all));
    }

    #[test]
    fn a_step_says_how_long_it_runs() {
        for (ms, said) in [
            (0, "0:00"),
            (7_900, "0:07"),
            (760_000, "12:40"),
            (3_723_000, "1:02:03"),
        ] {
            assert_eq!(lasted(ms), said);
        }
    }

    #[test]
    fn rows_are_added_where_they_are_new() {
        let model = VecModel::from(vec![0, 3, 4, 5]);
        for next in [
            vec![0, 1, 2, 3, 4, 5],
            vec![1, 2, 3, 4, 5, 6],
            vec![1, 2, 9, 6],
            vec![],
            vec![7, 7],
            vec![7, 7, 7],
            vec![7],
        ] {
            assert!(splice(&model, next.clone()));
            assert_eq!(model.iter().collect::<Vec<_>>(), next);
            assert!(!splice(&model, next));
        }
    }
}
