//! The one error type the app sees. `Pairing.code` is `PairError::as_code` from
//! ottiri-protocol (`expired`, `used`, `role`, `duplicate`, `full`, `publish_failed`, `pin`,
//! `crypto`, `not_found`, `timeout`, `cancelled`, `relay`, `protocol`, `invalid_code`,
//! `rate_limited` (the Relay answered HTTP 429 to opening the pairing slot), `stale`,
//! `cancelled_by_desktop`, `not_committed` and `publication_uncertain`).

use ottiri_protocol::ring::pairing::PairError;
use ottiri_protocol::ring::relay::sessions::SessionError;
use ottiri_protocol::ring::RingError;

#[derive(Debug, Clone, PartialEq, thiserror::Error, uniffi::Error)]
pub enum FfiError {
    #[error("this phone is not paired")]
    NotPaired,
    #[error("this phone is paired already")]
    AlreadyPaired,
    #[error("another operation is running")]
    Busy,
    #[error("not a pairing code: {message}")]
    InvalidOffer { message: String },
    #[error("pairing failed: {code}")]
    Pairing { code: String },
    #[error("the relay refused: {code}")]
    Relay {
        code: String,
        detail: Option<String>,
    },
    #[error("cannot reach the relay: {message}")]
    Connect { message: String },
    #[error("timed out")]
    Timeout,
    #[error("session: {kind}")]
    Session { kind: String },
    #[error("keystore: {message}")]
    Keystore { message: String },
    /// The wrapped keys cannot be unwrapped any more: reset this phone and pair again.
    #[error("this phone's keys are not available any more")]
    KeysUnavailable,
    #[error("storage: {message}")]
    Storage { message: String },
    #[error("internal: {message}")]
    Internal { message: String },
    /// Not a Host of this Ring (or not a Host key at all).
    #[error("not a computer of this ring")]
    UnknownHost,
    /// The Host's session is not Ready, or it broke before the request was written: nothing
    /// reached the Daemon.
    #[error("the computer is not connected")]
    HostOffline,
    /// The Host's Daemon lacks `capability` (an older Ottiri): nothing was sent.
    #[error("the computer does not support {capability}")]
    Unsupported { capability: String },
    /// The Daemon answered with an error. See [`FfiError::is_forbidden`] and
    /// [`FfiError::is_indeterminate`].
    #[error("the computer refused: {message}")]
    Daemon { message: String },
    /// The request was written but no answer came (`reason`: `ended`, the session ended
    /// first; `timeout`, the deadline passed first): the Daemon may have acted on it.
    #[error("no answer ({reason})")]
    Indeterminate { reason: String },
    /// What the request was checked against is out of date (`reason`: `session`, the Host's
    /// session is not the one the app expected; `terminal`, the Terminal is no longer listed
    /// or no longer eligible): nothing was sent.
    #[error("out of date ({reason}): nothing was sent")]
    Stale { reason: String },
    /// A Chat View reply was not typed, and never will be (reply.rs).
    ///
    /// `returned: false`: the Daemon (or the phone's own check of the Host's list) refused it
    /// when it was sent. `reason`: `needs-you`, `not-chat`, `ended`, `backlog-full`, `stuck`,
    /// `no-nonblock`, `unsupported`, `queue-full` (eight replies wait already), `gone`.
    ///
    /// `returned: true`: it waited in the Terminal's reply queue on the Host and came back.
    /// `reason`: `needs-you`, `ended`, `expired`, `not-ready`,
    /// `cancelled`, `stopping`, `stuck`, `other` (a reason this core does not
    /// know).
    #[error("the reply was refused ({reason}): nothing was typed")]
    ReplyRefused { reason: String, returned: bool },
    /// The reply's text breaks the shared rules (`reason`: `blank`, `too-long`, `control`),
    /// or its photo is not a JPEG that parses (`photo`) or is over 2 MiB once its metadata
    /// is stripped (`photo-too-large`): nothing was sent.
    #[error("the reply cannot be sent ({reason})")]
    InvalidReply { reason: String },
    /// A Terminal name breaks the shared rules (`reason`: `blank`, `too-long`, `controls`;
    /// from a Daemon also `type`, `non-canonical`). `max_chars`: the limit in Unicode scalar
    /// values. When checked on the phone nothing was sent.
    #[error("the name cannot be used ({reason})")]
    InvalidName { reason: String, max_chars: u32 },
    /// A Startup Parameter breaks the shared rules of ottiri-protocol (`reason`: `empty`,
    /// `too-long`, `control`, `too-many`, `duplicate`): nothing was sent.
    #[error("the startup parameter cannot be used ({reason})")]
    InvalidParameter { reason: String },
    /// The Daemon refused one Startup Parameter and changed nothing. `entry`: as the Daemon
    /// wrote it (for `secret`, `inlineConfig` and `shellValue` only the option and key, never
    /// the value); `code`: its reason code (ottiri-protocol `RefusalCode`); `reason`: the
    /// Daemon's English text.
    #[error("startup parameter refused ({code})")]
    ParameterRefused {
        entry: String,
        code: String,
        reason: String,
    },
    /// A Ring change (approving a Device Code, removing a machine) failed. `code`:
    /// `invalid_code`, `unknown_word`, `not_found`, `closed`, `expired`, `already_used`,
    /// `not_approver`, `not_authorized`, `offline`, `cancelled`, `conflict`, `refused`,
    /// `uncertain` (sent, outcome unknown: it is checked by itself), `busy` (another change
    /// runs or is finishing). Never carries the words.
    #[error("ring change: {code}")]
    Ring { code: String },
    /// The Daemon refused a rights change (rights.rs) with an agent-surface code
    /// (ottiri-protocol `ErrorCode`: `already_held`, `limit_reached`, `not_found`,
    /// `unknown_terminal`, `self_target`, `not_agent`, `remote_unsupported`, `bad_request`,
    /// `person_only`, `exited`, `save_failed`, …) and its English `message`.
    #[error("rights change refused ({code})")]
    Rights { code: String, message: String },
}

