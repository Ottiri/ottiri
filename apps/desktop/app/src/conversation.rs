//! What an agent and its people said, and the replies written here. Everything in this file is
//! plain state: `workspace/conversing.rs` connects it to the Host and to the window.
use crate::{
    label,
    markdown::{self, Block},
    steps::{self, Now, Stand as Standing, Step, left_out, push, remark},
    workspace::{TalkKind, TalkLook, TalkRow},
};
use ottiri_hostlink::{ConversationUpdate, HostError, HostErrorCode};
use ottiri_protocol::{
    agent_control::ChatSender,
    msg::{self, ChatEntry, ChatItem, ReplyState, ReturnReason, SessionPage},
};
use serde::{Deserialize, Serialize};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    rc::Rc,
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

/// Start over with the newest page at this many entries: at the end of the thread, and at the
/// latest. Older pages can be loaded again.
const MANY: usize = 1200;
/// Older pages come by themselves up to this many entries, when what is loaded folds into a few
/// lines, or none of it is the person's.
const ENOUGH: usize = 600;
const FEW_ROWS: usize = 24;
const TOO_MANY: usize = 4000;
/// Tables are never laid out for less.
const MIN_COLUMNS: usize = 16;

/// The conversation on the screen.
#[derive(Default)]
pub struct Thread {
    generation: u64,
    /// The agent's session. `None`: it has none yet.
    pub session: Option<String>,
    pub loaded: bool,
    items: Vec<ChatEntry>,
    ids: HashSet<String>,
    /// Where the page before the first entry starts.
    before: Option<u64>,
    pub fetching: bool,
    /// The generation and place of the last page that was to come by itself.
    tried: Option<(u64, u64)>,
    /// The next reset must not keep what is here.
    shed: bool,
    /// The steps, groups and long results that are open.
    open: HashSet<String>,
    /// Each entry's text, taken apart once.
    read: RefCell<HashMap<String, Rc<Vec<Block>>>>,
    /// How many characters of code fit in a line.
    columns: usize,
}

/// Where an entry stands in the agent's file: the byte its line starts at, and which one of
/// that line it is. The Host puts the generation before it, which every new subscription
/// changes.
type Offset = (u64, u32);

fn offset(id: &str) -> Option<Offset> {
    let (line, part) = id.split_once('.').unwrap_or((id, "0"));
    Some((line.parse().ok()?, part.parse().ok()?))
}

/// An entry with an id that stays the same for as long as its session's file does.
fn own(mut entry: ChatEntry, generation: u64) -> ChatEntry {
    let rest = entry.id.strip_prefix(&generation.to_string());
    if let Some(id) = rest.and_then(|rest| rest.strip_prefix(':')) {
        entry.id = id.to_owned();
    }
    entry
}

/// The end of a session's thread at some time. A session is another file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Place {
    session: String,
    /// `None`: before its first entry.
    at: Option<Offset>,
}

/// What an update brought.
#[derive(Debug, Default, PartialEq)]
pub struct Change {
    pub reset: bool,
    /// Another session of the agent than before.
    pub other: bool,
}

