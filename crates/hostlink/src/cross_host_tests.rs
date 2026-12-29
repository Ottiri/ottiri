//! The sequences of [`super::CrossHost`] against fake Daemons that apply the protocol's own
//! rules (`Revision::check` for conditional writes, `ControlRecord::apply` for Control
//! across Hosts, the cleanup of Links given under a removed generation, membership for a
//! `set`), with faults injected per Host and operation. The fakes publish no lists: the
//! only reads are authoritative ones ([`HostPort::read_rights`], `ring.control list`).

use super::*;
use ottiri_protocol::agent_control::{Grantor, Link, RemovedLink, RequestedRight, RightRequest};
use ottiri_protocol::peer::{ControlHolder, ControlRecord, WriteCheck};
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, Debug)]
enum Fault {
    /// Refused with this code; nothing applied (a failed save is `failed`).
    Refuse(&'static str),
    /// Applied, then the answer was lost.
    LoseAnswer,
    /// Something else happens on the Ring first (another Desktop's change), then the call
    /// goes through as usual.
    Before(fn(&Ring)),
}

#[derive(Default)]
struct Daemon {
    key: String,
    online: bool,
    peer: bool,
    terminals: BTreeMap<Uuid, TerminalRights>,
    control: BTreeMap<String, ControlRecord>,
    /// The Host keys this Daemon counts as Ring members (`None`: every key).
    members: Option<Vec<String>>,
    /// What it keeps of its own Terminals' Control across Hosts (`heldControl`): the
    /// generation it issued, the highest removed, the removals it owes.
    held: BTreeMap<Uuid, HeldControl>,
    /// An older Daemon: its read has no `heldControl`.
    no_debt: bool,
    /// Its authoritative read fails (no answer).
    unreadable: bool,
    /// Every call takes this long.
    delay: Duration,
}

#[derive(Default)]
struct Ring {
    daemons: Mutex<BTreeMap<String, Daemon>>,
    faults: Mutex<VecDeque<(String, &'static str, Fault)>>,
    /// (host, op, write id) of every write that reached a Daemon.
    log: Mutex<Vec<(String, String, Option<Uuid>)>>,
    /// Calls that a slow Daemon holds up now, and the most there were at once.
    at_once: (AtomicUsize, AtomicUsize),
}

fn op_name(c: &RightsChange) -> &'static str {
    match c {
        RightsChange::LinkAdd { .. } => "link-add",
        RightsChange::LinkSetAnswer { .. } => "link-set-answer",
        RightsChange::LinkRemove { .. } => "link-remove",
        RightsChange::Control { .. } => "control",
        RightsChange::Grant { .. } => "grant",
        RightsChange::Decline { .. } => "decline",
        RightsChange::InboundAdd { .. } => "inbound-add",
        RightsChange::InboundSetAnswer { .. } => "inbound-set-answer",
        RightsChange::InboundRemove { .. } => "inbound-remove",
        RightsChange::GrantGiven { .. } => "grant-given",
    }
}

fn write_of(c: &RightsChange) -> Option<Uuid> {
    match c {
        RightsChange::InboundAdd { write, .. }
        | RightsChange::InboundSetAnswer { write, .. }
        | RightsChange::InboundRemove { write, .. } => Some(write.id),
        _ => None,
    }
}

fn e(code: &str) -> RightsError {
    rerr(code, code)
}

fn tombstone(r: &mut TerminalRights, holder: &TerminalRef, next: Revision) {
    r.inbound.retain(|l| &l.holder != holder);
    r.removed.retain(|t| &t.holder != holder);
    r.removed.push(RemovedLink {
        holder: holder.clone(),
        rev: next.rev,
        write: next.write,
    });
}

/// G's and H's rules for a Desktop's `term.rights` (as `ottirid` applies them).
fn apply(r: &mut TerminalRights, c: &RightsChange) -> Result<(), RightsError> {
    match c {
        RightsChange::InboundAdd {
            holder,
            answer_prompts,
            write,
        } => match slot_of(r, holder).rev.check(write) {
            WriteCheck::Unchanged => Ok(()),
            WriteCheck::Conflict => Err(e("conflict")),
            WriteCheck::Apply(_) if r.inbound.iter().any(|l| &l.holder == holder) => {
                Err(e("conflict"))
            }
            WriteCheck::Apply(next) => {
                r.removed.retain(|t| &t.holder != holder);
                r.inbound.push(InboundLink {
                    holder: holder.clone(),
                    answer_prompts: *answer_prompts,
                    by: Grantor::Desktop,
                    at_ms: 1,
                    rev: next.rev,
                    write: next.write,
                    control: None,
                });
                Ok(())
            }
        },
        RightsChange::InboundSetAnswer {
            holder,
            answer_prompts,
            write,
        } => match slot_of(r, holder).rev.check(write) {
            WriteCheck::Unchanged => Ok(()),
            WriteCheck::Conflict => Err(e("conflict")),
            WriteCheck::Apply(next) => {
                let Some(l) = r.inbound.iter_mut().find(|l| &l.holder == holder) else {
                    return Err(e("conflict"));
                };
                l.answer_prompts = *answer_prompts;
                l.rev = next.rev;
                l.write = next.write;
                Ok(())
            }
        },
        RightsChange::InboundRemove { holder, write } => {
            match slot_of(r, holder).rev.check(write) {
                WriteCheck::Unchanged => Ok(()),
                WriteCheck::Conflict => Err(e("conflict")),
                // No Link there: the tombstone alone, a fence.
                WriteCheck::Apply(next) => {
                    tombstone(r, holder, next);
                    Ok(())
                }
            }
        }
        RightsChange::LinkAdd {
            target,
            answer_prompts,
        } => {
            if r.links.iter().any(|l| &l.target == target) {
                return Err(e("already_held"));
            }
            r.links.push(Link {
                target: target.clone(),
                answer_prompts: *answer_prompts,
                by: Grantor::Desktop,
                at_ms: 1,
            });
            Ok(())
        }
        RightsChange::LinkSetAnswer {
            target,
            answer_prompts,
        } => {
            let l = r
                .links
                .iter_mut()
                .find(|l| &l.target == target)
                .ok_or_else(|| e("not_found"))?;
            l.answer_prompts = *answer_prompts;
            Ok(())
        }
        RightsChange::LinkRemove { target } => {
            let n = r.links.len();
            r.links.retain(|l| &l.target != target);
            if r.links.len() == n {
                return Err(e("not_found"));
            }
            Ok(())
        }
        RightsChange::Control { on } => {
            r.control = *on;
            Ok(())
        }
        RightsChange::Grant {
            request, target, ..
        } => {
            let n = r.requests.len();
            r.requests.retain(|q| &q.id != request);
            if r.requests.len() == n {
                return Err(e("not_found"));
            }
            if target.is_none() {
                r.control = true;
            }
            Ok(())
        }
        RightsChange::GrantGiven { request, .. } => {
            let n = r.requests.len();
            r.requests.retain(|q| &q.id != request);
            if r.requests.len() == n {
                return Err(e("not_found"));
            }
            Ok(())
        }
        RightsChange::Decline { .. } => Err(e("bad_request")),
    }
}

impl Ring {
    fn new(hosts: &[&str]) -> Arc<Ring> {
        let ring = Ring::default();
        for h in hosts {
            ring.daemons.lock().unwrap().insert(
                h.to_string(),
                Daemon {
                    key: format!("key-{h}"),
                    online: true,
                    peer: true,
                    ..Default::default()
                },
            );
        }
        Arc::new(ring)
    }
    fn with<R>(&self, host: &str, f: impl FnOnce(&mut Daemon) -> R) -> R {
        f(self.daemons.lock().unwrap().get_mut(host).unwrap())
    }
    fn add_terminal(&self, host: &str, t: Uuid) {
        self.with(host, |d| d.terminals.insert(t, TerminalRights::default()));
    }
    fn rights(&self, host: &str, t: Uuid) -> TerminalRights {
        self.with(host, |d| d.terminals[&t].clone())
    }
    fn set_online(&self, host: &str, online: bool) {
        self.with(host, |d| d.online = online);
    }
    fn fault(&self, host: &str, op: &'static str, f: Fault) {
        self.faults
            .lock()
            .unwrap()
            .push_back((host.to_string(), op, f));
    }
    fn take_fault(&self, host: &str, op: &str) -> Option<Fault> {
        let mut q = self.faults.lock().unwrap();
        let i = q.iter().position(|(h, o, _)| h == host && *o == op)?;
        q.remove(i).map(|(_, _, f)| f)
    }
    fn writes(&self) -> Vec<(String, String, Option<Uuid>)> {
        self.log.lock().unwrap().clone()
    }
    /// Every write, `ring.control list` left out.
    fn ops(&self) -> Vec<String> {
        self.writes()
            .into_iter()
            .filter(|(_, o, _)| o != "control-list")
            .map(|(h, o, _)| format!("{h}:{o}"))
            .collect()
    }
    fn record(&self, host: &str, holder: &TerminalRef) -> ControlRecord {
        self.with(host, |d| {
            d.control
                .get(&holder_key(holder))
                .cloned()
                .unwrap_or_default()
        })
    }
    fn give_control(&self, host: &str, holder: &TerminalRef, record: ControlRecord) {
        self.with(host, |d| d.control.insert(holder_key(holder), record));
    }
    fn held(&self, host: &str, t: Uuid) -> HeldControl {
        self.with(host, |d| d.held.get(&t).cloned().unwrap_or_default())
    }
    fn delay(&self, id: &str) {
        let d = self.with(id, |d| d.delay);
        if !d.is_zero() {
            let now = self.at_once.0.fetch_add(1, SeqCst) + 1;
            self.at_once.1.fetch_max(now, SeqCst);
            std::thread::sleep(d);
            self.at_once.0.fetch_sub(1, SeqCst);
        }
    }
}

impl HostPort for Arc<Ring> {
    fn hosts(&self) -> Vec<PortHost> {
        self.daemons
            .lock()
            .unwrap()
            .iter()
            .map(|(id, d)| PortHost {
                id: id.clone(),
                key: d.key.clone(),
                name: format!("Host {id}"),
            })
            .collect()
    }
    fn ready(&self, id: &str) -> Result<(), RightsError> {
        self.with(id, |d| {
            if !d.online {
                Err(e("offline"))
            } else if !d.peer {
                Err(e("update-needed"))
            } else {
                Ok(())
            }
        })
    }
    fn read_rights(&self, id: &str, terminal: Uuid) -> Result<Option<RightsRead>, RightsError> {
        self.ready(id)?;
        self.delay(id);
        self.with(id, |d| {
            if d.unreadable {
                return Err(e("timeout"));
            }
            Ok(d.terminals.get(&terminal).map(|r| RightsRead {
                rights: r.clone(),
                held: (!d.no_debt).then(|| {
                    let mut c = d.held.get(&terminal).cloned().unwrap_or_default();
                    c.on = r.control;
                    c
                }),
            }))
        })
    }
    fn term_rights(
        &self,
        id: &str,
        terminal: Uuid,
        change: RightsChange,
    ) -> Result<TerminalRights, RightsError> {
        self.ready(id)?;
        self.delay(id);
        let op = op_name(&change);
        self.log
            .lock()
            .unwrap()
            .push((id.to_string(), op.to_string(), write_of(&change)));
        let fault = self.take_fault(id, op);
        if let Some(Fault::Refuse(code)) = fault {
            return Err(e(code));
        }
        if let Some(Fault::Before(f)) = fault {
            f(self);
        }
        let others: Vec<String> = self
            .hosts()
            .into_iter()
            .filter(|h| h.id != id)
            .map(|h| h.key)
            .collect();
        let r = self.with(id, |d| {
            let r = d
                .terminals
                .get_mut(&terminal)
                .ok_or_else(|| e("unknown_terminal"))?;
            let was = r.control;
            apply(r, &change)?;
            let now = r.control;
            // H's own rules for Control across Hosts: on issues a generation above every one
            // issued or removed; off owes the removal of the one in force to every other Host.
            let c = d.held.entry(terminal).or_default();
            if now && !was {
                c.generation = c.generation.max(c.removed_generation) + 1;
            } else if was && !now {
                c.removed_generation = c.generation;
                let members = d.members.clone();
                let c = d.held.entry(terminal).or_default();
                for k in others
                    .iter()
                    .filter(|k| members.as_ref().is_none_or(|m| m.contains(k)))
                {
                    c.owed.retain(|o| &o.host != k);
                    c.owed.push(OwedRemoval {
                        host: k.clone(),
                        generation: c.generation,
                    });
                }
            }
            Ok(r.clone())
        });
        match fault {
            Some(Fault::LoseAnswer) => Err(e("indeterminate")),
            _ => r,
        }
    }
    fn control_removed(
        &self,
        id: &str,
        terminal: Uuid,
        host: &str,
        generation: u64,
    ) -> Result<bool, RightsError> {
        self.ready(id)?;
        self.log
            .lock()
            .unwrap()
            .push((id.to_string(), "control-removed".into(), None));
        if let Some(Fault::Refuse(code)) = self.take_fault(id, "control-removed") {
            return Err(e(code));
        }
        Ok(self.with(id, |d| {
            let Some(c) = d.held.get_mut(&terminal) else {
                return false;
            };
            let n = c.owed.len();
            c.owed
                .retain(|o| !(o.host == host && o.generation <= generation));
            c.owed.len() < n
        }))
    }
    /// H's rules for `term.control.sent`: Control on at exactly that generation, and `host`
    /// a member it counts (`members`; `None`: every key).
    fn control_sent(
        &self,
        id: &str,
        terminal: Uuid,
        host: &str,
        generation: u64,
    ) -> Result<(), RightsError> {
        self.ready(id)?;
        self.log
            .lock()
            .unwrap()
            .push((id.to_string(), "control-sent".into(), None));
        match self.take_fault(id, "control-sent") {
            Some(Fault::Refuse(code)) => return Err(e(code)),
            Some(Fault::Before(f)) => f(self),
            _ => {}
        }
        self.with(id, |d| {
            if d.members
                .as_ref()
                .is_some_and(|m| !m.iter().any(|k| k == host))
            {
                return Err(e("unknown_host"));
            }
            let on = d
                .terminals
                .get(&terminal)
                .ok_or_else(|| e("unknown_terminal"))?
                .control;
            let issued = d.held.get(&terminal).map_or(0, |c| c.generation);
            if !on || generation == 0 || issued != generation {
                return Err(e("conflict"));
            }
            Ok(())
        })
    }
    fn terminals(&self, id: &str) -> Vec<Uuid> {
        self.with(id, |d| d.terminals.keys().copied().collect())
    }
    fn ring_control(&self, id: &str, change: ControlChange) -> Result<Value, RightsError> {
        self.ready(id)?;
        self.delay(id);
        let op = match &change {
            ControlChange::Set { .. } => "control-set",
            ControlChange::Remove { .. } => "control-remove",
            ControlChange::List => "control-list",
        };
        self.log
            .lock()
            .unwrap()
            .push((id.to_string(), op.to_string(), None));
        let fault = self.take_fault(id, op);
        if let Some(Fault::Refuse(code)) = fault {
            return Err(e(code));
        }
        let v = self.with(id, |d| match &change {
            ControlChange::List => {
                let entry = |k: &String, g: u64, on: bool| {
                    let (host, t) = k.split_once('/').unwrap();
                    ControlHolder {
                        holder: TerminalRef {
                            host: Some(host.to_string()),
                            terminal: t.parse().unwrap(),
                        },
                        generation: g,
                        by: Grantor::Desktop,
                        at_ms: 1,
                        on,
                        closed: g == u64::MAX,
                    }
                };
                Ok(serde_json::to_value(ControlHolders {
                    holders: d
                        .control
                        .iter()
                        .filter_map(|(k, r)| r.active.map(|g| entry(k, g, true)))
                        .collect(),
                    removed: d
                        .control
                        .iter()
                        .filter(|(_, r)| r.active.is_none() && r.removed > 0)
                        .map(|(k, r)| entry(k, r.removed, false))
                        .collect(),
                })
                .unwrap())
            }
            ControlChange::Set { holder, .. } | ControlChange::Remove { holder, .. } => {
                let host = holder.host.clone().unwrap_or_default();
                if matches!(change, ControlChange::Set { .. })
                    && d.members.as_ref().is_some_and(|m| !m.contains(&host))
                {
                    return Err(e("unknown_host"));
                }
                let rec = d.control.entry(holder_key(holder)).or_default();
                let step = rec.apply(&change);
                let current = rec.active.map(|generation| ControlHolder {
                    holder: holder.clone(),
                    generation,
                    by: Grantor::Desktop,
                    at_ms: 1,
                    on: true,
                    closed: false,
                });
                // The cleanup: Links the holder gave under a removed generation go.
                if let Some(upto) = step.cleanup {
                    for r in d.terminals.values_mut() {
                        let gone: Vec<InboundLink> = r
                            .inbound
                            .iter()
                            .filter(|l| !ottiri_protocol::peer::survives_cleanup(l, holder, upto))
                            .cloned()
                            .collect();
                        for l in gone {
                            let next = Revision {
                                rev: l.rev + 1,
                                write: None,
                            };
                            tombstone(r, &l.holder, next);
                        }
                    }
                }
                Ok(serde_json::to_value(ControlAnswer {
                    outcome: step.outcome,
                    current,
                })
                .unwrap())
            }
        })?;
        match fault {
            Some(Fault::LoseAnswer) => Err(e("indeterminate")),
            _ => Ok(v),
        }
    }
}

/// Control on or off on the holder's Host by someone else (a Mobile, another Desktop's
/// first step): H's own rules apply.
fn person_on_holder(ring: &Arc<Ring>, host: &str, t: Uuid, on: bool) {
    ring.term_rights(host, t, RightsChange::Control { on })
        .unwrap();
}

fn holder_key(h: &TerminalRef) -> String {
    format!("{}/{}", h.host.as_deref().unwrap_or(""), h.terminal)
}

const NOW: u64 = 1_000_000;

fn cross(ring: &Arc<Ring>) -> CrossHost<Arc<Ring>> {
    CrossHost::with_clock(ring.clone(), Store::memory(), || NOW)
}

struct Two {
    ring: Arc<Ring>,
    t1: Uuid,
    t2: Uuid,
    ends: LinkEnds,
}

fn two() -> Two {
    let ring = Ring::new(&["g", "h"]);
    let (t1, t2) = (Uuid::from_u128(1), Uuid::from_u128(2));
    ring.add_terminal("h", t1);
    ring.add_terminal("g", t2);
    Two {
        ring,
        t1,
        t2,
        ends: LinkEnds {
            holder_host: "h".into(),
            holder: t1,
            target_host: "g".into(),
            target: t2,
        },
    }
}

fn holder(t1: Uuid) -> TerminalRef {
    TerminalRef {
        host: Some("key-h".into()),
        terminal: t1,
    }
}
fn target(t2: Uuid) -> TerminalRef {
    TerminalRef {
        host: Some("key-g".into()),
        terminal: t2,
    }
}

const ADD: LinkChange = LinkChange::Add {
    answer_prompts: false,
    request: None,
    rev: None,
};

fn remove(rev: u64) -> LinkChange {
    LinkChange::Remove { rev: Some(rev) }
}
fn set_answer(answer_prompts: bool, rev: u64) -> LinkChange {
    LinkChange::SetAnswer {
        answer_prompts,
        rev: Some(rev),
    }
}

// ── Links ──

#[test]
fn holder_refusal_rolls_the_target_back_with_the_revision_it_made() {
    let s = two();
    s.ring
        .fault("h", "link-add", Fault::Refuse("limit_reached"));
    let err = cross(&s.ring).link(&s.ends, ADD).unwrap_err();
    assert_eq!(err.code, "limit_reached");
    assert_eq!(
        s.ring.ops(),
        ["g:inbound-add", "h:link-add", "g:inbound-remove"]
    );
    let g = s.ring.rights("g", s.t2);
    assert!(g.inbound.is_empty());
    // The tombstone keeps the slot's revision: a delayed old add would conflict.
    assert_eq!(g.removed[0].rev, 2);
    assert!(s.ring.rights("h", s.t1).links.is_empty());
}

#[test]
fn rollback_that_fails_reports_half_linked() {
    let s = two();
    s.ring
        .fault("h", "link-add", Fault::Refuse("limit_reached"));
    s.ring.fault("g", "inbound-remove", Fault::Refuse("failed"));
    let err = cross(&s.ring).link(&s.ends, ADD).unwrap_err();
    assert_eq!(err.code, HALF_LINKED, "{err:?}");
    // G still has it, H does not: the dialog shows it half-linked with Remove.
    assert_eq!(s.ring.rights("g", s.t2).inbound.len(), 1);
    assert!(s.ring.rights("h", s.t1).links.is_empty());
    // Remove cleans it (G's record, H's absent copy is fine).
    cross(&s.ring).link(&s.ends, remove(1)).unwrap();
    assert!(s.ring.rights("g", s.t2).inbound.is_empty());
}

#[test]
fn lost_answer_is_sent_again_with_the_same_write() {
    let s = two();
    s.ring.fault("g", "inbound-add", Fault::LoseAnswer);
    cross(&s.ring).link(&s.ends, ADD).unwrap();
    let w = s.ring.writes();
    assert_eq!(
        s.ring.ops(),
        ["g:inbound-add", "g:inbound-add", "h:link-add"]
    );
    assert_eq!(w[0].2, w[1].2, "the retry carries the same write id");
    let g = s.ring.rights("g", s.t2);
    assert_eq!((g.inbound.len(), g.inbound[0].rev), (1, 1));
}

#[test]
fn unknown_outcome_is_settled_by_one_authoritative_read() {
    let s = two();
    // Landed, answer lost; the retries never reach G; G's read shows our write id.
    s.ring.fault("g", "inbound-add", Fault::LoseAnswer);
    s.ring
        .fault("g", "inbound-add", Fault::Refuse("indeterminate"));
    s.ring.fault("g", "inbound-add", Fault::Refuse("timeout"));
    cross(&s.ring).link(&s.ends, ADD).unwrap();
    assert_eq!(s.ring.rights("h", s.t1).links.len(), 1);

    // Not landed, answers lost every time: not confirmed, H untouched.
    let s = two();
    for _ in 0..WRITE_TRIES {
        s.ring.fault("g", "inbound-add", Fault::Refuse("timeout"));
    }
    let err = cross(&s.ring).link(&s.ends, ADD).unwrap_err();
    assert_eq!(err.code, "indeterminate");
    assert!(s.ring.rights("h", s.t1).links.is_empty());
    assert!(s.ring.rights("g", s.t2).inbound.is_empty());

    // G cannot be read: nothing is written on a guess.
    let s = two();
    s.ring.with("g", |d| d.unreadable = true);
    assert!(cross(&s.ring).link(&s.ends, ADD).is_err());
    assert!(s.ring.ops().is_empty());
}

#[test]
fn a_lost_answer_never_takes_someone_elses_grant_for_ours() {
    let s = two();
    // Our add never lands; meanwhile another Desktop gives the same Link (revision 1).
    s.ring.fault("g", "inbound-add", Fault::Refuse("timeout"));
    let other = Uuid::new_v4();
    s.ring.fault("g", "inbound-add", Fault::Refuse("timeout"));
    s.ring.with("g", |d| {
        let r = d.terminals.get_mut(&s.t2).unwrap();
        apply(
            r,
            &RightsChange::InboundAdd {
                holder: holder(s.t1),
                answer_prompts: false,
                write: PeerWrite {
                    id: other,
                    expect: 0,
                },
            },
        )
        .unwrap();
    });
    // The read before the write already shows it: a plain Add is refused.
    assert_eq!(
        cross(&s.ring).link(&s.ends, ADD).unwrap_err().code,
        "already_held"
    );

    // The other grant lands between our read and our lost write.
    let s = two();
    struct Race(Arc<Ring>, Uuid, Uuid);
    impl HostPort for Race {
        fn hosts(&self) -> Vec<PortHost> {
            self.0.hosts()
        }
        fn ready(&self, id: &str) -> Result<(), RightsError> {
            self.0.ready(id)
        }
        fn read_rights(&self, id: &str, t: Uuid) -> Result<Option<RightsRead>, RightsError> {
            self.0.read_rights(id, t)
        }
        fn term_rights(
            &self,
            id: &str,
            t: Uuid,
            change: RightsChange,
        ) -> Result<TerminalRights, RightsError> {
            if matches!(change, RightsChange::InboundAdd { .. }) && self.0.writes().is_empty() {
                // Lost on its way; another Desktop's grant lands instead.
                self.0
                    .log
                    .lock()
                    .unwrap()
                    .push((id.into(), "lost".into(), None));
                let (t1, t2) = (self.1, self.2);
                self.0.with("g", |d| {
                    apply(
                        d.terminals.get_mut(&t2).unwrap(),
                        &RightsChange::InboundAdd {
                            holder: holder(t1),
                            answer_prompts: true,
                            write: PeerWrite {
                                id: Uuid::new_v4(),
                                expect: 0,
                            },
                        },
                    )
                    .unwrap()
                });
                return Err(e("timeout"));
            }
            self.0.term_rights(id, t, change)
        }
        fn ring_control(&self, id: &str, c: ControlChange) -> Result<Value, RightsError> {
            self.0.ring_control(id, c)
        }
        fn control_removed(
            &self,
            id: &str,
            t: Uuid,
            host: &str,
            generation: u64,
        ) -> Result<bool, RightsError> {
            self.0.control_removed(id, t, host, generation)
        }
        fn control_sent(
            &self,
            id: &str,
            t: Uuid,
            host: &str,
            generation: u64,
        ) -> Result<(), RightsError> {
            self.0.control_sent(id, t, host, generation)
        }
        fn terminals(&self, id: &str) -> Vec<Uuid> {
            self.0.terminals(id)
        }
    }
    let x = CrossHost::with_clock(Race(s.ring.clone(), s.t1, s.t2), Store::memory(), || NOW);
    let err = x.link(&s.ends, ADD).unwrap_err();
    assert_eq!(err.code, "conflict", "{err:?}");
    // The other grant stands, nothing was rolled back, H was not touched.
    let g = s.ring.rights("g", s.t2);
    assert_eq!((g.inbound.len(), g.inbound[0].answer_prompts), (1, true));
    assert!(!s
        .ring
        .ops()
        .iter()
        .any(|o| o.contains("remove") || o.starts_with("h:")));
}

#[test]
fn offline_or_old_host_is_refused_before_any_write() {
    let s = two();
    s.ring.set_online("g", false);
    assert_eq!(
        cross(&s.ring).link(&s.ends, ADD).unwrap_err().code,
        "offline"
    );
    s.ring.set_online("g", true);
    s.ring.set_online("h", false);
    assert_eq!(
        cross(&s.ring).link(&s.ends, ADD).unwrap_err().code,
        "offline"
    );
    s.ring.set_online("h", true);
    s.ring.with("g", |d| d.peer = false);
    assert_eq!(
        cross(&s.ring).link(&s.ends, ADD).unwrap_err().code,
        "update-needed"
    );
    assert!(s.ring.writes().is_empty(), "{:?}", s.ring.writes());
}

#[test]
fn a_revision_the_person_did_not_see_is_refused_before_any_write() {
    let s = two();
    // Another Desktop gave and removed the Link after this dialog showed revision 0.
    s.ring.with("g", |d| {
        d.terminals
            .get_mut(&s.t2)
            .unwrap()
            .removed
            .push(RemovedLink {
                holder: holder(s.t1),
                rev: 2,
                write: Some(Uuid::new_v4()),
            })
    });
    let seen0 = LinkChange::Add {
        answer_prompts: false,
        request: None,
        rev: Some(0),
    };
    let err = cross(&s.ring).link(&s.ends, seen0).unwrap_err();
    assert_eq!(err.code, "conflict");
    assert!(s.ring.ops().is_empty());
    // With what G shows now it goes through.
    let seen2 = LinkChange::Add {
        answer_prompts: false,
        request: None,
        rev: Some(2),
    };
    cross(&s.ring).link(&s.ends, seen2).unwrap();
    assert_eq!(s.ring.rights("g", s.t2).inbound[0].rev, 3);
}

#[test]
fn answer_prompts_on_is_undone_on_the_target_when_the_holder_refuses() {
    let s = two();
    let x = cross(&s.ring);
    x.link(&s.ends, ADD).unwrap();
    s.ring
        .fault("h", "link-set-answer", Fault::Refuse("failed"));
    let err = x.link(&s.ends, set_answer(true, 1)).unwrap_err();
    assert_eq!(err.code, "failed");
    let g = s.ring.rights("g", s.t2);
    assert!(!g.inbound[0].answer_prompts);
    assert_eq!(g.inbound[0].rev, 3, "set, then set back: two writes");
    // A change named against a revision that moved is refused.
    assert_eq!(
        x.link(&s.ends, set_answer(true, 1)).unwrap_err().code,
        "conflict"
    );
    // Turning it off stands on G even when H misses its copy.
    x.link(&s.ends, set_answer(true, 3)).unwrap();
    s.ring
        .fault("h", "link-set-answer", Fault::Refuse("failed"));
    let done = x.link(&s.ends, set_answer(false, 4)).unwrap();
    assert_eq!(done.holder_error.unwrap().code, "failed");
    assert!(!s.ring.rights("g", s.t2).inbound[0].answer_prompts);
}

#[test]
fn remove_writes_the_target_first_and_waits_for_an_offline_target() {
    let s = two();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cross-host.json");
    let x = CrossHost::with_clock(s.ring.clone(), Store::open(path.clone()), || NOW);
    x.link(&s.ends, ADD).unwrap();
    s.ring.set_online("g", false);
    // Without a revision the person saw, nothing can be owed safely.
    assert_eq!(
        x.link(&s.ends, LinkChange::Remove { rev: None })
            .unwrap_err()
            .code,
        "offline"
    );
    let done = x.link(&s.ends, remove(1)).unwrap();
    assert!(done.pending);
    // G's Link stays valid until G takes the removal; the removal is on disk.
    assert_eq!(s.ring.rights("g", s.t2).inbound.len(), 1);
    assert!(std::fs::read_to_string(&path).unwrap().contains("removals"));
    assert_eq!(x.view().removals.len(), 1);
    assert_eq!(x.view().removals[0].target_name, "Host g");
    drop(x);
    // This Desktop restarts; G comes back.
    s.ring.set_online("g", true);
    let x = CrossHost::with_clock(s.ring.clone(), Store::open(path.clone()), || NOW);
    assert!(x.deliver_pending());
    assert!(s.ring.rights("g", s.t2).inbound.is_empty());
    assert!(s.ring.rights("h", s.t1).links.is_empty());
    assert!(x.view().removals.is_empty());
    assert!(!x.deliver_pending());
}

/// Every Link removed while a target's Host was away is gone once that Host is back, also when
/// several of them share a holder or a target.
#[test]
fn every_link_removed_while_its_target_was_away_goes_when_it_is_back() {
    let s = two();
    let x = cross(&s.ring);
    let (t3, t4) = (Uuid::from_u128(3), Uuid::from_u128(4));
    s.ring.add_terminal("h", t3);
    s.ring.add_terminal("g", t4);
    let links = [(s.t1, s.t2), (t3, s.t2), (s.t1, t4)].map(|(holder, target)| LinkEnds {
        holder,
        target,
        ..s.ends.clone()
    });
    for l in &links {
        x.link(l, ADD).unwrap();
    }
    s.ring.set_online("g", false);
    for l in &links {
        assert!(x.link(l, remove(1)).unwrap().pending);
    }
    s.ring.set_online("g", true);
    x.deliver_pending();
    for (host, t) in [("g", s.t2), ("g", t4)] {
        assert_eq!(s.ring.rights(host, t).inbound, [], "still given on {t}");
    }
    for t in [s.t1, t3] {
        assert_eq!(s.ring.rights("h", t).links, [], "still shown at {t}");
    }
    assert!(x.view().removals.is_empty());
}

#[test]
fn a_failed_removal_stays_owed_and_shown_until_the_target_takes_it() {
    let s = two();
    let x = cross(&s.ring);
    x.link(&s.ends, ADD).unwrap();
    // G cannot save it.
    s.ring.fault("g", "inbound-remove", Fault::Refuse("failed"));
    let done = x.link(&s.ends, remove(1)).unwrap();
    assert!(done.pending);
    assert_eq!(s.ring.rights("g", s.t2).inbound.len(), 1);
    let v = x.view();
    assert_eq!(v.removals.len(), 1);
    assert_eq!(v.removals[0].state, RemovalState::Failed);
    // H keeps its copy too: the Link is still in effect.
    assert_eq!(s.ring.rights("h", s.t1).links.len(), 1);
    // The next round delivers it.
    assert!(x.deliver_pending());
    assert!(s.ring.rights("g", s.t2).inbound.is_empty());
    assert!(x.view().removals.is_empty());
}

#[test]
fn an_owed_removal_never_deletes_a_grant_made_after_it() {
    let s = two();
    let x = cross(&s.ring);
    x.link(&s.ends, ADD).unwrap();
    s.ring.set_online("g", false);
    assert!(x.link(&s.ends, remove(1)).unwrap().pending);
    // While this Desktop could not reach G, another Desktop removed the Link and gave it
    // again (revision 3).
    s.ring.with("g", |d| {
        let r = d.terminals.get_mut(&s.t2).unwrap();
        let h = holder(s.t1);
        for (i, ch) in [
            RightsChange::InboundRemove {
                holder: h.clone(),
                write: PeerWrite {
                    id: Uuid::new_v4(),
                    expect: 1,
                },
            },
            RightsChange::InboundAdd {
                holder: h.clone(),
                answer_prompts: true,
                write: PeerWrite {
                    id: Uuid::new_v4(),
                    expect: 2,
                },
            },
        ]
        .into_iter()
        .enumerate()
        {
            apply(r, &ch).unwrap_or_else(|e| panic!("{i}: {e:?}"));
        }
    });
    s.ring.set_online("g", true);
    x.deliver_pending();
    // The new grant stands; the removal is kept as a conflict for the person to review.
    assert_eq!(s.ring.rights("g", s.t2).inbound[0].rev, 3);
    assert!(!s.ring.ops().contains(&"g:inbound-remove".to_string()));
    let v = x.view();
    assert_eq!(v.removals.len(), 1);
    assert_eq!(v.removals[0].state, RemovalState::Conflict);
    // Once neither Host shows the Link, nothing is left to revoke and the debt goes.
    s.ring.with("g", |d| {
        let r = d.terminals.get_mut(&s.t2).unwrap();
        tombstone(
            r,
            &holder(s.t1),
            Revision {
                rev: 4,
                write: None,
            },
        );
    });
    x.deliver_pending();
    assert_eq!(
        x.view().removals[0].state,
        RemovalState::Conflict,
        "H still has its copy"
    );
    s.ring
        .with("h", |d| d.terminals.get_mut(&s.t1).unwrap().links.clear());
    x.deliver_pending();
    assert!(x.view().removals.is_empty());
    assert!(!s.ring.ops().contains(&"g:inbound-remove".to_string()));
}

/// An Add whose answer was lost has not reached G; the person
/// removes the Link. The empty slot is fenced with a tombstone at the revision read, so the
/// delayed Add cannot land afterwards; a conflict on the fence stays owed and shown.
#[test]
fn a_removal_that_finds_no_link_fences_a_delayed_add() {
    let s = two();
    let x = cross(&s.ring);
    // The lost Add: written at revision 0, still on its way.
    let late = RightsChange::InboundAdd {
        holder: holder(s.t1),
        answer_prompts: false,
        write: PeerWrite {
            id: Uuid::new_v4(),
            expect: 0,
        },
    };
    let done = x.link(&s.ends, remove(0)).unwrap();
    assert!(!done.pending);
    assert!(s.ring.ops().contains(&"g:inbound-remove".to_string()));
    let rights = s.ring.rights("g", s.t2);
    assert_eq!(rights.removed[0].rev, 1);
    assert_eq!(
        s.ring.term_rights("g", s.t2, late).unwrap_err().code,
        "conflict"
    );
    assert!(s.ring.rights("g", s.t2).inbound.is_empty());
    assert!(x.view().removals.is_empty());

    // The fence is not taken (another write landed between the read and it, or the Host went
    // away): owed, and shown as what it is.
    for (code, state) in [
        ("conflict", RemovalState::Conflict),
        ("offline", RemovalState::Pending),
        ("failed", RemovalState::Failed),
    ] {
        let s = two();
        let x = cross(&s.ring);
        s.ring.fault("g", "inbound-remove", Fault::Refuse(code));
        let done = x.link(&s.ends, remove(0)).unwrap();
        assert!(done.pending);
        let v = x.view();
        assert_eq!(v.removals.len(), 1);
        assert_eq!(v.removals[0].state, state, "{code}");
    }
}

#[test]
fn request_with_a_target_on_another_host_is_marked_given_after_the_link() {
    let s = two();
    let req = Uuid::from_u128(77);
    let request = |s: &Two| {
        s.ring.with("h", |d| {
            d.terminals
                .get_mut(&s.t1)
                .unwrap()
                .requests
                .push(RightRequest {
                    id: req,
                    right: RequestedRight::Link {
                        target: Some(target(s.t2)),
                        target_hint: None,
                        answer_prompts: false,
                    },
                    reason: None,
                    at_ms: 1,
                })
        })
    };
    request(&s);
    let give = LinkChange::Add {
        answer_prompts: false,
        request: Some(req),
        rev: None,
    };
    cross(&s.ring).link(&s.ends, give.clone()).unwrap();
    assert_eq!(
        s.ring.ops(),
        ["g:inbound-add", "h:link-add", "h:grant-given"]
    );
    assert!(s.ring.rights("h", s.t1).requests.is_empty());
    assert_eq!(s.ring.rights("g", s.t2).inbound.len(), 1);

    // The Link exists on G (an authoritative read shows it): only the request is marked.
    let s = two();
    let x = cross(&s.ring);
    x.link(&s.ends, ADD).unwrap();
    request(&s);
    let seen = LinkChange::Add {
        answer_prompts: false,
        request: Some(req),
        rev: Some(1),
    };
    x.link(&s.ends, seen).unwrap();
    assert_eq!(
        s.ring.ops(),
        [
            "g:inbound-add",
            "h:link-add",
            "h:link-add",
            "h:link-set-answer",
            "h:grant-given"
        ]
    );
    // G cannot be read: the request is not marked.
    request(&s);
    s.ring.with("g", |d| d.unreadable = true);
    assert!(x.link(&s.ends, give).is_err());
    assert_eq!(s.ring.rights("h", s.t1).requests.len(), 1);
}

/// A request granted onto a Link G has completes only onto the Link its
/// confirmation showed. Another Desktop replaces the Link (same Answer prompts) after the
/// read: the request is not recorded as given; a grant without the revision it showed is
/// refused before anything is written.
#[test]
fn a_grant_onto_an_existing_link_checks_the_revision_it_showed() {
    let s = two();
    let x = cross(&s.ring);
    x.link(&s.ends, ADD).unwrap();
    let req = Uuid::from_u128(77);
    s.ring.with("h", |d| {
        d.terminals
            .get_mut(&s.t1)
            .unwrap()
            .requests
            .push(RightRequest {
                id: req,
                right: RequestedRight::Link {
                    target: Some(target(s.t2)),
                    target_hint: None,
                    answer_prompts: false,
                },
                reason: None,
                at_ms: 1,
            })
    });
    let give = |rev: Option<u64>| LinkChange::Add {
        answer_prompts: false,
        request: Some(req),
        rev,
    };
    assert_eq!(x.link(&s.ends, give(None)).unwrap_err().code, "conflict");
    // Between the read and the grant: removed and given again (revision 3).
    fn replace(ring: &Ring) {
        ring.with("g", |d| {
            let r = d.terminals.get_mut(&Uuid::from_u128(2)).unwrap();
            let h = holder(Uuid::from_u128(1));
            for (n, ch) in [
                RightsChange::InboundRemove {
                    holder: h.clone(),
                    write: PeerWrite {
                        id: Uuid::new_v4(),
                        expect: 1,
                    },
                },
                RightsChange::InboundAdd {
                    holder: h.clone(),
                    answer_prompts: false,
                    write: PeerWrite {
                        id: Uuid::new_v4(),
                        expect: 2,
                    },
                },
            ]
            .into_iter()
            .enumerate()
            {
                apply(r, &ch).unwrap_or_else(|e| panic!("{n}: {e:?}"));
            }
        });
    }
    s.ring.fault("h", "link-add", Fault::Before(replace));
    assert_eq!(x.link(&s.ends, give(Some(1))).unwrap_err().code, "conflict");
    assert!(!s.ring.ops().contains(&"h:grant-given".to_string()));
    assert_eq!(s.ring.rights("h", s.t1).requests.len(), 1);
    // At the revision it showed now: given.
    x.link(&s.ends, give(Some(3))).unwrap();
    assert!(s.ring.rights("h", s.t1).requests.is_empty());
}

// ── Control ──

fn three() -> (Arc<Ring>, Uuid, TerminalRef) {
    let ring = Ring::new(&["f", "g", "h"]);
    let t1 = Uuid::from_u128(1);
    ring.add_terminal("h", t1);
    (ring, t1, holder(t1))
}

fn state(r: &ControlReport, k: &str) -> HostState {
    r.hosts.iter().find(|c| c.key == k).unwrap().state
}

fn owed(ring: &Arc<Ring>, t: Uuid) -> Vec<(String, u64)> {
    ring.held("h", t)
        .owed
        .into_iter()
        .map(|o| (o.host, o.generation))
        .collect()
}

#[test]
fn control_on_sends_the_generation_the_holders_host_issued() {
    let (ring, t1, h) = three();
    // H removed generation 7 once (another Desktop, a Mobile): it issues 8 now.
    ring.with("h", |d| {
        d.held.insert(
            t1,
            HeldControl {
                removed_generation: 7,
                ..Default::default()
            },
        )
    });
    ring.set_online("f", false);
    let x = cross(&ring);
    let report = x.control("h", t1, true, None).unwrap();
    assert!(ring.rights("h", t1).control);
    assert_eq!(
        report.generation, 8,
        "H's generation, not one the Desktop picked"
    );
    assert_eq!(state(&report, "key-g"), HostState::Done);
    assert_eq!(state(&report, "key-f"), HostState::Pending);
    assert_eq!(ring.record("g", &h).active, Some(8));
    // Control on H first, then the destination is registered on H, then the Set.
    assert_eq!(ring.ops(), ["h:control", "h:control-sent", "g:control-set"]);
    // Nothing of it is kept here: the next tick spreads H's generation once f is back.
    assert!(!x.store.state().has_pending());
    ring.set_online("f", true);
    assert_eq!(x.deliver_held(), 1);
    assert_eq!(ring.record("f", &h).active, Some(8));
    // Every Host reports it now: a further tick sends nothing.
    let before = ring.ops().len();
    assert_eq!(x.deliver_held(), 0);
    assert_eq!(ring.ops().len(), before, "{:?}", ring.ops());
    // A Host that H does not count as a member yet gets it later: shown as that.
    let (ring, t1, _) = three();
    ring.with("h", |d| d.members = Some(vec!["key-f".into()]));
    let report = cross(&ring).control("h", t1, true, None).unwrap();
    assert_eq!(state(&report, "key-f"), HostState::Done);
    assert_eq!(state(&report, "key-g"), HostState::Pending);
}

#[test]
fn a_confirmed_control_request_goes_to_every_host() {
    let (ring, t1, h) = three();
    let req = Uuid::from_u128(9);
    ring.with("h", |d| {
        d.terminals
            .get_mut(&t1)
            .unwrap()
            .requests
            .push(RightRequest {
                id: req,
                right: RequestedRight::Control,
                reason: None,
                at_ms: 1,
            })
    });
    cross(&ring).control("h", t1, true, Some(req)).unwrap();
    let r = ring.rights("h", t1);
    assert!(r.control && r.requests.is_empty());
    assert_eq!(ring.record("f", &h).active, Some(1));
    assert_eq!(ring.record("g", &h).active, Some(1));
}

#[test]
fn a_holders_host_without_the_debt_capability_takes_no_control_change_across_hosts() {
    let (ring, t1, _) = three();
    ring.with("h", |d| d.no_debt = true);
    let x = cross(&ring);
    for on in [true, false] {
        let e = x.control("h", t1, on, None).unwrap_err();
        assert_eq!(e.code, crate::RightsError::UPDATE_NEEDED);
    }
    assert!(ring.ops().is_empty(), "{:?}", ring.ops());
    assert!(!x.store.state().has_pending());
}

/// A Mobile turns Control on or off (on H only; it writes nothing across Hosts). Any
/// connected Desktop's next tick brings it to every other Host, for every Terminal of H.
#[test]
fn a_mobiles_control_on_reaches_every_host_within_a_tick() {
    let (ring, t1, h) = three();
    let t2 = Uuid::from_u128(2);
    ring.add_terminal("h", t2);
    // A Desktop that never touched these Terminals.
    let x = cross(&ring);
    let both = [(t1, h), (t2, holder(t2))];
    for (t, _) in &both {
        person_on_holder(&ring, "h", *t, true);
    }
    assert_eq!(x.deliver_held(), 4);
    for (t, h) in &both {
        for g in ["f", "g"] {
            let generation = ring.held("h", *t).generation;
            assert_eq!(ring.record(g, h).active, Some(generation), "{t} on {g}");
        }
    }
    // Each Set was registered on H first.
    let ops = ring.ops();
    for g in ["f", "g"] {
        let set = ops
            .iter()
            .position(|o| *o == format!("{g}:control-set"))
            .unwrap();
        assert!(
            ops[..set].contains(&"h:control-sent".to_string()),
            "{ops:?}"
        );
    }
    for (t, _) in &both {
        person_on_holder(&ring, "h", *t, false);
    }
    assert_eq!(x.deliver_held(), 4);
    for (t, h) in &both {
        assert!(owed(&ring, *t).is_empty());
        for g in ["f", "g"] {
            assert_eq!(ring.record(g, h).active, None, "{t} on {g}");
        }
    }
}

/// H turns Control off between the Desktop's read and the Set. The
/// registration on H is refused (not at that generation any more), and no Set goes out.
#[test]
fn a_set_is_never_sent_for_a_generation_h_no_longer_has_in_force() {
    let (ring, t1, h) = three();
    person_on_holder(&ring, "h", t1, true);
    fn off_on_h(ring: &Ring) {
        ring.with("h", |d| {
            let t = Uuid::from_u128(1);
            d.terminals.get_mut(&t).unwrap().control = false;
            let c = d.held.entry(t).or_default();
            c.removed_generation = c.generation;
            for k in ["key-f", "key-g"] {
                c.owed.push(OwedRemoval {
                    host: k.into(),
                    generation: c.generation,
                });
            }
        });
    }
    ring.fault("h", "control-sent", Fault::Before(off_on_h));
    let x = cross(&ring);
    x.deliver_held();
    assert_eq!(
        ring.ops()
            .iter()
            .filter(|o| o.ends_with(":control-set"))
            .count(),
        // The other Host's registration came after the Off too: refused as well.
        0,
        "{:?}",
        ring.ops()
    );
    assert_eq!(ring.record("f", &h).active, None);
    assert_eq!(ring.record("g", &h).active, None);
}

/// Two Desktops spreading and delivering at once is harmless: every Host
/// ends with H's generation (a repeated Set is `unchanged`), and after an Off with no Host
/// left holding it and nothing owed.
#[test]
fn two_desktops_spreading_at_once_is_harmless() {
    let (ring, t1, h) = three();
    for g in ["f", "g"] {
        ring.with(g, |d| d.delay = Duration::from_millis(30));
    }
    person_on_holder(&ring, "h", t1, true);
    let (a, b) = (Arc::new(cross(&ring)), Arc::new(cross(&ring)));
    let both = |a: &Arc<CrossHost<Arc<Ring>>>, b: &Arc<CrossHost<Arc<Ring>>>| {
        let jobs: Vec<_> = [a.clone(), b.clone()]
            .into_iter()
            .map(|x| std::thread::spawn(move || x.deliver_held()))
            .collect();
        for j in jobs {
            j.join().unwrap();
        }
    };
    both(&a, &b);
    for g in ["f", "g"] {
        let rec = ring.record(g, &h);
        assert_eq!((rec.active, rec.removed), (Some(1), 0), "{g}");
    }
    person_on_holder(&ring, "h", t1, false);
    both(&a, &b);
    for g in ["f", "g"] {
        let rec = ring.record(g, &h);
        assert_eq!((rec.active, rec.removed), (None, 1), "{g}");
    }
    assert!(owed(&ring, t1).is_empty());
}

#[test]
fn control_off_is_owed_by_the_holders_host_and_survives_without_this_desktops_file() {
    let (ring, t1, h) = three();
    let x = cross(&ring);
    x.control("h", t1, true, None).unwrap();
    ring.set_online("f", false);
    let report = x.control("h", t1, false, None).unwrap();
    assert!(!ring.rights("h", t1).control);
    assert_eq!(report.generation, 1);
    assert_eq!(ring.record("g", &h).active, None);
    assert_eq!(
        ring.record("f", &h).active,
        Some(1),
        "f still honours it: the gap"
    );
    assert_eq!(state(&report, "key-f"), HostState::Pending);
    assert_eq!(state(&report, "key-g"), HostState::Done);
    // Control off on H first (it records the debt), then the removal, then its ack.
    let ops = ring.ops();
    let off = ops.iter().rposition(|o| o == "h:control").unwrap();
    assert_eq!(
        ops[off..],
        ["h:control", "g:control-remove", "h:control-removed"]
    );
    // The debt is H's, not this Desktop's file.
    assert_eq!(owed(&ring, t1), [("key-f".to_string(), 1)]);
    assert!(!x.store.state().has_pending());
    drop(x);

    // Another Desktop, with no file at all, delivers it once f is back.
    let other = cross(&ring);
    assert_eq!(other.deliver_held(), 0, "f is still away");
    ring.set_online("f", true);
    assert_eq!(other.deliver_held(), 1);
    let rec = ring.record("f", &h);
    assert_eq!((rec.active, rec.removed), (None, 1));
    assert!(owed(&ring, t1).is_empty());
}

#[test]
fn control_off_keeps_the_debt_on_refusals_and_shows_surviving_control() {
    let (ring, t1, h) = three();
    let x = cross(&ring);
    x.control("h", t1, true, None).unwrap();
    // g cannot save the removal; f holds a newer Set from elsewhere.
    ring.fault("g", "control-remove", Fault::Refuse("failed"));
    ring.give_control(
        "f",
        &h,
        ControlRecord {
            active: Some(9),
            removed: 0,
        },
    );
    let report = x.control("h", t1, false, None).unwrap();
    assert_eq!(state(&report, "key-g"), HostState::Pending);
    let f = report.hosts.iter().find(|c| c.key == "key-f").unwrap();
    assert_eq!((f.state, f.surviving), (HostState::Stale, Some(9)));
    // f took the removal of 1 (acknowledged on H); g still owed, on H.
    assert_eq!(owed(&ring, t1), [("key-g".to_string(), 1)]);
    assert_eq!(x.deliver_held(), 1);
    assert_eq!(ring.record("g", &h).active, None);
    assert!(owed(&ring, t1).is_empty());
    // A refused acknowledgement keeps the debt too.
    x.control("h", t1, true, None).unwrap();
    ring.fault("h", "control-removed", Fault::Refuse("failed"));
    x.control("h", t1, false, None).unwrap();
    assert_eq!(owed(&ring, t1).len(), 1);
}

#[test]
fn control_on_where_the_holder_was_closed_is_stale_and_waits_for_the_person() {
    let (ring, t1, h) = three();
    // The holder was closed on its Host once: g ended its Control there for good.
    ring.give_control(
        "g",
        &h,
        ControlRecord {
            active: None,
            removed: u64::MAX,
        },
    );
    let x = cross(&ring);
    let report = x.control("h", t1, true, None).unwrap();
    assert_eq!(state(&report, "key-g"), HostState::Stale);
    assert_eq!(state(&report, "key-f"), HostState::Done);
    // Shown by g's own report, and never sent again by the tick.
    let st = x.control_report("h", t1).unwrap();
    assert!(st.hosts.iter().any(|r| r.key == "key-g" && r.blocked));
    let sets = |ring: &Arc<Ring>| ring.ops().iter().filter(|o| *o == "g:control-set").count();
    let before = sets(&ring);
    x.deliver_held();
    assert_eq!(sets(&ring), before);
    assert!(!x.store.state().has_pending());
}

#[test]
fn control_on_refused_where_the_holder_is_no_member_is_stale() {
    let (ring, t1, _) = three();
    ring.with("g", |d| d.members = Some(vec!["key-f".into()]));
    let report = cross(&ring).control("h", t1, true, None).unwrap();
    assert_eq!(state(&report, "key-g"), HostState::Stale);
    assert_eq!(state(&report, "key-f"), HostState::Done);
}

#[test]
fn on_again_delivers_the_owed_removal_first_and_keeps_it_until_acknowledged() {
    let (ring, t1, h) = three();
    let x = cross(&ring);
    x.control("h", t1, true, None).unwrap();
    ring.set_online("f", false);
    x.control("h", t1, false, None).unwrap();
    x.control("h", t1, true, None).unwrap();
    ring.set_online("f", true);
    // f refuses the owed removal: it stays owed, and the new Set is not sent before it.
    ring.fault("f", "control-remove", Fault::Refuse("failed"));
    x.deliver_held();
    assert_eq!(owed(&ring, t1), [("key-f".to_string(), 1)]);
    x.deliver_held();
    let f_ops: Vec<String> = ring
        .ops()
        .into_iter()
        .filter(|o| o.starts_with("f:"))
        .collect();
    assert_eq!(
        f_ops,
        [
            "f:control-set",
            "f:control-remove",
            "f:control-remove",
            "f:control-set"
        ]
    );
    let rec = ring.record("f", &h);
    assert_eq!((rec.active, rec.removed), (Some(2), 1));
    assert!(owed(&ring, t1).is_empty());
}

#[test]
fn the_report_reads_the_debt_from_the_holders_host() {
    let (ring, t1, _) = three();
    let x = cross(&ring);
    x.control("h", t1, true, None).unwrap();
    ring.set_online("f", false);
    person_on_holder(&ring, "h", t1, false);
    let st = x.control_report("h", t1).unwrap();
    let held = st.held.unwrap();
    assert!(!held.on);
    let names: Vec<&str> = held.owed.iter().map(|o| o.name.as_str()).collect();
    assert_eq!(names, ["Host f", "Host g"]);
    // g's own report: Control still there until the removal arrives.
    let g = st.hosts.iter().find(|r| r.key == "key-g").unwrap();
    assert_eq!(g.generation, Some(Some(1)));
    let f = st.hosts.iter().find(|r| r.key == "key-f").unwrap();
    assert_eq!(f.generation, None, "offline: not asked");
}

#[test]
fn reconcile_removes_only_on_an_explicit_current_negative_from_the_holder_host() {
    let (ring, t1, h) = three();
    let (t3, t4, t5) = (Uuid::from_u128(3), Uuid::from_u128(4), Uuid::from_u128(5));
    ring.add_terminal("h", t3);
    ring.add_terminal("h", t5);
    let (h3, h4, h5) = (holder(t3), holder(t4), holder(t5));
    for hd in [&h, &h3, &h4, &h5] {
        ring.give_control(
            "g",
            hd,
            ControlRecord {
                active: Some(5),
                removed: 0,
            },
        );
    }
    // t1 holds Control on h under generation 5: kept. t3 does not: removed. t4 is unknown on
    // h (no negative): kept. t5 holds Control under another generation: removed.
    ring.with("h", |d| {
        d.terminals.get_mut(&t1).unwrap().control = true;
        d.terminals.get_mut(&t5).unwrap().control = true;
        for (t, g) in [(t1, 5), (t5, 6)] {
            d.held.insert(
                t,
                HeldControl {
                    generation: g,
                    ..Default::default()
                },
            );
        }
    });
    let x = cross(&ring);
    assert_eq!(x.reconcile(), 2);
    assert_eq!(ring.record("g", &h).active, Some(5));
    assert_eq!(ring.record("g", &h3).active, None);
    assert_eq!(ring.record("g", &h4).active, Some(5));
    assert_eq!(ring.record("g", &h5).active, None);
    // The holder's Host offline, its read failing, or not reporting what it keeps: missing
    // data, nothing removed.
    ring.with("h", |d| d.terminals.get_mut(&t1).unwrap().control = false);
    ring.set_online("h", false);
    assert_eq!(x.reconcile(), 0);
    ring.set_online("h", true);
    ring.with("h", |d| d.unreadable = true);
    assert_eq!(x.reconcile(), 0);
    ring.with("h", |d| {
        d.unreadable = false;
        d.no_debt = true;
    });
    assert_eq!(x.reconcile(), 0);
    assert_eq!(ring.record("g", &h).active, Some(5));
}

// ── The durable file ──

fn owed_removal(n: u64) -> LinkRemoval {
    LinkRemoval {
        holder: holder(Uuid::from_u128(1)),
        target: target(Uuid::from_u128(1000 + n as u128)),
        write: PeerWrite {
            id: Uuid::from_u128(n as u128),
            expect: n,
        },
        at_ms: 1,
        state: RemovalState::Pending,
        error: None,
    }
}

#[test]
fn store_file_survives_and_is_removed_when_empty() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sub").join("cross-host.json");
    let s = Store::open(path.clone());
    s.update(|st| st.removals.push(owed_removal(3))).unwrap();
    assert_eq!(
        Store::open(path.clone()).state().removals[0].write.expect,
        3
    );
    s.update(|st| st.removals.clear()).unwrap();
    assert!(!path.exists());
    assert_eq!(s.error(), None);
    // A file of an earlier build with waiting Sets: read, the Sets ignored.
    std::fs::write(&path, br#"{"sets":[{"holder":{"terminal":"00000000-0000-0000-0000-000000000001"},"generation":1,"atMs":1}],"removals":[]}"#).unwrap();
    assert_eq!(Store::open(path.clone()).state(), CrossState::default());
}

#[test]
fn writes_from_two_windows_are_serialized_and_none_is_lost() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cross-host.json");
    let a = Arc::new(Store::open(path.clone()));
    let b = Arc::new(Store::open(path.clone()));
    let jobs: Vec<_> = [a.clone(), b.clone()]
        .into_iter()
        .enumerate()
        .map(|(w, s)| {
            std::thread::spawn(move || {
                for i in 0..25 {
                    s.update(|st| st.removals.push(owed_removal((w * 100 + i) as u64)))
                        .unwrap();
                }
            })
        })
        .collect();
    for j in jobs {
        j.join().unwrap();
    }
    assert_eq!(Store::open(path.clone()).state().removals.len(), 50);
    // No lock or temp file is left behind.
    let names: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["cross-host.json"]);
}

