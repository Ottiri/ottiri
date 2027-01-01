//! Properties of the check before each write that fixed bugs left behind.

use super::super::peer_serve::PeerSession;
use super::super::property_kit::{agent, bench, few, host, id, join, list, there};
use super::*;
use ottiri_protocol::agent_control::{Grantor, InboundLink, TerminalRights};
use ottiri_protocol::peer::ControlRecord;
use proptest::prelude::*;

fn link(holder: TerminalRef, answer_prompts: bool) -> InboundLink {
    InboundLink {
        holder,
        answer_prompts,
        by: Grantor::Desktop,
        at_ms: 0,
        rev: 1,
        write: None,
        control: None,
    }
}

proptest! {
    #![proptest_config(few(128))]
    /// Bug: a message that waited in line was typed after its sender had lost the right to it:
    /// after a Peer's session had ended, its computer had left the Ring, the sender had been
    /// closed or started again, or the target had. Each write is checked against the rights of
    /// that moment, and Control alone never answers a Permission Prompt.
    #[test]
    fn a_write_goes_through_only_with_the_right_of_that_moment(
        held in prop::option::of(any::<bool>()),
        (control, answer, peer) in any::<(bool, bool, bool)>(),
        (cut, member, closing, old_run, relaunched) in (
            prop::bool::weighted(0.2), prop::bool::weighted(0.8), prop::bool::weighted(0.2),
            prop::bool::weighted(0.2), prop::bool::weighted(0.2),
        ),
    ) {
        let b = bench();
        join(&b.d, if member { &[1] } else { &[2] });
        let target = list(&b.d, id(0), agent("claude", None));
        let sender = list(&b.d, id(1), agent("claude", None));
        let from = if peer { there(1, 1) } else { TerminalRef::local(id(1)) };
        let session = PeerSession(Arc::default());
        target.set_rights(TerminalRights {
            inbound: held.map(|a| link(from.clone(), a)).into_iter().collect(),
            ..Default::default()
        });
        sender.set_rights(TerminalRights { control, ..Default::default() });
        if control && peer {
            b.d.reg.lock().unwrap().peer.control.push(super::super::peer_rights::ForeignControl {
                holder: from.clone(),
                record: ControlRecord { active: Some(1), removed: 0 },
                by: Grantor::Desktop,
                at_ms: 0,
            });
        }
        sender.set_close_intent(closing);
        let check = WriteCheck {
            target: id(0),
            target_run: target.run,
            sender: if peer {
                Sender::Peer(from, session.clone(), None, Uuid::nil())
            } else {
                Sender::Local(id(1), sender.run + u64::from(old_run))
            },
            answer,
            reply: None,
            between: None,
        };
        if cut {
            session.0.cut();
        }
        if relaunched {
            list(&b.d, id(0), agent("claude", None));
        }
        let fence = &b.d.agent_ops.fence;
        let now = {
            let reg = b.d.reg.lock().unwrap();
            check.resolve(fence, &reg)
        };
        let on = b.d.reg.lock().unwrap().terminals[&id(0)].clone();
        let right = held == Some(true) || (!answer && (held.is_some() || control));
        let alive = if peer { !cut && member } else { !closing && !old_run };
        prop_assert_eq!(check.allows(fence, &now, &on), Ok(right && alive && !relaunched));
        // The Terminal of before is no longer the one listed.
        prop_assert_eq!(check.allows(fence, &now, &target), Ok(right && alive && !relaunched));
        prop_assert_eq!(check.enter_session().is_err(), peer && cut);
        // A change after the records were read: read them again.
        drop(fence.change());
        prop_assert_eq!(check.allows(fence, &now, &on), Err(FENCE_MOVED));
        prop_assert!(host(1) != host(2));
    }
}
