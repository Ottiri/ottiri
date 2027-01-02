//! What Ottiri tells the user about a session, and how it knows that what they asked for is over
//! (ADR-0021): the [`Notice`] that the Host of a session lists and every device shows, and the
//! [`Receipt`]s by which the Hosts of a Ring follow the letters that agents send each other.
//!
//! **Devices** show what is listed and decide nothing: a notification stands for each notice of
//! [`crate::msg::TerminalInfo::notices`] that is not `seen`, and goes when the notice is `seen` or
//! no longer listed. A device says with [`crate::msg::ClientMsg::NoticeSeen`] that the user saw
//! one. All of it only with [`crate::cap::NOTICE`].
//!
//! **Hosts** ask each other with [`crate::agent_control::AgentOp::Receipts`] what became of the
//! letters they sent. No text of a conversation is in any of it.
//!
#![doc = include_str!("../NOTICES.md")]

use crate::agent_control::TerminalRef;
use crate::msg::ReturnReason;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use uuid::Uuid;

/// The most characters of an agent's own words ([`crate::agent_control::AgentOp::Notify`]).
pub const NOTICE_TEXT_MAX_CHARS: usize = 200;
/// The most bytes of them in a [`Notice`]: the Host cuts longer ones, so that a push holds them.
pub const NOTICE_TEXT_MAX_BYTES: usize = 600;
/// The most bytes of the name of a session in a [`Notice`].
pub const NOTICE_NAME_MAX_BYTES: usize = 120;
/// `notify` per minute of one calling Terminal.
pub const NOTIFIES_PER_MINUTE: u32 = 5;
/// The most letters that one `receipts` asks for.
pub const RECEIPTS_ASKED_MAX: usize = 64;
/// The most letters that a [`Receipt`] names as sent.
pub const RECEIPT_SENT_MAX: usize = 64;
/// An answer to `receipts` is at most this long. What has no room is left out.
pub const RECEIPTS_MAX_BYTES: usize = 200 * 1024;

/// What a [`Notice`] is about. A Terminal has at most one of each, but of `needed` up to five: each thing
/// that its agent needs the user for stands for itself.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[serde(rename_all = "kebab-case")]
pub enum NoticeKind {
    /// The agent shows a question that only the user can answer, such as a Permission Prompt.
    Question,
    /// The agent asks for a right.
    Access,
    /// The agent says in its own words what it needs from the user.
    Needed,
    /// What the user asked for is over.
    Finished,
    /// The session that the user asked ended or failed before that.
    Stopped,
    /// What the user asked for is open, and nothing was heard of it for some time.
    NoNews,
    /// What the user asked for is open for long already.
    StillGoing,
}

impl NoticeKind {
    /// Whether the user has to do something: marked in the list until that is done, also when the
    /// notice is seen.
    pub fn needs_user(self) -> bool {
        matches!(self, Self::Question | Self::Access | Self::Needed)
    }

    /// Whether its notification makes a sound.
    pub fn sounds(self) -> bool {
        !matches!(self, Self::NoNews | Self::StillGoing)
    }
}

/// Why something has no good end, or no news.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "kebab-case")]
pub enum NoticeWhy {
    /// The session was closed, or its program ended.
    Closed,
    /// Its agent reported an error.
    Failed,
    /// Its Host was started again in the middle of the work.
    Restarted,
    /// What became of it could not be found out.
    Unchecked,
    /// Its Host is out of reach.
    Offline,
    /// It gives no sign of life.
    Silent,
}

/// Another session in a [`Notice`]. No `terminal` and no name for one that the reading device is
/// not shown.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct NoticeSession {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal: Option<TerminalRef>,
    /// What the user calls it, else the name of its role or of its agent, at most
    /// [`NOTICE_NAME_MAX_BYTES`]. Never an automatic title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// Something the user is told about a session. The Host makes it, keeps it until it is over, and
/// lists the same one after a restart.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Notice {
    /// A new one for each thing that is told, never used again.
    pub id: Uuid,
    pub kind: NoticeKind,
    /// When it became true (Unix ms of the Host's clock).
    pub at: u64,
    /// The user saw it, on any device: no notification of it stays. It can still need them
    /// ([`NoticeKind::needs_user`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub seen: bool,
    /// The agent's own words (`needed`, `finished`, and `no-news` when it had said that it is
    /// done), on one line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// When the agent said them, if results came after: they are shown with this time and do not
    /// stand as the result.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient"
    )]
    pub text_at: Option<u64>,
    /// The session whose work this belongs to, when it is another one than the notice's.
    #[serde(
        default,
        rename = "for",
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient"
    )]
    pub belongs_to: Option<NoticeSession>,
    /// What went wrong, or why there is no news. With `finished`: what the end leaves open.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient"
    )]
    pub why: Option<NoticeWhy>,
    /// The session that `why` is about, or that is waited for. Absent: the notice's own.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient"
    )]
    pub who: Option<NoticeSession>,
    /// How many more than `who`.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub more: u32,
    /// How many other sessions worked for it.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub worked: u32,
    /// How long it took since the user asked.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient"
    )]
    pub took_ms: Option<u64>,
}

