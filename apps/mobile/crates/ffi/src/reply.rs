//! Replies from the Chat View: the phone sends `term.submit`, and
//! the Daemon holds the reply in the Terminal's reply queue until the agent's chat composer
//! shows, then types it as one bracketed paste followed by Enter. A reply never takes the
//! Terminal's size.
//!
//! - **The text rules are shared.** `ottiri_protocol::msg::submit_text` runs here before
//!   anything else (the Daemon runs it again): blank text, more than 16 KiB and control
//!   characters other than newline and tab are [`FfiError::InvalidReply`], and nothing is
//!   sent. A reply that starts with `/` or `!` passes through, as typed at a Desktop.
//! - **A local fence first** (as in control.rs): the reply goes out only on the Host session
//!   the user typed it in (`session_epoch`; otherwise [`FfiError::Stale`]), only for a
//!   directly run Claude Code or Codex Terminal that session's current list has and that
//!   has not exited (otherwise `Stale { terminal }`), and never while that list shows it
//!   needs you or a Permission Prompt (`ReplyRefused { needs-you }`).
//! - **The Daemon admits it or refuses it.** A refusal types nothing; each is a
//!   [`FfiError::ReplyRefused`] reason with `returned: false` (see [`refusal`]), including
//!   `queue-full` (eight replies wait already). The admission answer comes within
//!   [`SUBMIT_TIMEOUT`]; a reply written without one is [`FfiError::Indeterminate`]
//!   (`ended`, `timeout`): check the conversation before sending again.
//! - **Then it waits in the reply book** ([`crate::reply_book`]), which survives the Host
//!   session: its listener hears `Queued` and `Typing`; the outcome is `Ok` (paste and Enter
//!   were typed), `ReplyRefused { returned: true }` with the reason it came back for, or
//!   `Indeterminate` (`unconfirmed`: pasted, Enter not typed; `unknown`: the Daemon no
//!   longer knows it, after a restart; `timeout`; `ended`). Nothing is ever sent again by
//!   itself.
//! - **Cancel** ([`cancel_reply`]) takes a reply back while it is still queued: its outcome
//!   is then `ReplyRefused { cancelled, returned: true }`.
//!
//! **A photo** goes with the reply when the Host has `term.submit-files` too. It is
//! cleaned and size checked here first ([`crate::photo`]; `InvalidReply { photo }` or
//! `{ photo-too-large }`, nothing sent), uploaded with `call save_dropped_file` into the
//! Daemon's private drop directory, then named in the reply's `files`: the Daemon types its
//! path as a paste of its own before the text, which may then be blank. The upload changes
//! nothing the user sees, so an unanswered upload is `HostOffline` or `Timeout`, never
//! indeterminate (an orphaned file is swept within 3 days). The session is fenced again
//! before the reply goes out: the path is only valid on the Host that saved it. A refused
//! path (`not a dropped file`) or too many files stay [`FfiError::Daemon`].

use crate::caps::{TERM_SUBMIT, TERM_SUBMIT_FILES};
use crate::error::FfiError;
use crate::photo::{self, PhotoError};
use crate::reply_book::Answer;
use crate::request;
use crate::ring::Core;
use crate::types::AgentState;
use crate::ReplyListener;
use ottiri_protocol::msg::{
    submit_reply, ClientMsg, ReplyState, ReturnReason, SubmitAccepted, SubmitTextError,
    SUBMIT_NEEDS_YOU, SUBMIT_NOT_CHAT, SUBMIT_NO_NONBLOCK, SUBMIT_QUEUE_FULL, SUBMIT_STUCK,
    SUBMIT_UNSUPPORTED,
};
use std::sync::Arc;
use std::time::Duration;

/// How long a `term.submit` waits for the Daemon's admission answer (`queued`, or a
/// refusal). The outcome comes later, through the reply book.
pub(crate) const SUBMIT_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a `term.submit-cancel` waits for the Daemon.
const CANCEL_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a photo's upload waits for the Daemon (as the Desktop's uploads: a slow link
/// carries the 2 MiB in about 40 Relay envelopes).
pub(crate) const UPLOAD_TIMEOUT: Duration = Duration::from_secs(120);
/// The name a photo is saved under on the Host (the Daemon makes the file name unique).
const PHOTO_NAME: &str = "photo.jpg";

