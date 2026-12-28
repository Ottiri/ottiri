//! The Startup Parameters this phone offers per agent, in `prefs.json`
//! beside the starred Projects: per phone, never sent anywhere, cleared when the phone forgets
//! the Ring.
//!
//! - **Seen.** Every Startup Parameter on a Terminal of any Host's list (current or last
//!   known) is offered for that Terminal's agent ([`Core::note_seen_parameters`], after each
//!   list).
//! - **Added.** The typed entries of an Apply that the Daemon answered
//!   ([`Core::add_offered_parameters`]).
//! - **Removed** by the user's X, only while no Terminal of that agent in any Host's list
//!   holds the entry ([`Core::remove_offered_parameter`], checked again at the call).
//!
//! Every write is a job on the operation queue, bound to the enrollment (Ring and this
//! phone's key) that was current when it was asked for: it reads `prefs.json` fresh,
//! changes it and saves it, and does nothing once another enrollment (or none) is current.
//! A failed write leaves the list as it was.

use crate::error::FfiError;
use crate::ring::{Core, St};
use crate::types::OfferedParameters;
use ottiri_protocol::ring::{RingId, SignKey};
use std::collections::BTreeMap;
use std::sync::Arc;

/// Offered entries per agent.
pub(crate) type Offered = BTreeMap<String, Vec<String>>;

/// The enrollment a job belongs to: the Ring and this phone's key.
type Enrollment = (RingId, SignKey);

fn enrollment(st: &St) -> Option<Enrollment> {
    Some((
        st.chain.as_ref()?.ring_id().clone(),
        st.device.as_ref()?.sign_key,
    ))
}

/// The snapshot's view: one record per agent with entries, sorted by agent.
pub(crate) fn views(o: &Offered) -> Vec<OfferedParameters> {
    o.iter()
        .filter(|(_, e)| !e.is_empty())
        .map(|(agent, entries)| OfferedParameters {
            agent: agent.clone(),
            entries: entries.clone(),
        })
        .collect()
}

/// Every (agent, entry) on a Terminal in the Hosts' lists (current and last known), in list
/// order; entries that break the shared rules are left out.
fn seen(st: &St) -> Vec<(String, String)> {
    let mut keys: Vec<&SignKey> = st.hosts.keys().collect();
    keys.sort_by_key(|k| k.to_b64());
    let mut out = vec![];
    for k in keys {
        for t in st.hosts[k].known_terminals() {
            let Some(agent) = t.agent.as_deref() else {
                continue;
            };
            for e in &t.startup_parameters {
                if crate::control::check_parameter(e).as_deref() == Ok(e.as_str()) {
                    out.push((agent.to_string(), e.clone()));
                }
            }
        }
    }
    out
}

/// Whether a Terminal of `agent` in any Host's list (current or last known) holds `entry`.
fn held(st: &St, agent: &str, entry: &str) -> bool {
    st.hosts.values().any(|h| {
        h.known_terminals().iter().any(|t| {
            t.agent.as_deref() == Some(agent) && t.startup_parameters.iter().any(|e| e == entry)
        })
    })
}

/// Appends each (agent, entry) not offered yet; true when something was added.
fn merge(o: &mut Offered, add: impl IntoIterator<Item = (String, String)>) -> bool {
    let mut changed = false;
    for (agent, entry) in add {
        let list = o.entry(agent).or_default();
        if !list.contains(&entry) {
            list.push(entry);
            changed = true;
        }
    }
    o.retain(|_, l| !l.is_empty());
    changed
}

/// Whether `add` holds anything `o` does not offer yet.
fn has_new(o: &Offered, add: &[(String, String)]) -> bool {
    add.iter()
        .any(|(a, e)| !o.get(a).is_some_and(|l| l.contains(e)))
}

impl Core {
    /// After a Terminal list: offers what it shows that is not offered yet (on the queue,
    /// only when something is new). The job carries the entries this list showed, with the
    /// enrollment: a newer list that no longer shows them does not lose them.
    pub(crate) fn note_seen_parameters(&self) {
        let (captured, observed) = {
            let st = self.st();
            let Some(e) = enrollment(&st) else {
                return;
            };
            let observed = seen(&st);
            if !has_new(&st.offered, &observed) {
                return;
            }
            (e, observed)
        };
        drop(self.enqueue(move |core| {
            // A failed write: the next list tries again.
            let _ = core.offered_job(&captured, |_, o| merge(o, observed).then_some(()));
        }));
    }

