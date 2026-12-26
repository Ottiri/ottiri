//! Renaming a Terminal from the phone: `term.update` with a custom
//! name, or with null to go back to the automatic name. The name is the Daemon-owned
//! `customTitle` the Desktops set; every viewer sees it in the next Terminal list.
//!
//! - **One shape only.** A phone may send `term.update` with no session id and `meta` holding
//!   exactly `{customTitle: string|null}` (ottiri-protocol's
//!   [`is_mobile_custom_title_update`], which [`crate::channel::mobile_sends`] also applies).
//!   [`update`] builds that message from the name alone: there is no parameter that could
//!   add another key or a session id.
//! - **The rules are shared.** [`check_name`] is `normalize_custom_title` of ottiri-protocol:
//!   blank, too long and control characters are [`FfiError::InvalidName`], before anything is
//!   sent. The Daemon checks again; its refusal of a name maps to the same error.
//! - **Only with the capability.** An older Daemon refuses every `term.update` from a phone:
//!   without `term.custom-title.mobile` it is [`FfiError::Unsupported`], nothing sent.
//! - **A local fence first** (as in control.rs): the session the user renamed in
//!   (`session_epoch`) and a Terminal its current list has, otherwise [`FfiError::Stale`].
//! - **The answer.** `Ok` means the Daemon saved the name durably; the app shows it when the
//!   list carries it. [`CUSTOM_TITLE_NOT_DURABLE`] (the name was installed but its save is not
//!   confirmed) is [`FfiError::Indeterminate`] `not-durable`; a request written without an
//!   answer is `Indeterminate` too. Other refusals stay [`FfiError::Daemon`].

use crate::error::FfiError;
use crate::request;
use crate::ring::Core;
use ottiri_protocol::cap;
use ottiri_protocol::msg::ClientMsg;
use ottiri_protocol::terminal_meta::{
    is_mobile_custom_title_update, normalize_custom_title, CustomTitleError, CUSTOM_TITLE_KEY,
    CUSTOM_TITLE_MAX_CHARS,
};
use ottiri_protocol::CUSTOM_TITLE_NOT_DURABLE;
use serde_json::{Map, Value};
use std::sync::Arc;
use std::time::Duration;

/// How long a rename waits for the Daemon (a durable save: a synced file and its rename).
pub(crate) const RENAME_TIMEOUT: Duration = Duration::from_secs(15);

/// The `reason` of an [`FfiError::InvalidName`].
fn reason(e: CustomTitleError) -> &'static str {
    match e {
        CustomTitleError::Blank => "blank",
        CustomTitleError::TooLong => "too-long",
        CustomTitleError::Controls => "controls",
        CustomTitleError::Type => "type",
        CustomTitleError::NonCanonical => "non-canonical",
    }
}

fn invalid(e: CustomTitleError) -> FfiError {
    FfiError::InvalidName {
        reason: reason(e).into(),
        max_chars: CUSTOM_TITLE_MAX_CHARS as u32,
    }
}

/// The name as the Daemon would store it (trimmed), or why it cannot be one.
pub(crate) fn check_name(text: &str) -> Result<String, FfiError> {
    normalize_custom_title(text).map_err(invalid)
}

/// The one `term.update` a phone sends: rename Terminal `terminal` to `name` (already
/// checked), or clear its name (`None`). Its shape is checked against the shared rule before
/// it is returned.
pub(crate) fn update(terminal: uuid::Uuid, name: Option<String>) -> Result<ClientMsg, FfiError> {
    let mut meta = Map::new();
    meta.insert(
        CUSTOM_TITLE_KEY.into(),
        name.map(Value::String).unwrap_or(Value::Null),
    );
    let msg = ClientMsg::TermUpdate {
        terminal,
        session_id: None,
        meta: Some(meta),
    };
    match &msg {
        ClientMsg::TermUpdate {
            session_id, meta, ..
        } if is_mobile_custom_title_update(session_id.as_deref(), meta.as_ref()) => Ok(msg),
        _ => Err(FfiError::internal("not a rename a phone may send")),
    }
}

/// The Daemon's refusal as the app sees it: a name it refused is [`FfiError::InvalidName`],
/// an unconfirmed save is `Indeterminate { not-durable }`, anything else stays as it was.
fn daemon_error(e: FfiError) -> FfiError {
    let FfiError::Daemon { message } = &e else {
        return e;
    };
    if message.starts_with(CUSTOM_TITLE_NOT_DURABLE) {
        return FfiError::Indeterminate {
            reason: "not-durable".into(),
        };
    }
    const NAME_ERRORS: [CustomTitleError; 5] = [
        CustomTitleError::Type,
        CustomTitleError::Blank,
        CustomTitleError::Controls,
        CustomTitleError::TooLong,
        CustomTitleError::NonCanonical,
    ];
    match NAME_ERRORS.into_iter().find(|n| *message == n.to_string()) {
        Some(n) => invalid(n),
        None => e,
    }
}