/// The agents a reply can go to (the ones with a Chat View).
const REPLY_AGENTS: [&str; 2] = ["claude", "codex"];

/// The Daemon's refusals that are not constants of ottiri-protocol (ottiri-host `terminal.rs`).
const EXITED: &str = "terminal has exited";
const BACKLOG_FULL: &str = "input backlog full";
/// The prefix of the Daemon's refusal for a Terminal it does not have.
const UNKNOWN_TERMINAL: &str = "unknown terminal";

fn refused(reason: &str) -> FfiError {
    FfiError::ReplyRefused {
        reason: reason.into(),
        returned: false,
    }
}

/// A text the shared rules refuse, as the app sees it.
fn invalid(e: SubmitTextError) -> FfiError {
    FfiError::InvalidReply {
        reason: match e {
            SubmitTextError::Blank => "blank",
            SubmitTextError::TooLong => "too-long",
            SubmitTextError::Control => "control",
        }
        .into(),
    }
}

/// The Host's session is still number `epoch`, and its current list has Terminal `id` as a
/// running Claude Code or Codex Terminal that neither needs you nor shows a Permission
/// Prompt. Checked under the lock that captures the session's channel.
fn fence(host: &crate::hosts::Host, epoch: u64, id: &str) -> Result<(), FfiError> {
    let t = request::fence_terminal(host, epoch, id)?;
    let agent_ok = t
        .agent
        .as_deref()
        .is_some_and(|a| REPLY_AGENTS.contains(&a));
    if t.exit_code.is_some() || !agent_ok {
        return Err(FfiError::Stale {
            reason: "terminal".into(),
        });
    }
    if t.agent_status == Some(AgentState::NeedsYou) || t.prompt.is_some() {
        return Err(refused("needs-you"));
    }
    Ok(())
}

/// Why the photo the app's re-encode produced cannot be sent, as the app sees it.
fn invalid_photo(e: PhotoError) -> FfiError {
    FfiError::InvalidReply {
        reason: match e {
            PhotoError::Invalid(_) => "photo",
            PhotoError::TooLarge => "photo-too-large",
        }
        .into(),
    }
}