impl Thread {
    /// `None`: it belongs to an earlier generation.
    pub fn apply(&mut self, update: ConversationUpdate) -> Option<Change> {
        if !update.reset {
            if !self.loaded || update.r#gen != self.generation {
                return None;
            }
            self.add(update.items);
            return Some(Change::default());
        }
        let other = self.loaded && self.session != update.session;
        self.generation = update.r#gen;
        self.session = update.session;
        self.loaded = true;
        self.fetching = false;
        self.tried = None;
        let mut old = std::mem::take(&mut self.items);
        self.ids.clear();
        self.add(update.items);
        // Somebody else who follows it, or a new connection, starts it over. What was loaded
        // before the new page is still true when the page goes on from it.
        let meets = self.items.first().filter(|_| !other && !self.shed);
        let meets = meets.and_then(|first| old.iter().position(|entry| entry == first));
        self.shed = false;
        let same: HashSet<_> = match meets {
            Some(_) => {
                let new: HashMap<_, _> = self.items.iter().map(|it| (&it.id, it)).collect();
                let same = |it: &&ChatEntry| new.get(&it.id).is_none_or(|new| new == it);
                old.iter().filter(same).map(|it| it.id.clone()).collect()
            }
            None => HashSet::new(),
        };
        self.read.borrow_mut().retain(|id, _| same.contains(id));
        if let Some(at) = meets {
            old.truncate(at);
            self.ids.extend(old.iter().map(|entry| entry.id.clone()));
            old.append(&mut self.items);
            self.items = old;
        } else {
            self.before = update.before;
        }
        if other {
            self.open.clear();
        }
        Some(Change { reset: true, other })
    }

    fn add(&mut self, items: Vec<ChatEntry>) {
        for entry in items {
            let entry = own(entry, self.generation);
            if self.ids.insert(entry.id.clone()) {
                self.items.push(entry);
            }
        }
    }

    /// The next page replaces everything, so that what was loaded does not stay for ever.
    pub fn shed(&mut self) {
        self.shed = true;
    }

    /// Whether an older page should come without being asked for. Each one is tried once.
    pub fn wants_more(&mut self, rows: usize, own: bool) -> bool {
        let place = self.before.map(|before| (self.generation, before));
        let wants = place.is_some()
            && place != self.tried
            && self.loaded
            && !self.fetching
            && self.items.len() < ENOUGH
            && (rows < FEW_ROWS || !own);
        if wants {
            self.tried = place;
        }
        wants
    }

    /// The generation and place to ask an older page for.
    pub fn ask_older(&mut self) -> Option<(u64, u64)> {
        let before = self.before.filter(|_| !self.fetching && self.loaded)?;
        self.fetching = true;
        Some((self.generation, before))
    }

    /// The page asked for at `asked`. An error leaves the place, for another try.
    pub fn older(&mut self, asked: (u64, u64), page: Option<SessionPage>) {
        // A reset came in between, and with it another place.
        if (self.generation, self.before) != (asked.0, Some(asked.1)) {
            return;
        }
        self.fetching = false;
        let Some(page) = page.filter(|page| page.r#gen == asked.0) else {
            return;
        };
        self.before = page.before.filter(|before| *before != asked.1);
        let mut items = Vec::with_capacity(page.items.len() + self.items.len());
        for entry in page.items {
            let entry = own(entry, self.generation);
            if self.ids.insert(entry.id.clone()) {
                items.push(entry);
            }
        }
        items.append(&mut self.items);
        self.items = items;
    }

    /// Whether to follow it anew, so that it does not grow for ever.
    pub fn too_long(&self, at_end: bool) -> bool {
        self.items.len() > if at_end { MANY } else { TOO_MANY }
    }

    /// Open or close a step (its id), all of a long result (`all ID`), or the group that has a
    /// step (`fold ID`). `true`: a group was closed.
    pub fn flip(&mut self, id: &str, open: bool) -> bool {
        if !open {
            self.open.insert(id.to_owned());
            return false;
        }
        let Some(first) = id.strip_prefix("fold ") else {
            self.open.remove(id);
            return false;
        };
        let mut gone = Vec::new();
        for part in self.parts() {
            if let Part::Done(steps) = part
                && steps.iter().any(|step| step.entry.id == first)
            {
                for step in steps {
                    gone.push(steps::fold(&step.entry.id));
                    gone.push(step.entry.id.clone());
                }
            }
        }
        for id in &gone {
            self.open.remove(id);
        }
        true
    }

    /// Its end now. `None`: not loaded, or the agent has no session yet.
    fn end(&self) -> Option<Place> {
        let session = self.session.clone().filter(|_| self.loaded)?;
        let at = match self.items.last() {
            Some(entry) => Some(offset(&entry.id)?),
            None => None,
        };
        Some(Place { session, at })
    }

    /// Lay tables out for this width. `true`: they changed.
    pub fn set_columns(&mut self, columns: usize) -> bool {
        // Not anew for each pixel while a border moves.
        let columns = (columns / 8 * 8).max(MIN_COLUMNS);
        let changed = columns != self.columns;
        if changed {
            self.columns = columns;
            self.read.borrow_mut().clear();
        }
        changed
    }

    /// What a Copy button with this name copies: `said ID` a message, and `code N OF` block N
    /// of the text that is kept as OF.
    pub fn copied(&self, what: &str) -> Option<String> {
        if let Some(id) = what.strip_prefix("said ") {
            let entry = self.items.iter().find(|entry| entry.id == id)?;
            return match &entry.item {
                ChatItem::User { text, from, .. } => Some(said(text, from.as_ref()).to_owned()),
                ChatItem::Agent { text, .. } => Some(text.trim_matches('\n').to_owned()),
                _ => None,
            };
        }
        let (number, of) = what.strip_prefix("code ")?.split_once(' ')?;
        let read = self.read.borrow();
        let block = read.get(of)?.get(number.parse::<usize>().ok()?)?;
        block.source.as_deref().map(str::to_owned)
    }

    fn blocks(&self, id: &str, read: impl FnOnce() -> Vec<Block>) -> Rc<Vec<Block>> {
        let mut known = self.read.borrow_mut();
        let blocks = known.entry(id.to_owned());
        blocks.or_insert_with(|| Rc::new(read())).clone()
    }

    /// What was said, and what was done between.
    fn parts(&self) -> Vec<Part<'_>> {
        let mut results = HashMap::new();
        let mut calls = HashSet::new();
        for entry in &self.items {
            match &entry.item {
                ChatItem::ToolResult {
                    call: Some(call), ..
                } => drop(results.insert(call.as_str(), entry)),
                ChatItem::ToolCall {
                    call: Some(call), ..
                } => drop(calls.insert(call.as_str())),
                _ => {}
            }
        }
        let mut parts = Vec::new();
        for entry in &self.items {
            let step = match &entry.item {
                ChatItem::User { .. } | ChatItem::Compacted { .. } => {
                    parts.push(Part::Said(entry));
                    continue;
                }
                ChatItem::Agent { text, .. } => {
                    if !text.trim().is_empty() {
                        parts.push(Part::Said(entry));
                    }
                    continue;
                }
                ChatItem::CommandFailed { command } => {
                    blame(&mut parts, command);
                    continue;
                }
                ChatItem::ToolCall { call, .. } => {
                    let result = call.as_deref().and_then(|call| results.get(call));
                    Step::new(entry, result.copied())
                }
                ChatItem::ToolResult { call, .. } => {
                    if call.as_deref().is_some_and(|call| calls.contains(call)) {
                        continue;
                    }
                    // Its call is on an older page, and it comes with that.
                    if self.before.is_some() {
                        continue;
                    }
                    Step::new(entry, Some(entry))
                }
            };
            match parts.last_mut() {
                Some(Part::Done(steps)) => steps.push(step),
                _ => parts.push(Part::Done(vec![step])),
            }
        }
        for part in &mut parts {
            if let Part::Done(steps) = part {
                steps.iter_mut().for_each(Step::settle);
            }
        }
        parts
    }

    /// When the step that runs began, on the clock of its Host.
    pub fn runs_since(&self, now: &Now) -> Option<u64> {
        let mut parts = self.parts();
        let Some(Part::Done(steps)) = parts.last_mut() else {
            return None;
        };
        steps::go_on(steps, now);
        let step = steps.iter().find(|step| step.stand == Standing::Running)?;
        step.entry.at_ms
    }

    /// The thread as the window shows it. `replies` that are not in it yet come last.
    pub fn rows(&self, agent: &str, now: &Now, replies: &[Reply]) -> Vec<TalkRow> {
        // The first row is always one of its own: what is loaded comes below it.
        let mut rows = vec![TalkRow {
            kind: match self.before {
                Some(_) => TalkKind::Older,
                None => TalkKind::Top,
            },
            id: "older".into(),
            busy: self.fetching,
            ..Default::default()
        }];
        let mut parts = self.parts();
        if let Some(Part::Done(steps)) = parts.last_mut() {
            steps::go_on(steps, now);
        }
        let blocks = |of: &str, read: &dyn Fn() -> Vec<Block>| self.blocks(of, read);
        let drawn = steps::Drawn {
            now,
            open: &|id| self.open.contains(id),
            blocks: &blocks,
        };
        for (at, part) in parts.iter().enumerate() {
            let start = rows.len();
            let entry = match part {
                Part::Done(steps) => {
                    rows.extend(drawn.rows(steps));
                    continue;
                }
                Part::Said(entry) => entry,
            };
            let (look, who, truncated) = match &entry.item {
                ChatItem::User {
                    text, from: None, ..
                } if stopped(text) => {
                    rows.push(remark(&entry.id, "Stopped by you"));
                    (TalkLook::Plain, String::new(), false)
                }
                ChatItem::User {
                    text,
                    truncated,
                    from,
                } => {
                    let read = || markdown::prose(said(text, from.as_ref()));
                    push_said(&mut rows, &entry.id, &self.blocks(&entry.id, read));
                    let look = match from {
                        None => TalkLook::Mine,
                        Some(_) => TalkLook::Other,
                    };
                    (look, sender(from.as_ref()), *truncated)
                }
                ChatItem::Agent { text, truncated } => {
                    let read = || markdown::read(text, self.columns);
                    push_said(&mut rows, &entry.id, &self.blocks(&entry.id, read));
                    // The last text of a turn is what the person waited for.
                    // A compaction after it does not change that.
                    let after = parts[at + 1..].iter().find(|part| !compaction(part));
                    let look = match after {
                        None if now.over() => TalkLook::Latest,
                        Some(Part::Said(next)) if asked(next) => TalkLook::Answer,
                        _ => TalkLook::Plain,
                    };
                    let who = match look {
                        TalkLook::Plain => String::new(),
                        _ => format!("{agent} · Answer"),
                    };
                    (look, who, *truncated)
                }
                ChatItem::Compacted { summary, truncated } => {
                    let open = self.open.contains(&entry.id);
                    rows.push(TalkRow {
                        kind: match summary.is_empty() {
                            true => TalkKind::Note,
                            false => TalkKind::Compacted,
                        },
                        open,
                        ..remark(&entry.id, "Conversation compacted")
                    });
                    if open {
                        let read = || markdown::read(summary, self.columns);
                        let blocks = self.blocks(&entry.id, read);
                        push(&mut rows, &entry.id, &entry.id, &blocks);
                    }
                    (TalkLook::Plain, String::new(), *truncated && open)
                }
                _ => continue,
            };
            if truncated {
                rows.push(left_out(&entry.id));
            }
            let time = matches!(look, TalkLook::Mine | TalkLook::Other);
            let time = entry.at_ms.filter(|_| time).map(clock);
            dress(&mut rows[start..], look, who, time.unwrap_or_default());
        }
        for reply in replies {
            let id = reply.id.to_string();
            let start = rows.len();
            push(&mut rows, &id, "", &markdown::prose(&reply.text));
            let (note, warns) = reply.stand.told();
            rows.push(TalkRow {
                kind: TalkKind::Reply,
                id: id.into(),
                note: note.into(),
                warns,
                takes_back: reply.stand == Stand::Queued,
                reuses: reply.stand.over(),
                ..Default::default()
            });
            dress(
                &mut rows[start..],
                TalkLook::Mine,
                "You".into(),
                String::new(),
            );
        }
        match rows.len() {
            1 if self.before.is_none() => rows.clear(),
            _ => rows.push(TalkRow {
                kind: TalkKind::End,
                ..Default::default()
            }),
        }
        rows
    }
}

