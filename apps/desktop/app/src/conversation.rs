//! What an agent and its people said, and the replies written here. Everything in this file is
//! plain state: `workspace/conversing.rs` connects it to the Host and to the window.
use crate::{
    label,
    markdown::{self, Block, Kind},
    tools,
    workspace::{TalkKind, TalkRow},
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
const MANY: usize = 600;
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
    /// The next reset must not keep what is here.
    shed: bool,
    /// Tool calls that show their input and result.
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

    pub fn flip(&mut self, id: &str) {
        if !self.open.remove(id) {
            self.open.insert(id.to_owned());
        }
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

    /// The thread as the window shows it. `replies` that are not in it yet come last.
    pub fn rows(&self, agent: &str, replies: &[Reply]) -> Vec<TalkRow> {
        let mut rows = Vec::new();
        if self.before.is_some() {
            rows.push(TalkRow {
                kind: TalkKind::Older,
                id: "older".into(),
                busy: self.fetching,
                ..Default::default()
            });
        }
        let mut results = HashMap::new();
        for entry in &self.items {
            if let ChatItem::ToolResult {
                call: Some(call), ..
            } = &entry.item
            {
                results.insert(call.as_str(), entry);
            }
        }
        let calls: HashSet<_> = self
            .items
            .iter()
            .filter_map(|entry| match &entry.item {
                ChatItem::ToolCall { call, .. } => call.as_deref(),
                _ => None,
            })
            .collect();
        let mut author = String::new();
        for entry in &self.items {
            let start = rows.len();
            let (who, mine) = match &entry.item {
                ChatItem::User {
                    text,
                    truncated,
                    from,
                } if from.is_none() && stopped(text) => {
                    rows.push(remark(&entry.id, "Stopped by you"));
                    (agent.to_owned(), false)
                }
                ChatItem::User {
                    text,
                    truncated,
                    from,
                } => {
                    let blocks =
                        self.blocks(&entry.id, || markdown::prose(said(text, from.as_ref())));
                    push_said(&mut rows, &entry.id, &blocks);
                    cut(&mut rows, &entry.id, *truncated);
                    (sender(from.as_ref()), from.is_none())
                }
                ChatItem::Agent { text, truncated } => {
                    let blocks = self.blocks(&entry.id, || markdown::read(text, self.columns));
                    push_said(&mut rows, &entry.id, &blocks);
                    cut(&mut rows, &entry.id, *truncated);
                    (agent.to_owned(), false)
                }
                ChatItem::ToolCall {
                    call,
                    name,
                    summary,
                    input,
                    truncated,
                } => {
                    let result = call.as_deref().and_then(|call| results.get(call));
                    let failed = result.is_some_and(|entry| {
                        matches!(entry.item, ChatItem::ToolResult { error: true, .. })
                    });
                    let open = self.open.contains(&entry.id);
                    rows.push(TalkRow {
                        kind: TalkKind::Tool,
                        id: entry.id.as_str().into(),
                        name: label(name).into(),
                        note: label(summary).into(),
                        warns: failed,
                        open,
                        ..Default::default()
                    });
                    if open {
                        if let Some(input) = input {
                            self.detail(&mut rows, &entry.id, "Input", input, *truncated);
                        }
                        match result.map(|entry| (&entry.id, &entry.item)) {
                            Some((
                                id,
                                ChatItem::ToolResult {
                                    text, truncated, ..
                                },
                            )) => {
                                self.detail(&mut rows, id, "Result", text, *truncated);
                            }
                            _ => rows.push(remark(&entry.id, "No result yet")),
                        }
                    }
                    (agent.to_owned(), false)
                }
                ChatItem::ToolResult {
                    call,
                    text,
                    error,
                    truncated,
                } => {
                    if call.as_deref().is_some_and(|call| calls.contains(call)) {
                        continue;
                    }
                    // Its call is on an older page.
                    let open = self.open.contains(&entry.id);
                    rows.push(TalkRow {
                        kind: TalkKind::Tool,
                        id: entry.id.as_str().into(),
                        name: "Result".into(),
                        note: label(text.lines().next().unwrap_or_default()).into(),
                        warns: *error,
                        open,
                        ..Default::default()
                    });
                    if open {
                        self.detail(&mut rows, &entry.id, "Result", text, *truncated);
                    }
                    (agent.to_owned(), false)
                }
            };
            if rows.len() == start {
                continue;
            }
            let by = format!("{mine}{who}");
            // Each message of a person is one of its own.
            let said = matches!(&entry.item, ChatItem::User { text, from, .. } if from.is_some() || !stopped(text));
            if said || author != by {
                rows[start].who = who.into();
                author = by;
            }
            for row in &mut rows[start..] {
                row.mine = mine;
            }
        }
        for reply in replies {
            let id = reply.id.to_string();
            let start = rows.len();
            push_blocks(&mut rows, &id, "", &markdown::prose(&reply.text));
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
            rows[start].who = "You".into();
            for row in &mut rows[start..] {
                row.mine = true;
            }
        }
        if !rows.is_empty() {
            rows.push(TalkRow {
                kind: TalkKind::End,
                ..Default::default()
            });
        }
        rows
    }

    fn detail(&self, rows: &mut Vec<TalkRow>, id: &str, name: &str, text: &str, more: bool) {
        rows.push(remark(id, name));
        let of = format!("{name} {id}");
        let blocks = self.blocks(&of, || tools::readable(text.trim_matches('\n'), more));
        push_blocks(rows, id, &of, &blocks);
        cut(rows, id, more);
    }
}

fn remark(id: &str, text: &str) -> TalkRow {
    TalkRow {
        kind: TalkKind::Note,
        id: id.into(),
        note: text.into(),
        ..Default::default()
    }
}

fn cut(rows: &mut Vec<TalkRow>, id: &str, truncated: bool) {
    if truncated {
        rows.push(remark(
            id,
            "The Host left out the rest. The terminal has it.",
        ));
    }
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
    push_blocks(rows, id, id, blocks);
    if let Some(first) = rows.get_mut(start) {
        first.copies = format!("said {id}").into();
    }
}

/// `of`: the name these blocks are kept by, or nothing when they are not kept.
fn push_blocks(rows: &mut Vec<TalkRow>, id: &str, of: &str, blocks: &[Block]) {
    let mut follows = false;
    for (number, block) in blocks.iter().enumerate() {
        let copies = block.source.is_some() && !of.is_empty();
        rows.push(TalkRow {
            kind: match block.kind {
                Kind::Text => TalkKind::Text,
                Kind::Heading => TalkKind::Heading,
                Kind::Code => TalkKind::Code,
                Kind::Rule => TalkKind::Rule,
            },
            id: id.into(),
            text: block.text.clone(),
            name: block.mark.as_str().into(),
            depth: block.depth.into(),
            quote: block.quote.into(),
            follows,
            goes_on: block.goes_on,
            copies_code: match copies {
                true => format!("code {number} {of}").into(),
                false => Default::default(),
            },
            ..Default::default()
        });
        follows = block.goes_on;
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

    #[test]
    fn a_call_and_its_result_are_one_line() {
        let mut thread = thread(json!([
            {"id": "0", "kind": "tool-result", "call": "gone", "text": "of an older page"},
            user("1", "go\nnow"),
            agent("2", "**fine**"),
            {"id": "3", "kind": "tool-call", "call": "c", "name": "Bash", "summary": "ls\u{202e}",
             "input": "{}"},
            {"id": "4", "kind": "tool-result", "call": "c", "text": "a\u{1b}[0m\nb", "error": true},
        ]));
        let rows = thread.rows("Claude", &[]);
        let kinds: Vec<_> = rows.iter().map(|row| row.kind).collect();
        use TalkKind::*;
        assert_eq!(kinds, [Older, Tool, Text, Text, Tool, End]);
        let who: Vec<_> = rows.iter().map(|row| row.who.as_str()).collect();
        assert_eq!(who, ["", "Claude", "You", "Claude", "", ""]);
        assert!(rows[4].warns && rows[4].note == "ls");
        thread.flip("3");
        let rows = thread.rows("Claude", &[]);
        assert_eq!(rows.len(), 10);
        assert_eq!(rows[8].text, slint::StyledText::from_plain_text("a[0m\nb"));
        thread.flip("3");
        assert_eq!(thread.rows("Claude", &[]).len(), 6);
    }

    #[test]
    fn a_stopped_turn_is_no_message_of_the_person() {
        let mut thread = thread(json!([user("1", "go"), agent("2", "fine")]));
        let mut talk = Talk::default();
        let id = reply(&mut talk, &thread, "/model x");
        talk.now(id, ReplyState::Sent);
        let no = user("3", "[Request interrupted by user for tool use]");
        thread.apply(update(1, false, json!([no]))).unwrap();
        let rows = thread.rows("Claude", &[]);
        assert_eq!((rows[3].kind, rows[3].who.as_str()), (TalkKind::Note, ""));
        assert!(rows[3].note == "Stopped by you" && !rows[3].mine);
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
        let rows = thread.rows("Claude", &[]);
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
        thread.flip("50");
        let shown = thread.rows("Claude", &[]);
        let again = json!([call(2, 50), agent("2:60", "b")]);
        thread.apply(update(2, true, again)).unwrap();
        assert_eq!(ids(&thread), ["20", "50", "60"]);
        assert!(thread.rows("Claude", &[]) == shown);
        assert_eq!(thread.ask_older(), Some((2, 20)));
        // A file that was written anew has other words at the same place.
        let other = json!([agent("3:50", "else"), agent("3:60", "c")]);
        thread.apply(update(3, true, other)).unwrap();
        assert_eq!(ids(&thread), ["50", "60"]);
        let text = slint::StyledText::from_markdown("c").unwrap();
        assert!(
            thread
                .rows("Claude", &[])
                .iter()
                .any(|row| row.text == text)
        );
        // One that became too long starts over with the last page.
        thread.shed();
        let last = json!([agent("4:60", "c")]);
        thread.apply(update(4, true, last)).unwrap();
        assert_eq!(ids(&thread), ["60"]);
    }
}