/// Sends `text` to agent Terminal `id` of Host `host` as reply `reply_id` (the app's own,
/// [`crate::new_reply_id`]; one per attempt), with `photo` (standard base64 of a JPEG) when
/// there is one, on session `epoch` of the Host only, and waits for its outcome; `progress`
/// hears where it is meanwhile (see the module docs).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn send_reply(
    core: Arc<Core>,
    lease: u64,
    host: String,
    id: String,
    text: String,
    photo: Option<String>,
    epoch: u64,
    observed_completion_id: Option<String>,
    reply_id: String,
    progress: Arc<dyn ReplyListener>,
) -> Result<(), FfiError> {
    let terminal: uuid::Uuid = id
        .parse()
        .map_err(|_| FfiError::internal("not a Terminal id"))?;
    let reply: uuid::Uuid = reply_id
        .parse()
        .map_err(|_| FfiError::internal("not a reply id"))?;
    // Forget (or a removed phone) after this point: the reply does not enter the book.
    let book_fence = core.replies.fence();
    // With a photo the text may be blank (no caption).
    let text = submit_reply(&text, usize::from(photo.is_some()))
        .map_err(invalid)?
        .unwrap_or_default();
    let photo = photo
        .map(|p| photo::prepare(&p).map_err(invalid_photo))
        .transpose()?;
    // Capture before upload/await; never obtain a newer completion from a later list.
    let mut handled_completion_id = None;
    request::target_checked(&core, &host, &[TERM_SUBMIT], |h| {
        fence(h, epoch, &id)?;
        handled_completion_id = crate::attention::observed(h, &observed_completion_id);
        Ok(())
    })?;
    let (t, files) = match photo {
        None => (
            request::target_checked(&core, &host, &[TERM_SUBMIT], |h| fence(h, epoch, &id))?,
            vec![],
        ),
        Some(photo) => {
            let needs = [TERM_SUBMIT, TERM_SUBMIT_FILES];
            let t = request::target_checked(&core, &host, &needs, |h| fence(h, epoch, &id))?;
            let upload = ClientMsg::Call {
                method: "save_dropped_file".into(),
                params: serde_json::json!({ "bytesBase64": photo, "name": PHOTO_NAME }),
            };
            drop(photo);
            // Nothing reaches the agent by the upload: unanswered, it is offline or timed out.
            let path = request::read_outcome(t.channel.request(&upload, UPLOAD_TIMEOUT).await)?;
            drop(upload);
            let path = path
                .as_str()
                .filter(|p| !p.is_empty())
                .ok_or_else(|| FfiError::internal("save_dropped_file answered no path"))?
                .to_string();
            // Still the session (and the Terminal) the user replied on: the path is that
            // Host's.
            let t = request::target_checked(&core, &host, &needs, |h| fence(h, epoch, &id))?;
            (t, vec![path])
        }
    };
    let msg = ClientMsg::TermSubmit {
        handled_completion_id,
        terminal,
        reply,
        text,
        files,
    };
    // In the book before it goes out: no state of it is missed.
    let waiting = core.replies.register(
        t.key,
        terminal,
        reply,
        t.channel.token(),
        lease,
        book_fence,
        progress,
    )?;
    // Still a Host of the Ring: a Host removed before the reply entered failed no waiter of
    // it (`ReplyBook::fail_host` runs after the Host is out).
    request::target_checked(&core, &host, &[TERM_SUBMIT], |h| fence(h, epoch, &id))?;
    let state = admission(t.call(&msg, SUBMIT_TIMEOUT).await)?;
    // The outcome may come on a later session: nothing of this one is held meanwhile.
    drop((t, msg, core));
    waiting.admitted(state).await
}

/// Takes reply `reply_id` to Terminal `id` of Host `host` back while it is still queued on
/// the Host (any current session of the Host). True: it is taken back, now or before (its
/// `send_reply` ends `ReplyRefused { cancelled, returned: true }`); false: it is being typed
/// or has another outcome, which its `send_reply` gets.
pub(crate) async fn cancel_reply(
    core: Arc<Core>,
    host: String,
    id: String,
    reply_id: String,
) -> Result<bool, FfiError> {
    let terminal: uuid::Uuid = id
        .parse()
        .map_err(|_| FfiError::internal("not a Terminal id"))?;
    let reply: uuid::Uuid = reply_id
        .parse()
        .map_err(|_| FfiError::internal("not a reply id"))?;
    let t = request::target(&core, &host, &[TERM_SUBMIT])?;
    let since = core.replies.revision(t.key, terminal, reply);
    let v = t
        .call(
            &ClientMsg::TermSubmitCancel { terminal, reply },
            CANCEL_TIMEOUT,
        )
        .await?;
    let state = serde_json::from_value::<SubmitAccepted>(v)
        .map_err(FfiError::internal)?
        .state;
    let cancelled = state
        == ReplyState::Returned {
            reason: ReturnReason::Cancelled,
        };
    // A final state is the same as its event says (`unknown` is no news about a reply this
    // phone sent); a snapshot that is not final may be older than an event: never applied.
    if let (Some(since), false) = (since, state == ReplyState::Unknown) {
        core.replies
            .answer(t.key, terminal, reply, state, since, Answer::Cancel);
    }
    Ok(cancelled)
}

/// The Daemon's answer to a `term.submit`: the reply's state at admission, or why nothing
/// will be typed (see the module docs).
fn admission(r: Result<serde_json::Value, FfiError>) -> Result<ReplyState, FfiError> {
    match r {
        Ok(v) => serde_json::from_value::<SubmitAccepted>(v)
            .map(|a| a.state)
            .map_err(|e| FfiError::internal(format!("term.submit answer: {e}"))),
        Err(FfiError::Daemon { message }) => {
            Err(refusal(&message).unwrap_or(FfiError::Daemon { message }))
        }
        Err(e) => Err(e),
    }
}