/// Something said, or the steps between two such texts.
enum Part<'a> {
    Said(&'a ChatEntry),
    Done(Vec<Step<'a>>),
}

/// Mark the step that ran `command`, which failed: the last one that names it, or the last one.
fn blame(parts: &mut [Part], command: &str) {
    let steps = || {
        let parts = parts.iter().enumerate().rev();
        parts.flat_map(|(part, it)| {
            let steps = match it {
                Part::Done(steps) => steps.as_slice(),
                Part::Said(_) => &[],
            };
            let steps = steps.iter().enumerate().rev();
            steps.map(move |(at, step)| ((part, at), step))
        })
    };
    let found = steps().find(|(_, step)| step.ran(command));
    let found = found.or_else(|| steps().find(|(_, step)| !step.waits_only()));
    let Some((part, at)) = found.map(|it| it.0) else {
        return;
    };
    if let Part::Done(steps) = &mut parts[part] {
        steps[at].failed = true;
    }
}

fn compaction(part: &Part) -> bool {
    matches!(part, Part::Said(entry) if matches!(entry.item, ChatItem::Compacted { .. }))
}

/// Whether somebody said this to the agent.
fn asked(entry: &ChatEntry) -> bool {
    matches!(&entry.item, ChatItem::User { text, from, .. } if from.is_some() || !stopped(text))
}

/// Give the rows of one message its form, and its first row the author.
fn dress(rows: &mut [TalkRow], look: TalkLook, who: String, time: String) {
    for row in rows.iter_mut() {
        row.look = look;
    }
    if let Some(row) = rows.first_mut() {
        (row.starts, row.who, row.time) = (true, who.into(), time.into());
    }
    if let Some(row) = rows.last_mut() {
        row.ends = true;
    }
}

/// The time of day here, with the date when it is not today.
fn clock(ms: u64) -> String {
    use chrono::{DateTime, Local};
    let then = i64::try_from(ms)
        .ok()
        .and_then(DateTime::from_timestamp_millis);
    let Some(then) = then.map(|then| then.with_timezone(&Local)) else {
        return String::new();
    };
    let today = then.date_naive() == Local::now().date_naive();
    let form = if today { "%H:%M" } else { "%-d %b, %H:%M" };
    then.format(form).to_string()
}

/// What was said, without the line that names the sender for the agent.
fn said<'a>(text: &'a str, from: Option<&ChatSender>) -> &'a str {
    let rest = || text.split_once('\n').map_or("", |(_, rest)| rest);
    let said = if from.is_some() { rest() } else { text };
    said.trim_matches('\n')
}

/// A message, which can be copied.
fn push_said(rows: &mut Vec<TalkRow>, id: &str, blocks: &[Block]) {
    let start = rows.len();
    push(rows, id, id, blocks);
    if let Some(first) = rows.get_mut(start) {
        first.copies = format!("said {id}").into();
    }
}

/// The agent notes in the person's name that its turn ended early, for "No" to a tool too.
fn stopped(text: &str) -> bool {
    let text = text.trim();
    text == "[Request interrupted by user]" || text == "[Request interrupted by user for tool use]"
}

/// Who typed a message, for its line.
fn sender(from: Option<&ChatSender>) -> String {
    match from {
        None => "You".into(),
        Some(ChatSender::Terminal {
            name, host_name, ..
        }) => label(&format!("{name} on {host_name}")),
        Some(ChatSender::User { host_name }) => label(&format!("You, from {host_name}")),
        Some(ChatSender::OtherAgent) => "Another agent".into(),
    }
}

/// Where a reply is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Stand {
    /// On its way to the Host.
    Sending,
    Queued,
    Typing,
    Sent,
    /// Typed, but perhaps not sent.
    Unconfirmed,
    /// The connection was lost after it left. Its Host is asked, and it is never sent again.
    Unsure,
    /// The Host does not know it (any more).
    Lost,
    /// Not typed, and why.
    Returned(String),
}

impl Stand {
    /// What to say about it, and whether it needs attention.
    fn told(&self) -> (String, bool) {
        let (text, warns) = match self {
            Self::Sending => ("Sending…", false),
            Self::Queued => ("Waits until the agent takes it", false),
            Self::Typing => ("Being typed…", false),
            Self::Sent => ("Sent", false),
            Self::Unconfirmed => ("Typed, but perhaps not sent. Look at the terminal.", true),
            Self::Unsure => (
                "It is not known whether this arrived. Asking the Host…",
                true,
            ),
            Self::Lost => (
                "It is not known whether this arrived. Look at the terminal before you send it again.",
                true,
            ),
            Self::Returned(why) => return (format!("Not sent: {why}"), true),
        };
        (text.into(), warns)
    }
    /// Its text can be used again or thrown away.
    pub fn over(&self) -> bool {
        matches!(self, Self::Unconfirmed | Self::Lost | Self::Returned(_))
    }
    /// The Host has to be asked how it goes on.
    pub fn open(&self) -> bool {
        matches!(self, Self::Queued | Self::Typing | Self::Unsure)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Reply {
    pub id: Uuid,
    pub text: String,
    pub stand: Stand,
    /// Seconds since 1970 when it was sent.
    #[serde(default)]
    pub at: u64,
    /// The end of the thread when it was written. It can only appear after that.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub place: Option<Place>,
    /// Read from the file as on its way. The window that sent it may still be there.
    #[serde(skip)]
    pub early: bool,
    /// Read from the file: another window sent it, and settles it as long as it is there.
    #[serde(skip)]
    pub others: bool,
    /// The person took it back in this window, which gets its text.
    #[serde(skip)]
    pub claimed: bool,
    /// When this window first heard that it came back, while another one is to settle it.
    #[serde(skip)]
    pub heard: Option<u64>,
    /// Another window settled it. Its Host still has to say how.
    #[serde(skip)]
    pub gone: bool,
}

impl Reply {
    fn new(text: String, stand: Stand, place: Option<Place>) -> Self {
        Self {
            id: Uuid::new_v4(),
            text,
            stand,
            at: seconds(),
            place,
            early: false,
            others: false,
            claimed: false,
            heard: None,
            gone: false,
        }
    }
    /// A draft that would be lost, because the file has another one for the session.
    pub fn left(text: String) -> Self {
        let why = "it was a draft in another window";
        Self::new(text, Stand::Returned(why.into()), None)
    }
    /// Whether the file has the same for both.
    pub fn same(&self, other: &Self) -> bool {
        (self.id, &self.text, &self.stand, self.at, &self.place)
            == (other.id, &other.text, &other.stand, other.at, &other.place)
    }
}

/// Longer than a request to a Host can take. Until then it may still get the reply.
const LATE: u64 = 40;

/// The window that sent a reply asks its Host each second. One that says nothing for this long
/// is gone, and any other window takes the text.
const SETTLES: u64 = 5;

pub fn seconds() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| since.as_secs())
}