impl Notice {
    /// A new one that says nothing but its kind.
    pub fn new(kind: NoticeKind, at: u64) -> Notice {
        Notice {
            id: Uuid::new_v4(),
            kind,
            at,
            seen: false,
            text: None,
            text_at: None,
            belongs_to: None,
            why: None,
            who: None,
            more: 0,
            worked: 0,
            took_ms: None,
        }
    }
}

/// For whom the user's request in a session still waits, while that session has nothing to do.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
pub struct WaitsFor {
    #[serde(default, flatten)]
    pub who: NoticeSession,
    /// How many more than this one.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub more: u32,
    /// The agent said already that it is done, in these words. The user is told when all is over.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// A letter: a message that Ottiri delivers for an agent, or a note of its own. The Host that
/// sends it makes the id, with [`Uuid::new_v4`], and writes it down before the letter leaves.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Hash, Debug)]
pub struct LetterRef {
    pub letter: Uuid,
    /// The Host it went to (its Ring sign key). Absent: the Host that says this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
}

/// Where a letter is.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "kebab-case")]
pub enum ReceiptState {
    /// It arrived, and nothing proves yet that the agent has read it.
    Waiting,
    /// A turn that has read it goes on, or work that the turn left running.
    Reading,
    /// Each turn that has read it is over.
    Ended,
    /// It was not typed and never will be.
    Returned,
    /// The session ended in the middle, or nothing will prove any more that it has read the letter
    /// ([`Receipt::why`]). What it had sent stays open. When the session goes on with it, the letter
    /// is `reading` again.
    Lost,
    /// This Host does not have it. A Host writes a letter down before it types it: one that it
    /// never had did not arrive.
    Unknown,
}

/// What a Host knows of a letter that it got.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Receipt {
    pub letter: Uuid,
    pub state: ReceiptState,
    /// The letters that were sent in the turns that had read it before.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sent: Vec<LetterRef>,
    /// There are more than [`RECEIPT_SENT_MAX`] of them: what became of all is not known.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cut: bool,
    /// The session that got it.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient"
    )]
    pub session: Option<NoticeSession>,
    /// With `lost`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient"
    )]
    pub why: Option<NoticeWhy>,
    /// How long ago the session gave a sign of life: a time span, because clocks differ.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient"
    )]
    pub silent_ms: Option<u64>,
    /// It had to wait, and was not typed for this reason.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient"
    )]
    pub back: Option<ReturnReason>,
    /// It waits for a free input: it can still come back.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub held: bool,
    /// One of `sent` can still come back, or its sender is still to be told that it did: what it
    /// belongs to is not over.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pending: bool,
    /// The session asks the user something: its silence says nothing.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub needs_you: bool,
}

impl Receipt {
    pub fn new(letter: Uuid, state: ReceiptState) -> Receipt {
        Receipt {
            letter,
            state,
            sent: Vec::new(),
            cut: false,
            session: None,
            why: None,
            silent_ms: None,
            back: None,
            held: false,
            pending: false,
            needs_you: false,
        }
    }
}

/// The answer to [`crate::agent_control::AgentOp::Receipts`].
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug, Default)]
pub struct Receipts {
    /// In the order they were asked for, each letter once. One that is left out had no room in
    /// [`RECEIPTS_MAX_BYTES`] and is asked for again; the first is always there.
    #[serde(default, deserialize_with = "lenient_list")]
    pub receipts: Vec<Receipt>,
}

/// What an agent tells the user with [`crate::agent_control::AgentOp::Notify`].
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "kebab-case")]
pub enum NotifyKind {
    /// The user has to do something.
    Needed,
    /// What they asked for is done.
    Done,
}

/// The answer to [`crate::agent_control::AgentOp::Notify`].
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct Notified {
    pub told: Told,
}

/// Who hears an agent's words, and when.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "kebab-case")]
pub enum Told {
    /// The user, now.
    User,
    /// The user, when everything that came out of their request is over.
    UserAtTheEnd,
    /// The project manager that started the session.
    Manager,
    /// That one, and the user as with `user-at-the-end`: they asked this session themselves.
    ManagerAndUser,
    /// The agent that asked for it, which reads the answer. The user hears of their own request.
    Asker,
}

pub(crate) fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// A field of a newer version that this side cannot read reads as absent.
pub(crate) fn lenient<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    let v = Option::<Value>::deserialize(d)?;
    Ok(v.and_then(|v| serde_json::from_value(v).ok()))
}

/// What of a list this side can read: a notice of a kind that it does not know is not shown, and
/// hides neither the others nor the session.
pub fn lenient_list<'de, D, T>(d: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    let list = match Value::deserialize(d)? {
        Value::Array(list) => list,
        _ => Vec::new(),
    };
    let known = list.into_iter();
    Ok(known
        .filter_map(|one| serde_json::from_value(one).ok())
        .collect())
}

#[cfg(test)]
#[path = "notice_properties.rs"]
mod properties;