/// The `ReplyRefused` reason of a Daemon refusal of `term.submit` (nothing was typed), the
/// text rule it names, or `None` for any other message.
fn refusal(message: &str) -> Option<FfiError> {
    let reason = match message {
        SUBMIT_NEEDS_YOU => "needs-you",
        SUBMIT_QUEUE_FULL => "queue-full",
        SUBMIT_NOT_CHAT => "not-chat",
        EXITED => "ended",
        BACKLOG_FULL => "backlog-full",
        SUBMIT_STUCK => "stuck",
        SUBMIT_NO_NONBLOCK => "no-nonblock",
        SUBMIT_UNSUPPORTED => "unsupported",
        m if m.starts_with(UNKNOWN_TERMINAL) => "gone",
        m => {
            let rule = [
                SubmitTextError::Blank,
                SubmitTextError::TooLong,
                SubmitTextError::Control,
            ]
            .into_iter()
            .find(|e| e.to_string() == m)?;
            return Some(invalid(rule));
        }
    };
    Some(refused(reason))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channel::mobile_sends;
    use base64::Engine as _;
    use serde_json::json;

    fn daemon(m: &str) -> Result<serde_json::Value, FfiError> {
        Err(FfiError::Daemon { message: m.into() })
    }

    #[test]
    fn refusals_map_to_reasons() {
        // Admitted: the state it has then (the outcome comes through the reply book).
        assert_eq!(
            admission(Ok(json!({"state": "queued"}))),
            Ok(ReplyState::Queued)
        );
        assert_eq!(
            admission(Ok(json!({"state": "typing"}))),
            Ok(ReplyState::Typing)
        );
        // A repeated id answers any state.
        assert_eq!(
            admission(Ok(json!({"state": "returned", "reason": "expired"}))),
            Ok(ReplyState::Returned {
                reason: ReturnReason::Expired
            })
        );
        assert!(matches!(
            admission(Ok(json!(null))),
            Err(FfiError::Internal { .. })
        ));
        for (m, reason) in [
            (SUBMIT_NEEDS_YOU, "needs-you"),
            (SUBMIT_QUEUE_FULL, "queue-full"),
            (SUBMIT_NOT_CHAT, "not-chat"),
            ("terminal has exited", "ended"),
            ("input backlog full", "backlog-full"),
            (SUBMIT_STUCK, "stuck"),
            (SUBMIT_NO_NONBLOCK, "no-nonblock"),
            (SUBMIT_UNSUPPORTED, "unsupported"),
            (
                "unknown terminal 6f1c1a52-77d4-4f43-9a8e-4b8f0c0a2d11",
                "gone",
            ),
        ] {
            assert_eq!(admission(daemon(m)), Err(refused(reason)), "{m}");
        }
        // No refusal at admission: a reply the agent cannot take yet is queued.
        let old_not_ready = "agent does not accept pasted input yet";
        assert_eq!(
            admission(daemon(old_not_ready)),
            Err(FfiError::Daemon {
                message: old_not_ready.into()
            })
        );
        // The text rules, should the Daemon's differ from the phone's.
        for (m, reason) in [
            ("reply is blank", "blank"),
            ("reply is too long", "too-long"),
            ("reply contains control characters", "control"),
        ] {
            assert_eq!(
                admission(daemon(m)),
                Err(FfiError::InvalidReply {
                    reason: reason.into()
                }),
                "{m}"
            );
        }
        // The role's refusal passes through (`is_forbidden`), as does anything unknown.
        for m in ["forbidden for mobile: term.submit", "something new"] {
            assert_eq!(
                admission(daemon(m)),
                Err(FfiError::Daemon { message: m.into() })
            );
        }
        assert!(admission(daemon("forbidden for mobile: x"))
            .unwrap_err()
            .is_forbidden());
        // Written without an answer stays indeterminate; not sent stays not sent.
        let ind = FfiError::Indeterminate {
            reason: "ended".into(),
        };
        assert_eq!(admission(Err(ind.clone())), Err(ind));
        assert_eq!(
            admission(Err(FfiError::HostOffline)),
            Err(FfiError::HostOffline)
        );
    }

    /// The wire shapes of `ottiri-protocol/testdata/reply-queue.json` decode as the reply
    /// book reads them, through the production decoder.
    #[test]
    fn reply_queue_vectors_decode() {
        use crate::reply_book::final_outcome;
        use ottiri_protocol::msg::{decode_server, ReplyStatusEntry, ServerMsg};
        let returned = |reason: &str| {
            Some(Err(FfiError::ReplyRefused {
                reason: reason.into(),
                returned: true,
            }))
        };
        let ind = |reason: &str| {
            Some(Err(FfiError::Indeterminate {
                reason: reason.into(),
            }))
        };
        for (json, want) in [
            (r#"{"state":"queued"}"#, None),
            (r#"{"state":"typing"}"#, None),
            (r#"{"state":"sent"}"#, Some(Ok(()))),
            (r#"{"state":"unconfirmed"}"#, ind("unconfirmed")),
            (r#"{"state":"unknown"}"#, ind("unknown")),
            (
                r#"{"state":"returned","reason":"needs-you"}"#,
                returned("needs-you"),
            ),
            (
                r#"{"state":"returned","reason":"ended"}"#,
                returned("ended"),
            ),
            (
                r#"{"state":"returned","reason":"expired"}"#,
                returned("expired"),
            ),
            (
                r#"{"state":"returned","reason":"not-ready"}"#,
                returned("not-ready"),
            ),
            (
                r#"{"state":"returned","reason":"cancelled"}"#,
                returned("cancelled"),
            ),
            (
                r#"{"state":"returned","reason":"stopping"}"#,
                returned("stopping"),
            ),
            (
                r#"{"state":"returned","reason":"stuck"}"#,
                returned("stuck"),
            ),
            // A reason a newer Daemon has: still not typed.
            (
                r#"{"state":"returned","reason":"brand-new"}"#,
                returned("other"),
            ),
        ] {
            let s = admission(Ok(serde_json::from_str(json).unwrap())).unwrap();
            assert_eq!(final_outcome(&s), want, "{json}");
        }
        let ev = r#"{"t":"term.submit-state","terminal":"00000000-0000-0000-0000-000000000007","reply":"00000000-0000-0000-0000-0000000000a1","state":"returned","reason":"needs-you"}"#;
        match decode_server(ev.as_bytes()).unwrap() {
            ServerMsg::TermSubmitState {
                terminal,
                reply,
                state,
                ..
            } => {
                assert_eq!(terminal.to_string(), "00000000-0000-0000-0000-000000000007");
                assert_eq!(reply.to_string(), "00000000-0000-0000-0000-0000000000a1");
                assert_eq!(final_outcome(&state), returned("needs-you"));
            }
            m => panic!("{m:?}"),
        }
        let status = json!([
            {"reply": "00000000-0000-0000-0000-0000000000a1", "state": "sent"},
            {"reply": "00000000-0000-0000-0000-0000000000a2", "state": "returned", "reason": "expired"},
            {"reply": "00000000-0000-0000-0000-0000000000a3", "state": "unknown"}
        ]);
        let got: Vec<ReplyStatusEntry> = serde_json::from_value(status).unwrap();
        assert_eq!(got.len(), 3);
        assert_eq!(got[2].state, ReplyState::Unknown);
    }

    #[test]
    fn invalid_text_sends_nothing() {
        // No Ring at all: the text is refused before any Host is looked up.
        let dir = tempfile_dir();
        let core =
            crate::ring::Core::open(crate::ring::Config::new(dir.clone()), Arc::new(NoListener))
                .unwrap()
                .0;
        let id = "6f1c1a52-77d4-4f43-9a8e-4b8f0c0a2d11";
        let send = |text: &str, photo: Option<String>| {
            block_on(send_reply(
                core.clone(),
                1,
                "not a host key".into(),
                id.into(),
                text.into(),
                photo,
                1,
                None,
                "8f1c1a52-77d4-4f43-9a8e-4b8f0c0a2d11".into(),
                Arc::new(NoProgress),
            ))
        };
        let refused = |reason: &str| {
            Err(FfiError::InvalidReply {
                reason: reason.into(),
            })
        };
        for (text, reason) in [
            ("  \n ", "blank"),
            ("a\x1b[201~b", "control"),
            ("a\0b", "control"),
        ] {
            assert_eq!(send(text, None), refused(reason), "{text:?}");
        }
        let long = "x".repeat(ottiri_protocol::msg::SUBMIT_MAX_BYTES + 1);
        assert_eq!(send(&long, None), refused("too-long"));
        // A valid text goes on to the Host lookup (which fails here: no such Host).
        assert_eq!(send("/compact\r\n", None), Err(FfiError::UnknownHost));
        // A photo: the text may be blank, the rules still apply to a caption, and the photo
        // is checked before any Host is looked up.
        let jpeg = {
            use crate::photo::fixture::*;
            let mut j = vec![0xFF, 0xD8];
            j.extend(jfif());
            j.extend(exif_gps());
            j.extend(tables());
            j.extend(scan(0x11));
            j.extend([0xFF, 0xD9]);
            base64::engine::general_purpose::STANDARD.encode(j)
        };
        assert_eq!(send(" \n", Some(jpeg.clone())), Err(FfiError::UnknownHost));
        assert_eq!(send("", Some(jpeg.clone())), Err(FfiError::UnknownHost));
        assert_eq!(send("a\x07", Some(jpeg)), refused("control"));
        let png = base64::engine::general_purpose::STANDARD.encode(b"\x89PNG\r\n\x1a\n");
        assert_eq!(send("look", Some(png)), refused("photo"));
        assert_eq!(send("look", Some("not base64!".into())), refused("photo"));
        let huge = "A".repeat(crate::photo::PHOTO_MAX_BYTES * 3);
        assert_eq!(send("", Some(huge)), refused("photo-too-large"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_mobile_sends_replies() {
        let nil = uuid::Uuid::nil();
        assert!(mobile_sends(&ClientMsg::TermSubmit {
            handled_completion_id: None,
            terminal: nil,
            reply: nil,
            text: "x".into(),
            files: vec!["/tmp/x.jpg".into()],
        }));
        assert!(mobile_sends(&ClientMsg::TermSubmitStatus {
            terminal: nil,
            replies: vec![nil],
        }));
        assert!(mobile_sends(&ClientMsg::TermSubmitCancel {
            terminal: nil,
            reply: nil,
        }));
    }

    struct NoProgress;
    impl ReplyListener for NoProgress {
        fn on_progress(&self, _: crate::ReplyProgress) -> Result<(), FfiError> {
            Ok(())
        }
    }

    struct NoListener;
    impl crate::RingListener for NoListener {
        fn on_snapshot(&self, _: crate::RingSnapshot) -> Result<(), FfiError> {
            Ok(())
        }
    }

    fn tempfile_dir() -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!(
            "of-reply-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// Polls `f` on this thread until it is ready (the export's futures need no runtime).
    fn block_on<F: std::future::Future>(f: F) -> F::Output {
        use std::task::{Context, Poll, Wake, Waker};
        struct Unpark(std::thread::Thread);
        impl Wake for Unpark {
            fn wake(self: Arc<Self>) {
                self.0.unpark();
            }
        }
        let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
        let mut cx = Context::from_waker(&waker);
        let mut f = std::pin::pin!(f);
        loop {
            if let Poll::Ready(v) = f.as_mut().poll(&mut cx) {
                return v;
            }
            std::thread::park();
        }
    }
}

#[cfg(test)]
#[path = "reply_properties.rs"]
mod properties;