/// Why the Host did not type a reply. Empty: the person took it back.
fn returned(reason: ReturnReason) -> &'static str {
    match reason {
        ReturnReason::Cancelled => "",
        ReturnReason::NeedsYou => "the agent asks something first",
        ReturnReason::Ended => "the session ended",
        ReturnReason::Expired => "the agent was busy for too long",
        ReturnReason::NotReady => "the input in the terminal was not free",
        ReturnReason::Stopping => "the Host stopped",
        ReturnReason::Stuck => "the terminal does not take it",
        ReturnReason::Other => "the Host gave it back",
    }
}

fn refused(error: &HostError) -> String {
    match error.message.as_str() {
        msg::SUBMIT_NEEDS_YOU => returned(ReturnReason::NeedsYou).into(),
        msg::SUBMIT_QUEUE_FULL => "too many replies wait already".into(),
        msg::SUBMIT_STUCK => returned(ReturnReason::Stuck).into(),
        "terminal has exited" => returned(ReturnReason::Ended).into(),
        _ if error.code == HostErrorCode::Offline => "its Host is offline".into(),
        text => label(text),
    }
}

/// Both numbers in KB, and never the limit for a text that is over it.
fn too_long(bytes: usize) -> String {
    let tenths = (bytes * 10).div_ceil(1024);
    format!(
        "Too long for one message: {}.{} KB, and {} KB is the most. Shorten it, or save it as a file and name the file.",
        tenths / 10,
        tenths % 10,
        msg::SUBMIT_MAX_BYTES / 1024
    )
}

/// What this window keeps about one session: how it is shown, and what was written.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Talk {
    /// The Conversation is shown, not the Terminal.
    pub chosen: bool,
    pub draft: String,
    pub replies: Vec<Reply>,
    /// What became of a message that was not sent, to be shown below the draft.
    #[serde(skip)]
    pub why: String,
}

impl Talk {
    /// Take the draft as a reply. `Err` says why it cannot be sent as it is.
    pub fn send(&mut self, thread: &Thread) -> Result<(Uuid, String), String> {
        let text = msg::submit_text(&self.draft).map_err(|error| match error {
            msg::SubmitTextError::Blank => String::new(),
            msg::SubmitTextError::TooLong => too_long(self.draft.len()),
            msg::SubmitTextError::Control => {
                "This holds a control character that cannot be sent".to_owned()
            }
        })?;
        let reply = Reply::new(text.clone(), Stand::Sending, thread.end());
        let id = reply.id;
        self.replies.push(reply);
        self.draft.clear();
        self.why.clear();
        Ok((id, text))
    }

    /// The Host's answer to a reply, or that there was none. `unsent` errors are certain.
    pub fn sent(&mut self, id: Uuid, result: Result<ReplyState, HostError>) {
        match result {
            Ok(state) => self.now(id, state),
            Err(error)
                if matches!(
                    error.code,
                    HostErrorCode::Indeterminate | HostErrorCode::Timeout
                ) =>
            {
                self.set(id, Stand::Unsure);
            }
            Err(error) => self.back(id, refused(&error)),
        }
    }

    /// The person takes it back here: this window gets the text.
    pub fn claim(&mut self, id: Uuid) {
        if let Some(reply) = self.replies.iter_mut().find(|reply| reply.id == id) {
            reply.claimed = true;
        }
    }

    pub fn now(&mut self, id: Uuid, state: ReplyState) {
        let Some(at) = self.replies.iter().position(|reply| reply.id == id) else {
            return;
        };
        if self.replies[at].gone {
            return match state {
                ReplyState::Queued | ReplyState::Typing => {}
                ReplyState::Sent => drop(self.replies.remove(at)),
                ReplyState::Returned { reason } => self.taken(at, returned(reason)),
                ReplyState::Unconfirmed | ReplyState::Unknown => self.taken(at, ""),
            };
        }
        if let ReplyState::Returned { reason } = &state {
            let reply = &mut self.replies[at];
            let elsewhere = reply.others || matches!(reason, ReturnReason::Cancelled);
            if elsewhere && !reply.claimed && !matches!(reply.stand, Stand::Returned(_)) {
                let heard = *reply.heard.get_or_insert_with(seconds);
                if seconds() < heard + SETTLES {
                    return;
                }
            }
        }
        match state {
            ReplyState::Queued => self.set(id, Stand::Queued),
            ReplyState::Typing => self.set(id, Stand::Typing),
            ReplyState::Sent => self.set(id, Stand::Sent),
            ReplyState::Unconfirmed => self.set(id, Stand::Unconfirmed),
            ReplyState::Unknown => {
                let early = |it: &Reply| it.id == id && it.early && seconds() < it.at + LATE;
                if !self.replies.iter().any(early) {
                    self.set(id, Stand::Lost);
                }
            }
            ReplyState::Returned { reason } => self.back(id, returned(reason).into()),
        }
    }

    /// Another window has the text of a reply that was shown as under way here.
    fn taken(&mut self, at: usize, why: &str) {
        self.replies.remove(at);
        self.why = match why {
            "" => "Another window took over the message that waited here.".into(),
            why => format!("Not sent: {why}. Another window has the text."),
        };
    }

    fn set(&mut self, id: Uuid, stand: Stand) {
        if let Some(reply) = self.replies.iter_mut().find(|reply| reply.id == id)
            && !matches!(reply.stand, Stand::Returned(_))
        {
            reply.stand = stand;
        }
    }

    /// It was not typed. Its text is the draft again, unless something newer is.
    fn back(&mut self, id: Uuid, why: String) {
        let waits = |it: &Reply| it.id == id && !matches!(it.stand, Stand::Returned(_));
        let Some(at) = self.replies.iter().position(waits) else {
            return;
        };
        if self.replies[at].gone {
            self.taken(at, &why);
        } else if self.draft.trim().is_empty() {
            self.draft = self.replies.remove(at).text;
            self.why = match why.as_str() {
                "" => why,
                why => format!("Not sent: {why}. Your text is here again."),
            };
        } else {
            let why = if why.is_empty() {
                "you took it back".into()
            } else {
                why
            };
            self.replies[at].stand = Stand::Returned(why);
        }
    }

    /// The Host cannot be asked about `ids` (any more). Their text stays for a decision.
    pub fn unknowable(&mut self, ids: &[Uuid]) {
        let gone = |reply: &Reply| reply.gone && ids.contains(&reply.id);
        while let Some(at) = self.replies.iter().position(gone) {
            self.taken(at, "");
        }
        for reply in &mut self.replies {
            if ids.contains(&reply.id) && reply.stand.open() {
                reply.stand = Stand::Lost;
            }
        }
    }

    /// Put the text of a finished reply into the draft, after what is there.
    pub fn reuse(&mut self, id: Uuid) {
        let found = |reply: &Reply| reply.id == id && reply.stand.over();
        if let Some(at) = self.replies.iter().position(found) {
            let text = self.replies.remove(at).text;
            if self.draft.trim().is_empty() {
                self.draft = text;
            } else {
                self.draft = format!("{}\n\n{text}", self.draft.trim_end());
            }
        }
    }

    pub fn dismiss(&mut self, id: Uuid) {
        self.replies
            .retain(|reply| reply.id != id || !reply.stand.over());
    }