impl FfiError {
    pub(crate) fn ring(code: &str) -> Self {
        FfiError::Ring { code: code.into() }
    }

    pub(crate) fn storage(e: impl std::fmt::Display) -> Self {
        FfiError::Storage {
            message: e.to_string(),
        }
    }

    pub(crate) fn internal(e: impl std::fmt::Display) -> Self {
        FfiError::Internal {
            message: e.to_string(),
        }
    }

    /// The Daemon refused because of the Mobile role (an unknown Project, a request a phone
    /// may not make).
    pub fn is_forbidden(&self) -> bool {
        matches!(self, FfiError::Daemon { message } if message.starts_with(FORBIDDEN))
    }

    /// The outcome is unknown: the request was sent without an answer, or the Daemon said
    /// a `term.open` may have started a Terminal (`OPEN_INDETERMINATE`). Check before
    /// retrying.
    pub fn is_indeterminate(&self) -> bool {
        match self {
            FfiError::Indeterminate { .. } => true,
            FfiError::Daemon { message } => message.starts_with(OPEN_INDETERMINATE),
            _ => false,
        }
    }
}

/// The Daemon's answer to a Startup Parameters Relaunch as the app sees it: a refusal that
/// names one entry is [`FfiError::ParameterRefused`]; a Relaunch whose save failed (the new
/// process runs, a restart may not bring it back) is `Indeterminate { not-durable }`, so the
/// app reconciles from the next list; anything else stays as it was.
pub(crate) fn refusal(e: FfiError) -> FfiError {
    let FfiError::Daemon { message } = &e else {
        return e;
    };
    if message.starts_with(RELAUNCHED_NOT_SAVED) {
        return FfiError::Indeterminate {
            reason: "not-durable".into(),
        };
    }
    match ottiri_protocol::startup_params::Refusal::parse(message) {
        Some(r) => FfiError::ParameterRefused {
            entry: r.entry,
            code: r.code.as_str().to_string(),
            reason: r.reason,
        },
        None => unknown_refusal(message).unwrap_or(e),
    }
}

/// A refusal in the protocol's form whose code this pin does not know (a newer Daemon):
/// kept with its code as written, so the app shows the Daemon's English reason. The form and
/// every known code stay the protocol's (`Refusal::parse`); only the code is left open here.
fn unknown_refusal(message: &str) -> Option<FfiError> {
    use ottiri_protocol::startup_params::STARTUP_PARAMETER_REFUSED;
    let at = message.find(STARTUP_PARAMETER_REFUSED)?;
    let rest = message[at + STARTUP_PARAMETER_REFUSED.len()..].strip_prefix(": ")?;
    let mut it = serde_json::Deserializer::from_str(rest).into_iter::<String>();
    let entry = it.next()?.ok()?;
    let rest = rest[it.byte_offset()..].strip_prefix(": ")?;
    let (code, reason) = rest.split_once(": ")?;
    let well_formed =
        !code.is_empty() && code.chars().all(|c| c.is_ascii_alphanumeric()) && !reason.is_empty();
    well_formed.then(|| FfiError::ParameterRefused {
        entry,
        code: code.to_string(),
        reason: reason.to_string(),
    })
}