    /// Offers `entries` for `agent` (the typed entries of an Apply), each not offered yet, in
    /// order. Resolves once written.
    pub(crate) fn add_offered_parameters(
        &self,
        agent: String,
        entries: Vec<String>,
    ) -> futures_channel::oneshot::Receiver<Result<(), FfiError>> {
        let captured = enrollment(&self.st());
        self.enqueue(move |core| {
            let captured = captured.ok_or(FfiError::NotPaired)?;
            if agent.is_empty() {
                return Err(FfiError::internal("no agent"));
            }
            let add: Vec<(String, String)> = entries
                .iter()
                .filter_map(|e| crate::control::check_parameter(e).ok())
                .map(|e| (agent.clone(), e))
                .collect();
            core.offered_job(&captured, |_, o| merge(o, add).then_some(()))
                .map(|_| ())
        })
    }

    /// Removes `entry` from the entries offered for `agent`, unless a Terminal of that agent
    /// in any Host's list holds it now: then nothing changes and it resolves `false`.
    pub(crate) fn remove_offered_parameter(
        &self,
        agent: String,
        entry: String,
    ) -> futures_channel::oneshot::Receiver<Result<bool, FfiError>> {
        let captured = enrollment(&self.st());
        self.enqueue(move |core| {
            let captured = captured.ok_or(FfiError::NotPaired)?;
            let r = core.offered_job(&captured, |st, o| {
                if held(st, &agent, &entry) {
                    return None;
                }
                let list = o.get_mut(&agent)?;
                let at = list.iter().position(|e| *e == entry)?;
                list.remove(at);
                o.retain(|_, l| !l.is_empty());
                Some(())
            })?;
            Ok(r.is_some())
        })
    }

    /// One change of the offered list, on the queue: `NotPaired` unless `captured` is still
    /// the current enrollment; `change` gets the state and the list read fresh from
    /// `prefs.json`, and says whether it changed it (`Some`). A change is saved, then shown.
    fn offered_job(
        self: &Arc<Self>,
        captured: &Enrollment,
        change: impl FnOnce(&St, &mut Offered) -> Option<()>,
    ) -> Result<Option<()>, FfiError> {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(h) = &self.cfg.offered_hook {
            h();
        }
        let mut p = self.store.load_prefs();
        let done = {
            let st = self.st();
            if enrollment(&st).as_ref() != Some(captured) {
                return Err(FfiError::NotPaired);
            }
            change(&st, &mut p.startup_parameters)
        };
        if done.is_none() {
            return Ok(None);
        }
        self.store.save_prefs(&p)?;
        {
            let mut st = self.st();
            if enrollment(&st).as_ref() == Some(captured) {
                st.offered = p.startup_parameters;
            }
        }
        self.changed();
        Ok(done)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(l: &[(&str, &str)]) -> Vec<(String, String)> {
        l.iter()
            .map(|(a, e)| (a.to_string(), e.to_string()))
            .collect()
    }

    #[test]
    fn merge_appends_new_entries_once_in_order() {
        let mut o = Offered::new();
        assert!(merge(
            &mut o,
            pairs(&[
                ("claude", "--model opus"),
                ("claude", "--effort high"),
                ("pi", "--thinking high"),
                ("claude", "--model opus"),
            ])
        ));
        assert!(!merge(&mut o, pairs(&[("claude", "--effort high")])));
        assert!(merge(&mut o, pairs(&[("codex", "-m o3")])));
        assert_eq!(
            views(&o),
            vec![
                OfferedParameters {
                    agent: "claude".into(),
                    entries: vec!["--model opus".into(), "--effort high".into()],
                },
                OfferedParameters {
                    agent: "codex".into(),
                    entries: vec!["-m o3".into()],
                },
                OfferedParameters {
                    agent: "pi".into(),
                    entries: vec!["--thinking high".into()],
                },
            ]
        );
        assert!(!has_new(&o, &pairs(&[("claude", "--model opus")])));
        assert!(has_new(&o, &pairs(&[("codex", "--model opus")])));
    }
}

#[cfg(test)]
#[path = "offered_properties.rs"]
mod properties;
