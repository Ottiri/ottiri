//! Properties of what only a person may change that fixed bugs left behind.

#[cfg(unix)]
use super::super::property_kit::{agent, few, record};
use super::super::property_kit::{bench, id};
use super::super::terminal::spawn;
#[cfg(unix)]
use super::super::terminal::unresolved;
use super::*;
#[cfg(unix)]
use proptest::prelude::*;

#[cfg(unix)]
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

/// The same with a program that really runs in a Terminal, on every system.
#[test]
fn a_program_in_a_running_terminal_is_no_person() {
    let b = bench();
    let spec = ottiri_core::launch::LaunchSpec {
        cwd: std::env::temp_dir().to_string_lossy().into_owned(),
        shell_mode: Some("raw".into()),
        ..Default::default()
    };
    let t = spawn(&b.d, id(0), spec, Default::default(), 80, 24, 0).unwrap();
    let inside = t.info().pid;
    let mut reg = b.d.reg.lock().unwrap();
    reg.terminals.insert(id(0), t.clone());
    let control = |pid| {
        let change = RightsChange::Control { on: true };
        check_change(&reg, Ingress::Local, pid, &change)
    };
    assert!(inside.is_some() && control(inside).is_err());
    let ours = control(Some(std::process::id()));
    assert_eq!(ours.is_ok(), !cfg!(target_os = "macos"), "{ours:?}");
    drop(reg);
    t.kill(std::time::Duration::ZERO);
}