    /// The replies whose Host has to be asked.
    pub fn asks(&self) -> Vec<Uuid> {
        let open = self.replies.iter().filter(|reply| reply.stand.open());
        open.map(|reply| reply.id)
            .take(msg::SUBMIT_STATUS_MAX)
            .collect()
    }

    /// Replies that are in the thread now are no longer shown below it. Each message counts
    /// for one reply, and only when it came after the reply was written. What the Host may
    /// still give back stays, whatever the thread says: the same words can be older, or typed
    /// by somebody else.
    pub fn arrived(&mut self, thread: &Thread, other: bool) {
        if !thread.loaded {
            return;
        }
        let same = |said: &str, truncated: bool, text: &str| {
            let (said, text) = (said.trim(), text.trim());
            said == text || (truncated && text.starts_with(said))
        };
        let end = thread.end();
        let mut at = 0;
        while let Some(reply) = self.replies.get_mut(at) {
            at += 1;
            let sent = match reply.stand {
                Stand::Sent => true,
                Stand::Unconfirmed | Stand::Lost => false,
                _ => continue,
            };
            let session = reply.place.as_ref().map(|place| &place.session);
            if session.map_or(other, |session| Some(session) != thread.session.as_ref()) {
                // It went to the session before this one, whose thread is gone.
                if sent {
                    at -= 1;
                    self.replies.remove(at);
                }
                continue;
            }
            // A file that became shorter has no such place any more.
            let cut = end.as_ref().is_some_and(|end| end.at.is_some());
            let place = reply.place.as_ref();
            let after =
                place.filter(|place| !cut || end.as_ref().is_some_and(|end| place.at <= end.at));
            let after = after.map(|place| place.at);
            if after.is_none() && !sent {
                continue;
            }
            let typed = thread.items.iter().filter(|entry| {
                matches!(&entry.item, ChatItem::User { from: None, text, .. } if !stopped(text))
                    && after.is_none_or(|after| offset(&entry.id) > after)
            });
            let mut words = typed.clone();
            let found = words.find(|entry| match &entry.item {
                ChatItem::User {
                    text, truncated, ..
                } => same(text, *truncated, &reply.text),
                _ => false,
            });
            // An agent can keep other words than were typed, for a command. Only one that was
            // surely sent may count without its own.
            let mut typed = typed;
            let found = found.or_else(|| typed.next().filter(|_| sent && after.is_some()));
            let Some(taken) = found.map(|entry| offset(&entry.id)) else {
                if after.is_none() {
                    // Sent before its place was known. The next message counts.
                    reply.place = end.clone();
                }
                continue;
            };
            at -= 1;
            self.replies.remove(at);
            for place in self.replies[at..]
                .iter_mut()
                .filter_map(|it| it.place.as_mut())
            {
                if thread.session.as_ref() == Some(&place.session) && place.at < taken {
                    place.at = taken;
                }
            }
        }
    }
}

/// The commands that `typed` can become, the best first. An exact one needs nothing more.
pub fn completions<'a>(list: &'a [msg::AgentCommand], typed: &str) -> Vec<&'a msg::AgentCommand> {
    // Codex calls its skills with another sign.
    let typed = typed.trim_start_matches(['/', '$']).to_lowercase();
    let rank = |it: &msg::AgentCommand| {
        let name = it.name.to_lowercase();
        let mut parts = name.split([':', '-', '_', '.']);
        match () {
            _ if name.starts_with(&typed) => Some(0),
            _ if parts.any(|part| part.starts_with(&typed)) => Some(1),
            _ if name.contains(&typed) => Some(2),
            _ => None,
        }
    };
    if !typed.is_empty() && list.iter().any(|it| it.name.to_lowercase() == typed) {
        return Vec::new();
    }
    let mut found: Vec<_> = list.iter().filter_map(|it| Some((rank(it)?, it))).collect();
    found.sort_by_key(|it| it.0);
    found.into_iter().map(|it| it.1).collect()
}

