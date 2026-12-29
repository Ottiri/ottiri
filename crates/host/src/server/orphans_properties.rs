//! Properties of ending what a crashed Daemon left that fixed bugs left behind.

use super::super::side_by_side;
use super::*;
use proptest::prelude::*;
use std::os::unix::process::CommandExt;
use std::process::Command;

proptest! {
    #![proptest_config(ProptestConfig { cases: 24, ..Default::default() })]
    /// Bug: after a crash the Daemon signalled processes that were not its own (their number had
    /// been used again), or left some that ignore the hangup, or the background jobs of a shell
    /// that was gone. Only what is certainly ours is ended, and then all of it.
    #[test]
    fn all_of_our_session_ends_and_nothing_of_another(
        leader_lives: bool, start in 0usize..3, named: bool, stubborn: bool,
    ) {
        let terminal = uuid::Uuid::from_u128(7);
        let trap = if stubborn { "trap '' HUP; " } else { "" };
        let mut c = Command::new("sh");
        c.args(["-c", &format!("{trap}sleep 300 & sleep 300 & wait")]);
        c.env_remove(ottiri_core::agent_status::TERMINAL_ID_ENV);
        if named {
            c.env(ottiri_core::agent_status::TERMINAL_ID_ENV, format!("{terminal}.1"));
        }
        // SAFETY: setsid is safe between fork and exec.
        unsafe {
            c.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        let mut child = c.spawn().unwrap();
        let sid = child.id() as i32;
        let until = Instant::now() + Duration::from_secs(5);
        while session_members(sid).len() < 3 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        let real = start_time(sid);
        if !leader_lives {
            child.kill().unwrap();
            child.wait().unwrap();
        }
        let before = session_members(sid);
        let recorded = [real, real.map(|t| t + 1), None][start];
        let leader = Leader { pid: sid as u32, start_time: recorded, groups: vec![] };
        // Reaps the leader, which is our child here.
        let reaper = std::thread::spawn(move || {
            let _ = child.wait();
        });
        let done = end_leftovers(&leader, &terminal, Duration::from_millis(60));
        let ours = if leader_lives { start == 0 } else { named };
        let left = session_members(sid);
        for p in &left {
            // SAFETY: members of the session this test made.
            unsafe { libc::kill(*p, libc::SIGKILL) };
        }
        reaper.join().unwrap();
        prop_assert!(before.len() >= 2);
        prop_assert_eq!(left.is_empty(), ours, "{:?} left of {:?}", left, before);
        prop_assert!(ours || left.len() == before.len());
        // A living leader with another start time says that our session is long gone.
        let known = ours || (leader_lives && start == 1);
        prop_assert_eq!(done == Cleanup::Empty, known);
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 12, ..Default::default() })]
    /// Bug: after a crash the leftovers of each Terminal were waited for one after the other, and
    /// the window waited for all of them together.
    #[test]
    fn leftovers_are_ended_side_by_side(n in 1usize..12) {
        let here = std::sync::atomic::AtomicUsize::new(0);
        let items: Vec<usize> = (0..n).collect();
        let done = side_by_side(&items, |i| {
            here.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let until = Instant::now() + Duration::from_secs(2);
            // Goes on when all have come.
            while here.load(std::sync::atomic::Ordering::SeqCst) < n && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(1));
            }
            (*i, here.load(std::sync::atomic::Ordering::SeqCst))
        });
        prop_assert_eq!(done, items.iter().map(|i| (*i, n)).collect::<Vec<_>>());
    }
}
