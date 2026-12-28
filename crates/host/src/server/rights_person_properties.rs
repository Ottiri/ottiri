//! Properties of what only a person may change that fixed bugs left behind.

use super::super::property_kit::{agent, bench, few, id, record};
use super::super::terminal::unresolved;
use super::*;
use proptest::prelude::*;

proptest! {
    #![proptest_config(few(64))]
    /// Bug: an agent that spoke like the Ottiri app over the local socket, or through the bridge,
    /// gave itself Control. A local connection counts as a person's only when its process is known
    /// and outside every Terminal.
    #[test]
    fn a_process_in_a_terminal_changes_nothing_a_person_must(
        way in prop::sample::select(vec![Ingress::Relay, Ingress::InProcess, Ingress::Local, Ingress::Bridged]),
        pid in prop::sample::select(vec![None, Some(std::process::id()), Some(u32::MAX)]),
        inside: bool,
        on: bool,
    ) {
        let b = bench();
        let mut t = unresolved(&b.d, record(id(0), agent("claude", None), Default::default()));
        // The session of this very process, or one no process has.
        let session = unsafe { libc::getsid(0) } as u32;
        t.set_pid_for_test(if inside { session } else { u32::MAX - 1 }, false);
        let mut reg = b.d.reg.lock().unwrap();
        reg.terminals.insert(id(0), t);
        let person = match (way, pid) {
            (Ingress::Relay, _) | (Ingress::InProcess, None) => true,
            (_, Some(p)) if p == std::process::id() => !inside && cfg!(target_os = "linux"),
            _ => false,
        };
        let done = check_change(&reg, way, pid, &RightsChange::Control { on });
        prop_assert_eq!(done.is_ok(), person || !on);
        // The question about another window is answered to a person's connection only.
        let asked = origin(&reg, way, pid, std::process::id());
        if way == Ingress::Relay || !person {
            prop_assert!(asked.is_err());
        } else if cfg!(target_os = "linux") {
            prop_assert_eq!(asked.ok(), Some(inside));
        }
    }
}