/// Renames Terminal `id` of Host `host` to `name`, or restores its automatic name (`None`),
/// on session `epoch` of the Host only.
pub(crate) async fn rename_terminal(
    core: Arc<Core>,
    host: String,
    id: String,
    name: Option<String>,
    epoch: u64,
) -> Result<(), FfiError> {
    let terminal: uuid::Uuid = id
        .parse()
        .map_err(|_| FfiError::internal("not a Terminal id"))?;
    let name = name.as_deref().map(check_name).transpose()?;
    let msg = update(terminal, name)?;
    let t = request::target_checked(&core, &host, &[cap::TERM_CUSTOM_TITLE_MOBILE], |h| {
        request::fence_terminal(h, epoch, &id).map(|_| ())
    })?;
    t.call(&msg, RENAME_TIMEOUT).await.map_err(daemon_error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channel::mobile_sends;
    use serde_json::json;

    fn wire(m: &ClientMsg) -> Value {
        serde_json::to_value(m).unwrap()
    }

    #[test]
    fn a_rename_is_the_one_shape_a_phone_may_send() {
        let t = uuid::Uuid::nil();
        let m = update(t, Some("Review queue".into())).unwrap();
        assert!(mobile_sends(&m));
        assert_eq!(
            wire(&m),
            json!({"t": "term.update", "terminal": t, "sessionId": null, "meta": {"customTitle": "Review queue"}})
        );
        let m = update(t, None).unwrap();
        assert!(mobile_sends(&m));
        assert_eq!(
            wire(&m),
            json!({"t": "term.update", "terminal": t, "sessionId": null, "meta": {"customTitle": null}})
        );
    }

    #[test]
    fn other_updates_are_never_sent_by_a_phone() {
        let t = uuid::Uuid::nil();
        let upd = |session_id: Option<&str>, meta: Option<Value>| ClientMsg::TermUpdate {
            terminal: t,
            session_id: session_id.map(String::from),
            meta: meta.map(|m| m.as_object().unwrap().clone()),
        };
        for m in [
            upd(None, None),
            upd(None, Some(json!({}))),
            upd(None, Some(json!({"title": "auto"}))),
            upd(None, Some(json!({"customTitle": "n", "title": "auto"}))),
            upd(None, Some(json!({"customTitle": 7}))),
            upd(Some("-cx"), Some(json!({"customTitle": "n"}))),
        ] {
            assert!(!mobile_sends(&m), "{m:?}");
        }
    }

    #[test]
    fn names_follow_the_shared_rules() {
        assert_eq!(
            check_name("  Release notes 📝 "),
            Ok("Release notes 📝".into())
        );
        let bad = |text: &str, r: &str| {
            assert_eq!(
                check_name(text),
                Err(FfiError::InvalidName {
                    reason: r.into(),
                    max_chars: 256
                }),
                "{text:?}"
            )
        };
        bad("", "blank");
        bad("   ", "blank");
        bad("a\nb", "controls");
        bad("a\u{7}", "controls");
        bad("a\u{2028}b", "controls");
        bad(&"x".repeat(257), "too-long");
        assert!(check_name(&"é".repeat(256)).is_ok());
    }

    #[test]
    fn daemon_refusals_are_told_apart() {
        let d = |m: &str| FfiError::Daemon { message: m.into() };
        assert_eq!(
            daemon_error(d(&format!(
                "{CUSTOM_TITLE_NOT_DURABLE} directory sync failed"
            ))),
            FfiError::Indeterminate {
                reason: "not-durable".into()
            }
        );
        assert!(daemon_error(d(CUSTOM_TITLE_NOT_DURABLE)).is_indeterminate());
        assert_eq!(
            daemon_error(d(&CustomTitleError::Blank.to_string())),
            FfiError::InvalidName {
                reason: "blank".into(),
                max_chars: 256
            }
        );
        let forbidden = daemon_error(d("forbidden for mobile: term.update"));
        assert!(forbidden.is_forbidden());
        assert_eq!(
            daemon_error(d("unknown terminal 00000000-0000-0000-0000-000000000000")),
            d("unknown terminal 00000000-0000-0000-0000-000000000000")
        );
        assert_eq!(daemon_error(FfiError::HostOffline), FfiError::HostOffline);
    }
}
