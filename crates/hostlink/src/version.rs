//! What a Host's `hello` means for this Desktop (ADR-0002): usable, or unusable until one side
//! is updated.

use crate::status::IncompatibleReason;
use ottiri_protocol::msg::{Hello, ProtocolRange};
use ottiri_protocol::negotiate::{negotiate, Older};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Classified {
    /// The protocol version both sides speak.
    Compatible(u32),
    Incompatible {
        reason: IncompatibleReason,
        message: String,
    },
}

pub fn incompatible_message(ours: ProtocolRange, hello: &Hello) -> String {
    format!(
        "no common protocol version: this Desktop speaks {ours}, ottirid {} on the host speaks {}",
        hello.version, hello.protocol
    )
}

pub fn classify(ours: ProtocolRange, hello: &Hello) -> Classified {
    match negotiate(ours, hello.protocol) {
        Ok(negotiated) => Classified::Compatible(negotiated),
        Err(m) => Classified::Incompatible {
            reason: match m.older() {
                Older::Theirs => IncompatibleReason::DaemonOlder,
                Older::Ours => IncompatibleReason::DaemonNewer,
            },
            message: incompatible_message(ours, hello),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hello(min: u32, max: u32) -> Hello {
        Hello {
            protocol: ProtocolRange { min, max },
            version: "0.2.0".into(),
            capabilities: vec![],
            build: None,
        }
    }

    #[test]
    fn classify_by_protocol() {
        let r = |min, max| ProtocolRange { min, max };
        assert_eq!(classify(r(1, 3), &hello(2, 4)), Classified::Compatible(3));
        let Classified::Incompatible { reason, message } = classify(r(2, 3), &hello(1, 1)) else {
            panic!("compatible")
        };
        assert_eq!(reason, IncompatibleReason::DaemonOlder);
        assert!(
            message.contains("1..1") && message.contains("2..3"),
            "{message}"
        );
        assert!(matches!(
            classify(r(1, 1), &hello(2, 3)),
            Classified::Incompatible {
                reason: IncompatibleReason::DaemonNewer,
                ..
            }
        ));
    }
}