/// A removal that has to wait cannot be kept (the file's place cannot be written): reported,
/// and the change fails rather than claiming it is owed. Control needs nothing of the file.
#[test]
fn a_failed_save_is_reported_and_nothing_is_claimed() {
    let dir = tempfile::tempdir().unwrap();
    // The file's place is a directory: it can never be written.
    let path = dir.path().join("cross-host.json");
    std::fs::create_dir(&path).unwrap();
    let s = two();
    let x = CrossHost::with_clock(s.ring.clone(), Store::open(path), || NOW);
    x.link(&s.ends, ADD).unwrap();
    s.ring.set_online("g", false);
    assert_eq!(x.link(&s.ends, remove(1)).unwrap_err().code, "save_failed");
    assert!(x.view().error.is_some());
    // Control on and off go through: H keeps the generation and the debt.
    let (ring, t1, h) = three();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cross-host.json");
    std::fs::create_dir(&path).unwrap();
    let x = CrossHost::with_clock(ring.clone(), Store::open(path), || NOW);
    x.control("h", t1, true, None).unwrap();
    assert_eq!(ring.record("g", &h).active, Some(1));
    x.control("h", t1, false, None).unwrap();
    assert!(!ring.rights("h", t1).control);
}

// ── Delivery per Host ──

#[test]
fn deliveries_run_per_host_so_a_slow_host_does_not_block_the_others() {
    let ring = Ring::new(&["f", "g", "h"]);
    let (t1, t2, t3) = (Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3));
    ring.add_terminal("h", t1);
    ring.add_terminal("g", t2);
    ring.add_terminal("f", t3);
    let x = Arc::new(cross(&ring));
    let ends = |host: &str, t: Uuid| LinkEnds {
        holder_host: "h".into(),
        holder: t1,
        target_host: host.into(),
        target: t,
    };
    for (host, t) in [("g", t2), ("f", t3)] {
        x.link(&ends(host, t), ADD).unwrap();
        ring.set_online(host, false);
        assert!(x.link(&ends(host, t), remove(1)).unwrap().pending);
    }
    ring.with("f", |d| d.delay = Duration::from_millis(1500));
    ring.set_online("f", true);
    ring.set_online("g", true);
    let start = std::time::Instant::now();
    x.spawn_deliveries();
    // A second round while f is still in flight starts nothing new for f.
    x.spawn_deliveries();
    while !ring.rights("g", t2).inbound.is_empty() {
        assert!(
            start.elapsed() < Duration::from_millis(1000),
            "g waited for f"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(ring.rights("f", t3).inbound.len(), 1, "f is still slow");
    while x.store.state().has_pending() {
        assert!(start.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(ring.rights("f", t3).inbound.is_empty());
    let f_removes = ring
        .ops()
        .iter()
        .filter(|o| *o == "f:inbound-remove")
        .count();
    assert_eq!(f_removes, 1);
}

/// A slow Host does not hold up Control on the others: they are all asked at once.
#[test]
fn control_fan_out_does_not_wait_for_one_host_after_another() {
    let (ring, t1, _) = three();
    for g in ["f", "g"] {
        ring.with(g, |d| d.delay = Duration::from_millis(300));
    }
    cross(&ring).control("h", t1, true, None).unwrap();
    assert_eq!(ring.at_once.1.load(SeqCst), 2, "one after the other");
}

#[path = "cross_host_properties.rs"]
mod properties;