/// The start of the Daemon's answer to a Relaunch that started the new process but could
/// not save the Terminal list (ottiri-host `relaunch.rs`).
const RELAUNCHED_NOT_SAVED: &str = "relaunched (pid ";

/// The prefix of a Daemon's Mobile-role refusals (ottiri-host `role.rs`).
pub const FORBIDDEN: &str = "forbidden for mobile";
pub use ottiri_protocol::OPEN_INDETERMINATE;

impl From<uniffi::UnexpectedUniFFICallbackError> for FfiError {
    fn from(e: uniffi::UnexpectedUniFFICallbackError) -> Self {
        FfiError::Internal { message: e.reason }
    }
}

impl From<PairError> for FfiError {
    fn from(e: PairError) -> Self {
        FfiError::Pairing {
            code: e.as_code().to_string(),
        }
    }
}

impl From<RingError> for FfiError {
    fn from(e: RingError) -> Self {
        match e {
            RingError::Relay { code, detail } => FfiError::Relay {
                code: code.as_str().to_string(),
                detail,
            },
            RingError::Connect(message) => FfiError::Connect { message },
            RingError::Timeout => FfiError::Timeout,
            other => FfiError::internal(other),
        }
    }
}

impl From<SessionError> for FfiError {
    fn from(e: SessionError) -> Self {
        FfiError::Session {
            kind: session_kind(&e).to_string(),
        }
    }
}

pub(crate) fn session_kind(e: &SessionError) -> &'static str {
    match e {
        SessionError::Detached => "detached",
        SessionError::Cancelled => "cancelled",
        SessionError::NotMember => "not_member",
        SessionError::Refused(_) => "refused",
        SessionError::Timeout => "timeout",
        SessionError::Noise(_) => "noise",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ottiri_protocol::startup_params::{Refusal, RefusalCode};

    fn d(m: &str) -> FfiError {
        FfiError::Daemon { message: m.into() }
    }

    #[test]
    fn refusal_parses() {
        // An entry with a quote and a backslash survives the JSON string.
        let r = Refusal::new(r#"--x "a\b""#, RefusalCode::Managed, "sets --resume");
        let e = refusal(d(&r.to_string()));
        assert_eq!(
            e,
            FfiError::ParameterRefused {
                entry: r#"--x "a\b""#.into(),
                code: "managed".into(),
                reason: "sets --resume".into(),
            }
        );
        assert!(!e.is_indeterminate());
        assert!(!e.is_forbidden());
        // A credential refusal names only the option: kept as the Daemon wrote it.
        let r = Refusal::new("--api-key …", RefusalCode::Secret, "takes a credential");
        assert_eq!(
            refusal(d(&r.to_string())),
            FfiError::ParameterRefused {
                entry: "--api-key …".into(),
                code: "secret".into(),
                reason: "takes a credential".into(),
            }
        );
        // Behind other text, as a failed restart reports it.
        let r = Refusal::new("--a", RefusalCode::Shell, "x: y");
        assert!(matches!(
            refusal(d(&format!("restart failed: {r}"))),
            FfiError::ParameterRefused { code, reason, .. } if code == "shell" && reason == "x: y"
        ));
        // A code this pin does not know: kept, with the Daemon's English reason.
        assert_eq!(
            refusal(d(
                r#"startup parameter refused: "--x": futureCode: is not allowed yet"#
            )),
            FfiError::ParameterRefused {
                entry: "--x".into(),
                code: "futureCode".into(),
                reason: "is not allowed yet".into(),
            }
        );
        // Not a refusal, a malformed entry, no reason: stays a Daemon error.
        for m in [
            "unknown terminal",
            "startup parameter refused: x: managed: r",
            r#"startup parameter refused: "x": bogus"#,
            r#"startup parameter refused: "x": : r"#,
        ] {
            assert_eq!(refusal(d(m)), d(m));
        }
        // Other errors pass through.
        assert_eq!(refusal(FfiError::HostOffline), FfiError::HostOffline);
    }

    #[test]
    fn relaunched_but_not_saved_is_indeterminate() {
        let e = refusal(d(
            "relaunched (pid 42), but the terminal list is not confirmed saved: disk full",
        ));
        assert_eq!(
            e,
            FfiError::Indeterminate {
                reason: "not-durable".into()
            }
        );
        assert!(e.is_indeterminate());
    }
}

#[cfg(test)]
#[path = "error_properties.rs"]
mod properties;