#[cfg(test)]
#[path = "conversation_properties.rs"]
mod properties;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_draft_is_completed() {
        let list: Vec<_> = ["code-review", "review", "tools:tidy", "tidy-up", "untidy"]
            .map(|name| msg::AgentCommand {
                name: name.into(),
                text: format!("/{name}"),
                about: String::new(),
            })
            .into();
        let found = |typed| -> Vec<&str> {
            let found = completions(&list, typed).into_iter();
            found.map(|it| it.name.as_str()).collect()
        };
        assert_eq!(found("/").len(), 5);
        assert_eq!(found("/Re"), ["review", "code-review"]);
        assert_eq!(found("$tidy"), ["tidy-up", "tools:tidy", "untidy"]);
        // Enter sends what is complete.
        assert!(found("/review").is_empty());
        assert!(found("/mcp").is_empty());
    }
    use serde_json::json;

    fn user(id: &str, text: &str) -> serde_json::Value {
        json!({"id": id, "kind": "user", "text": text})
    }
    fn agent(id: &str, text: &str) -> serde_json::Value {
        json!({"id": id, "kind": "agent", "text": text})
    }
    fn update(generation: u64, reset: bool, items: serde_json::Value) -> ConversationUpdate {
        let before = reset.then_some(9);
        serde_json::from_value(json!({"gen": generation, "reset": reset, "session": "s",
                                      "items": items, "before": before}))
        .unwrap()
    }
    fn page(generation: u64, items: serde_json::Value, before: Option<u64>) -> SessionPage {
        serde_json::from_value(json!({"gen": generation, "session": "s", "items": items,
                                      "before": before}))
        .unwrap()
    }
    fn ids(thread: &Thread) -> Vec<&str> {
        thread.items.iter().map(|entry| entry.id.as_str()).collect()
    }
    fn thread(items: serde_json::Value) -> Thread {
        let mut thread = Thread::default();
        thread.apply(update(1, true, items)).unwrap();
        thread
    }
    fn reply(talk: &mut Talk, thread: &Thread, text: &str) -> Uuid {
        talk.draft = text.into();
        talk.send(thread).unwrap().0
    }
    fn failed(code: HostErrorCode, text: &str) -> Result<ReplyState, HostError> {
        Err(HostError::new(code, text))
    }

    #[test]
    fn additions_pages_and_resets() {
        let mut thread = Thread::default();
        assert_eq!(
            thread.apply(update(1, false, json!([user("0", "early")]))),
            None
        );
        thread
            .apply(update(1, true, json!([user("3", "c")])))
            .unwrap();
        // An entry that is there already is not added again.
        let more = json!([user("3", "c"), agent("4", "d")]);
        thread.apply(update(1, false, more)).unwrap();
        assert_eq!(ids(&thread), ["3", "4"]);
        assert_eq!(
            thread.apply(update(2, false, json!([agent("x", "x")]))),
            None
        );

        let asked = thread.ask_older().unwrap();
        assert_eq!((asked, thread.ask_older()), ((1, 9), None));
        thread.older(asked, None);
        let asked = thread.ask_older().unwrap();
        let older = page(
            1,
            json!([user("1", "a"), agent("2", "b"), user("3", "c")]),
            Some(4),
        );
        thread.older(asked, Some(older));
        assert_eq!(ids(&thread), ["1", "2", "3", "4"]);

        // A page that was asked for before a reset is not used after it.
        let asked = thread.ask_older().unwrap();
        let change = thread
            .apply(update(2, true, json!([agent("7", "new")])))
            .unwrap();
        assert_eq!(
            change,
            Change {
                reset: true,
                other: false
            }
        );
        thread.older(asked, Some(page(1, json!([user("0", "old")]), None)));
        assert_eq!(ids(&thread), ["7"]);
        let asked = thread.ask_older().unwrap();
        thread.older(asked, Some(page(2, json!([user("6", "first")]), None)));
        assert_eq!(ids(&thread), ["6", "7"]);
        assert_eq!(thread.ask_older(), None);

        let mut other = update(3, true, json!([]));
        other.session = None;
        assert!(thread.apply(other).unwrap().other && thread.items.is_empty());
    }

    fn call(id: &str, kind: &str, target: &str) -> serde_json::Value {
        json!({"id": id, "kind": "tool-call", "call": id, "name": "x", "summary": "x",
               "input": json!({"command": target}).to_string(), "step": {"kind": kind, "target": target}})
    }
    fn result(id: &str, text: &str, error: bool) -> serde_json::Value {
        json!({"id": format!("9{id}"), "kind": "tool-result", "call": id, "text": text, "error": error})
    }
    /// The rows between the first and the last one, in words.
    fn seen(thread: &Thread, now: &Now) -> Vec<String> {
        let rows = thread.rows("Claude", now, &[]);
        assert!(matches!(rows[0].kind, TalkKind::Older | TalkKind::Top));
        assert_eq!(rows.last().unwrap().kind, TalkKind::End);
        let parts = |row: &TalkRow| {
            let words = [&row.who, &row.tag, &row.name, &row.note, &row.counts];
            let words = words.map(|it| it.to_string()).into_iter();
            let words: Vec<_> = words.filter(|it| !it.is_empty()).collect();
            format!("{:?} {}", row.kind, words.join("|"))
        };
        rows[1..rows.len() - 1].iter().map(parts).collect()
    }

    #[test]
    fn a_long_turn_loads_what_was_before_it() {
        let steps = |from: usize, count: usize| {
            let calls = (from..from + count).map(|n| call(&n.to_string(), "run", "x"));
            serde_json::Value::Array(calls.collect())
        };
        let first = |items, before| ConversationUpdate {
            before,
            ..update(1, true, items)
        };
        let mut thread = Thread::default();
        thread.apply(first(steps(900, 50), Some(900))).unwrap();
        assert!(thread.wants_more(3, false));
        // Only once for each page, so an error does not repeat for ever.
        assert!(!thread.wants_more(3, false));
        let asked = thread.ask_older().unwrap();
        thread.older(asked, Some(page(1, steps(700, 200), Some(700))));
        assert!(!thread.wants_more(40, true), "enough to read");
        assert!(thread.wants_more(40, false), "nothing of the person");
        let asked = thread.ask_older().unwrap();
        thread.older(asked, Some(page(1, steps(300, 400), Some(300))));
        assert!(!thread.wants_more(3, false), "it has to end somewhere");
        // The result of a call that is not loaded says nothing.
        let mut thread = Thread::default();
        let gone = json!([result("0", "x", false), agent("1", "done")]);
        thread.apply(first(gone.clone(), Some(5))).unwrap();
        assert_eq!(seen(&thread, &Now::default()), ["Text Claude · Answer"]);
        let mut thread = Thread::default();
        thread.apply(first(gone, None)).unwrap();
        assert_eq!(seen(&thread, &Now::default()).len(), 2);
    }

    #[test]
    fn steps_between_two_texts_fold() {
        let mut long = call("6", "edit", "/w/src/a.rs");
        long["step"]["added"] = json!(3);
        long["step"]["removed"] = json!(1);
        long["input"] = json!(" a\n-b\n+c\n+d\n@\n+e");
        let mut thread = thread(json!([
            {"id": "0", "kind": "tool-result", "call": "gone", "text": "of an older page"},
            user("1", "go\nnow"),
            agent("2", "**fine**"),
            call("3", "run", "cd /w && npm test"),
            result("3", "ok\nTypeError: no\nend", true),
            agent("4", " "),
            call("5", "read", "/w/src/a.rs"),
            result("5", "x", false),
            long,
            result("6", "changed", false),
            call("7", "run", "sleep 9"),
        ]));
        let mut now = Now {
            works: true,
            cwd: "/w".into(),
            ..Default::default()
        };
        assert_eq!(
            seen(&thread, &now),
            [
                "Text You",
                "Text ",
                "Fold 3 steps|1 failed · 1 edit · 1 command · 1 file read",
                "Step Failed|npm test",
                "Cause TypeError: no",
                "Step Running|sleep 9",
            ]
        );
        now = Now {
            works: false,
            asks: true,
            ..now
        };
        assert_eq!(
            seen(&thread, &now).last().unwrap(),
            "Step Waits for you|Wants to run|sleep 9"
        );
        now.asks = false;
        assert!(!thread.flip("fold 3", false));
        thread.flip("6", false);
        assert_eq!(
            seen(&thread, &now)[2..],
            [
                "Fold 4 steps|1 failed · 1 edit · 2 commands · 1 file read",
                "Step Failed|npm test",
                "Cause TypeError: no",
                "Step Read|src/a.rs",
                "Step Edited|src/a.rs|+3 −1",
                "Text ",
                "Diff  ",
                "Diff -",
                "Diff +",
                "Diff @",
                "Diff +",
                "Step Ran|sleep 9",
                "Close Close 4 steps",
            ]
        );
        // Earlier steps come into the group, and it stays open. Closing it closes all in it.
        assert!(thread.flip("fold 3", true));
        assert_eq!(seen(&thread, &now).len(), 5);
        // Somebody reads a step that a closed group would hide.
        thread.flip("5", false);
        assert_eq!(seen(&thread, &now).last().unwrap(), "Close Close 4 steps");
    }

    #[test]
    fn a_failed_command_marks_the_step_that_ran_it() {
        let failed = |id: &str, command: &str| json!({"id": id, "kind": "command-failed", "command": command});
        let of = |command: &str| {
            let thread = thread(json!([
                call("1", "run", "a \"x\"\n  b"),
                result("1", "", false),
                call("2", "wait", ""),
                failed("3", command),
                result("2", "", false),
            ]));
            let rows = seen(&thread, &Now::default());
            rows.iter()
                .map(|row| row.contains("Failed"))
                .collect::<Vec<_>>()
        };
        assert_eq!(of("a \"x\" b"), [true, false]);
        // Nobody names it. Waiting is not what failed.
        assert_eq!(of("else"), [true, false]);
        let thread = thread(json!([failed("1", "of an older page")]));
        assert!(thread.rows("Claude", &Now::default(), &[]).len() == 2);
    }

    #[test]
    fn the_last_text_of_a_turn_is_its_answer() {
        let mut thread = thread(json!([
            user("1", "go"),
            agent("2", "I look"),
            call("3", "read", "a"),
            agent("4", "Found"),
            user("5", "more"),
            agent("6", "Done"),
        ]));
        let looks = |thread: &Thread, works: bool| {
            let now = Now {
                works,
                ..Default::default()
            };
            let rows = thread.rows("Claude", &now, &[]);
            let rows = rows.iter().filter(|row| row.kind == TalkKind::Text);
            rows.map(|row| (row.look, row.who.to_string()))
                .collect::<Vec<_>>()
        };
        use TalkLook::*;
        let who = |look: TalkLook, who: &str| (look, who.to_owned());
        let answer = "Claude · Answer";
        let mut all = vec![
            who(Mine, "You"),
            who(Plain, ""),
            who(Answer, answer),
            who(Mine, "You"),
            who(Latest, answer),
        ];
        assert_eq!(looks(&thread, false), all);
        // It may say more.
        all[4] = who(Plain, "");
        assert_eq!(looks(&thread, true), all);
        let no = user("7", "[Request interrupted by user]");
        thread.apply(update(1, false, json!([no]))).unwrap();
        assert_eq!(looks(&thread, false), all);
    }

    #[test]
    fn an_old_host_does_not_say_what_a_step_is() {
        let old = |id: &str| {
            json!({"id": id, "kind": "tool-call", "name": "Bash", "summary": "ls\u{202e}",
                   "input": "{\"command\":\"ls\"}"})
        };
        let mut thread = thread(json!([old("1"), old("2"), old("3")]));
        assert_eq!(seen(&thread, &Now::default()), ["Fold 3 steps"]);
        thread.flip("fold 1", false);
        thread.flip("3", false);
        assert_eq!(
            seen(&thread, &Now::default())[3..],
            [
                "Step Bash|ls",
                "Code ",
                "Note No result",
                "Close Close 3 steps"
            ]
        );
    }

    #[test]
    fn a_long_result_opens_in_two_steps() {
        let lines: Vec<_> = (1..=30).map(|n| format!("line {n}")).collect();
        let mut thread = thread(json!([
            call("1", "run", "x"),
            result("1", &lines.join("\n"), false)
        ]));
        thread.flip("1", false);
        let now = Now::default();
        assert_eq!(
            seen(&thread, &now),
            ["Step Ran|x", "Code ", "More Show all 30 lines"]
        );
        let copies = thread.rows("Claude", &now, &[])[2].copies_code.to_string();
        assert_eq!(thread.copied(&copies).unwrap(), lines.join("\n"));
        thread.flip("all 1", false);
        assert_eq!(seen(&thread, &now)[2], "More Show less");
    }

    #[test]
    fn a_stopped_turn_is_no_message_of_the_person() {
        let mut thread = thread(json!([user("1", "go"), agent("2", "fine")]));
        let mut talk = Talk::default();
        let id = reply(&mut talk, &thread, "/model x");
        talk.now(id, ReplyState::Sent);
        let no = user("3", "[Request interrupted by user for tool use]");
        thread.apply(update(1, false, json!([no]))).unwrap();
        let rows = thread.rows("Claude", &Now::default(), &[]);
        assert_eq!((rows[3].kind, rows[3].who.as_str()), (TalkKind::Note, ""));
        assert!(rows[3].note == "Stopped by you" && rows[3].look == TalkLook::Plain);
        // It is not what became of a message that was sent.
        talk.arrived(&thread, false);
        assert_eq!(talk.replies.len(), 1);
    }

    #[test]
    fn a_text_that_is_too_long_names_the_limit() {
        let mut talk = Talk {
            draft: "x".repeat(msg::SUBMIT_MAX_BYTES + 1),
            ..Default::default()
        };
        let why = talk.send(&Thread::default()).unwrap_err();
        assert!(why.contains("16.1 KB, and 16 KB is the most"), "{why}");
        assert!(!talk.draft.is_empty());
    }

    #[test]
    fn a_message_of_another_agent_names_it() {
        let from = json!({"kind": "user", "hostName": "tower"});
        let item = json!({"id": "1", "kind": "user", "text": "From …:\nhello", "from": from});
        let thread = thread(json!([item]));
        let rows = thread.rows("Claude", &Now::default(), &[]);
        assert_eq!(rows[1].who, "You, from tower");
        assert_eq!(rows[1].text, slint::StyledText::from_plain_text("hello"));
    }

    #[test]
    fn a_reply_leaves_when_its_message_arrives() {
        let mut thread = thread(json!([user("1", "same")]));
        let mut talk = Talk::default();
        let first = reply(&mut talk, &thread, "same");
        let second = reply(&mut talk, &thread, "same");
        // The message from before does not count.
        talk.arrived(&thread, false);
        assert_eq!(talk.replies.len(), 2);
        talk.sent(first, Ok(ReplyState::Sent));
        talk.sent(second, failed(HostErrorCode::Indeterminate, "lost"));
        assert_eq!(talk.asks(), [second]);
        talk.now(second, ReplyState::Unconfirmed);
        thread
            .apply(update(1, false, json!([user("2", "same")])))
            .unwrap();
        talk.arrived(&thread, false);
        talk.arrived(&thread, false);
        assert_eq!(talk.replies.len(), 1, "one message counted for two replies");
        assert_eq!(talk.replies[0].id, second);
        // The other words of someone else do not settle an uncertain one.
        thread
            .apply(update(1, false, json!([user("3", "other")])))
            .unwrap();
        talk.arrived(&thread, false);
        assert_eq!(talk.replies.len(), 1);
        thread
            .apply(update(
                2,
                true,
                json!([user("3", "other"), user("4", "same")]),
            ))
            .unwrap();
        talk.arrived(&thread, false);
        assert!(talk.replies.is_empty());
        // A command is kept in other words.
        let command = reply(&mut talk, &thread, "/model x");
        talk.sent(command, Ok(ReplyState::Sent));
        thread
            .apply(update(2, false, json!([user("5", "/model  x")])))
            .unwrap();
        talk.arrived(&thread, false);
        assert!(talk.replies.is_empty());
    }

    #[test]
    fn what_comes_back_never_replaces_newer_words() {
        let thread = thread(json!([]));
        let mut talk = Talk::default();
        let id = reply(&mut talk, &thread, " first\n");
        assert_eq!((talk.draft.as_str(), talk.asks().len()), ("", 0));
        let reason = ReturnReason::NeedsYou;
        talk.now(id, ReplyState::Returned { reason });
        assert!(talk.replies.is_empty() && talk.draft.contains("first") && !talk.why.is_empty());

        let id = reply(&mut talk, &thread, "second");
        talk.draft = "newer".into();
        talk.sent(id, failed(HostErrorCode::Remote, msg::SUBMIT_NEEDS_YOU));
        assert_eq!((talk.draft.as_str(), talk.replies.len()), ("newer", 1));
        assert!(matches!(talk.replies[0].stand, Stand::Returned(_)));
        assert!(talk.asks().is_empty());
        talk.reuse(id);
        assert_eq!(
            (talk.draft.as_str(), talk.replies.len()),
            ("newer\n\nsecond", 0)
        );

        // Taken back: no reason to give.
        let id = reply(&mut talk, &thread, "third");
        talk.claim(id);
        talk.now(id, ReplyState::Queued);
        assert_eq!(talk.asks(), [id]);
        talk.dismiss(id);
        assert_eq!(
            talk.replies.len(),
            1,
            "one that waits cannot be thrown away"
        );
        let reason = ReturnReason::Cancelled;
        talk.now(id, ReplyState::Returned { reason });
        assert_eq!((talk.draft.as_str(), talk.why.as_str()), ("third", ""));

        // An uncertain one stays until its Host says more, and its text is not lost.
        let id = reply(&mut talk, &thread, "fourth");
        talk.sent(id, failed(HostErrorCode::Timeout, "late"));
        assert_eq!((talk.asks(), talk.draft.as_str()), (vec![id], ""));
        talk.now(id, ReplyState::Unknown);
        assert_eq!(
            (talk.asks().len(), talk.replies[0].stand.clone()),
            (0, Stand::Lost)
        );
        talk.draft = "x\u{7}".into();
        assert!(!talk.send(&thread).unwrap_err().is_empty());
        talk.draft = "  ".into();
        assert!(talk.send(&thread).unwrap_err().is_empty());
    }

    /// Entries as a Host sends them: `<generation>:<byte>`.
    fn told(generation: u64, said: &[(&str, &str)]) -> ConversationUpdate {
        let items: Vec<_> = said
            .iter()
            .map(|(at, text)| user(&format!("{generation}:{at}"), text))
            .collect();
        update(generation, true, json!(items))
    }

    #[test]
    fn the_same_words_from_before_never_settle_a_reply() {
        let before = [("0", "continue"), ("400", "other"), ("900.1", "continue")];
        let mut thread = Thread::default();
        let mut talk = Talk::default();
        // Sent before the first page came: its place is not known.
        let early = reply(&mut talk, &thread, "continue");
        thread.apply(told(7, &before)).unwrap();
        let id = reply(&mut talk, &thread, "continue");
        assert_eq!(talk.replies[1].place.as_ref().unwrap().at, Some((900, 1)));
        let states = [
            Ok(ReplyState::Queued),
            Ok(ReplyState::Typing),
            failed(HostErrorCode::Timeout, "late"),
            Ok(ReplyState::Unconfirmed),
            Ok(ReplyState::Unknown),
        ];
        for (n, state) in (8..).zip(states) {
            let stand = talk.replies.clone();
            talk.sent(early, state.clone());
            talk.sent(id, state);
            assert_ne!(talk.replies, stand);
            // A new subscription, in the same window and after a switch.
            thread.apply(told(n, &before)).unwrap();
            talk.arrived(&thread, false);
            let mut anew = Thread::default();
            talk.arrived(&anew, false);
            anew.apply(told(n + 20, &before)).unwrap();
            talk.arrived(&anew, false);
            assert_eq!(talk.replies.len(), 2, "lost at {:?}", stand[1].stand);
        }
        let reason = ReturnReason::Expired;
        talk.sent(id, Ok(ReplyState::Returned { reason }));
        assert_eq!(talk.draft, "continue");
        // One whose place is not known stays, too, until the Host says that it was sent.
        assert_eq!(talk.replies.len(), 1);
        talk.sent(early, Ok(ReplyState::Sent));
        talk.arrived(&thread, false);
        assert!(talk.replies.is_empty());
    }

    #[test]
    fn a_waiting_reply_is_only_settled_by_its_host() {
        let mut thread = Thread::default();
        thread.apply(told(1, &[("0", "a")])).unwrap();
        let mut talk = Talk::default();
        let id = reply(&mut talk, &thread, "continue");
        talk.now(id, ReplyState::Queued);
        // Somebody types the same in the terminal meanwhile.
        thread
            .apply(told(2, &[("0", "a"), ("50", "continue")]))
            .unwrap();
        talk.arrived(&thread, false);
        assert_eq!(talk.asks(), [id]);
        talk.now(id, ReplyState::Sent);
        talk.arrived(&thread, false);
        assert!(talk.replies.is_empty());

        // Sent into a session that another one replaced.
        let id = reply(&mut talk, &thread, "/clear");
        talk.now(id, ReplyState::Sent);
        let lost = reply(&mut talk, &thread, "perhaps");
        talk.now(lost, ReplyState::Unknown);
        let mut next = told(3, &[("0", "perhaps")]);
        next.session = Some("another".into());
        let mut anew = Thread::default();
        anew.apply(next).unwrap();
        talk.arrived(&anew, false);
        assert_eq!(talk.replies.len(), 1);
        assert_eq!(talk.replies[0].id, lost);
        // What no Host can be asked about can be thrown away.
        let id = reply(&mut talk, &thread, "open");
        talk.sent(id, failed(HostErrorCode::Indeterminate, "gone"));
        talk.dismiss(id);
        assert_eq!(talk.asks(), [id]);
        talk.unknowable(&[id]);
        assert!(talk.asks().is_empty());
        talk.dismiss(id);
        assert_eq!(talk.replies.len(), 1);
    }

    #[test]
    fn a_new_subscription_keeps_what_was_loaded_and_opened() {
        let call = |generation: u64, at: u64| {
            json!({"id": format!("{generation}:{at}"), "kind": "tool-call", "name": "Bash",
                   "summary": "ls", "input": "{}"})
        };
        let mut thread = Thread::default();
        let first = json!([call(1, 50), agent("1:60", "b")]);
        thread.apply(update(1, true, first)).unwrap();
        let asked = thread.ask_older().unwrap();
        thread.older(asked, Some(page(1, json!([user("1:20", "a")]), Some(20))));
        thread.flip("50", false);
        let shown = thread.rows("Claude", &Now::default(), &[]);
        let again = json!([call(2, 50), agent("2:60", "b")]);
        thread.apply(update(2, true, again)).unwrap();
        assert_eq!(ids(&thread), ["20", "50", "60"]);
        assert!(thread.rows("Claude", &Now::default(), &[]) == shown);
        assert_eq!(thread.ask_older(), Some((2, 20)));
        // A file that was written anew has other words at the same place.
        let other = json!([agent("3:50", "else"), agent("3:60", "c")]);
        thread.apply(update(3, true, other)).unwrap();
        assert_eq!(ids(&thread), ["50", "60"]);
        let text = slint::StyledText::from_markdown("c").unwrap();
        assert!(
            thread
                .rows("Claude", &Now::default(), &[])
                .iter()
                .any(|row| row.text == text)
        );
        // One that became too long starts over with the last page.
        thread.shed();
        let last = json!([agent("4:60", "c")]);
        thread.apply(update(4, true, last)).unwrap();
        assert_eq!(ids(&thread), ["60"]);
    }

    #[test]
    fn a_compaction_is_a_line_that_opens() {
        let made = json!({"id": "3", "kind": "compacted", "summary": "It did **much**."});
        let mut thread = thread(json!([user("1", "go"), agent("2", "fine"), made]));
        let rows = thread.rows("Claude", &Now::default(), &[]);
        let at = rows.iter().position(|row| row.kind == TalkKind::Compacted);
        let at = at.unwrap();
        assert!(rows[at].note == "Conversation compacted" && rows[at].who.is_empty());
        assert!(!rows[at].open && rows[at + 1].kind == TalkKind::End);
        // The answer before it is still the answer.
        assert_eq!(rows[at - 1].look, TalkLook::Latest);
        thread.flip("3", false);
        let rows = thread.rows("Claude", &Now::default(), &[]);
        assert!(rows[at].open && rows[at + 1].kind == TalkKind::Text);
        thread.flip("3", true);
        assert_eq!(thread.rows("Claude", &Now::default(), &[]).len(), at + 2);
        // It is not what became of a message that was sent, and without a summary it only says so.
        let mut talk = Talk::default();
        let id = reply(&mut talk, &thread, "/compact");
        talk.now(id, ReplyState::Sent);
        let made = json!({"id": "4", "kind": "compacted", "summary": ""});
        thread.apply(update(1, false, json!([made]))).unwrap();
        talk.arrived(&thread, false);
        assert_eq!(talk.replies.len(), 1);
        let rows = thread.rows("Claude", &Now::default(), &[]);
        assert_eq!(rows[at + 1].kind, TalkKind::Note);
    }
}
