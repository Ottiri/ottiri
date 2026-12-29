//! Properties of who calls the agent surface that fixed bugs left behind.

use super::super::property_kit::{agent, bench, few, id, list, record};
use super::super::terminal::unresolved;
use super::*;
use proptest::prelude::*;

/// Above every process number the kernel gives.
const BASE: u32 = 5_000_000;

/// How process `n` was started: its parent among the earlier ones, whether it began a session of
/// its own, and whether it can be read.
#[derive(Clone, Debug)]
struct Born {
    parent: prop::sample::Index,
    session: bool,
    readable: bool,
}

fn born() -> impl Strategy<Value = Born> {
    (
        any::<prop::sample::Index>(),
        prop::bool::weighted(0.3),
        prop::bool::weighted(0.9),
    )
        .prop_map(|(parent, session, readable)| Born {
            parent,
            session,
            readable,
        })
}

proptest! {
    #![proptest_config(few(128))]
    /// Bug: an agent counted as the user, with every right, when the process it called from could
    /// not be read, or had left its Terminal's session. A process of a Terminal is never outside,
    /// and one that cannot be read is unknown.
    #[test]
    fn a_process_of_a_terminal_is_never_taken_for_the_user(
        procs in prop::collection::vec(born(), 1..12),
        leaders in prop::collection::btree_set(any::<prop::sample::Index>().prop_map(|i| i.index(12)), 0..3),
        ended in prop::collection::vec(any::<bool>(), 3),
        asked in any::<prop::sample::Index>(),
    ) {
        let b = bench();
        // (parent, session) of each process; the first is a child of process 1.
        let mut tree: Vec<(Option<usize>, u32)> = Vec::new();
        let leaders: Vec<usize> = leaders.into_iter().filter(|l| *l < procs.len()).collect();
        for (n, p) in procs.iter().enumerate() {
            let parent = (n > 0).then(|| p.parent.index(n));
            let own = p.session || leaders.contains(&n);
            let session = match parent {
                Some(q) if !own => tree[q].1,
                _ => BASE + n as u32,
            };
            tree.push((parent, session));
        }
        let mut reg = b.d.reg.lock().unwrap();
        let ts: Vec<_> = leaders.iter().enumerate().map(|(i, l)| {
            let mut t = unresolved(&b.d, record(id(i), agent("claude", None), Default::default()));
            t.set_pid_for_test(BASE + *l as u32, ended[i]);
            t
        }).collect();
        reg.terminals = ts.iter().map(|t| (t.id, t.clone())).collect();
        let asked = asked.index(procs.len());
        let stat = |pid: u32| {
            let n = pid.checked_sub(BASE)? as usize;
            procs.get(n)?.readable.then(|| Stat {
                parent: tree[n].0.map_or(1, |p| BASE + p as u32),
                session: tree[n].1,
            })
        };
        let seen = observe_with(&reg, BASE + asked as u32, &stat);
        // What is true, with every process readable.
        let mut line = vec![asked];
        while let Some(p) = tree[*line.last().unwrap()].0 {
            line.push(p);
        }
        let of = |n: usize| leaders.iter().position(|l| *l == n);
        let by_session = of((tree[asked].1 - BASE) as usize);
        let above = line.iter().find_map(|n| of(*n).filter(|i| !ended[*i]));
        match seen {
            Seen::In(t) => {
                let i = leaders.iter().enumerate().position(|(i, _)| id(i) == t.id);
                prop_assert_eq!(i, by_session.or(above));
            }
            Seen::Outside => {
                prop_assert_eq!(by_session.or(above), None);
                prop_assert!(line.iter().all(|n| procs[*n].readable));
            }
            Seen::Unknown => prop_assert!(line.iter().any(|n| !procs[*n].readable)),
        }
    }

    /// Bug: a caller whose claim did not hold (another run, a wrong key, an ended Terminal), or
    /// whose process could not be checked, counted as the user.
    #[test]
    fn a_claim_that_does_not_hold_is_never_the_user(
        listed: bool, old_run: bool, embedded: bool, ended: bool, claims: bool,
        key in "[0-9a-f]{0,64}",
    ) {
        let b = bench();
        let t = list(&b.d, id(0), agent("claude", None));
        if ended {
            b.d.reg.lock().unwrap().terminals.clear();
        }
        let claim = CallerClaim {
            terminal: if listed { id(0) } else { id(1) },
            run: t.run + u64::from(old_run),
            key,
        };
        let reg = b.d.reg.lock().unwrap();
        let r = bind(&reg, claims.then_some(&claim), None, embedded);
        if claims {
            prop_assert!(r.is_err());
        } else {
            // Without a process number only the program that runs this Daemon is the user.
            prop_assert_eq!(r.is_ok_and(|c| c.is_user()), embedded);
        }
    }

    /// Bug: a process whose name is not UTF-8, or holds a bracket and spaces, could not be read.
    #[test]
    fn a_process_is_read_whatever_its_name(
        name in prop::collection::vec(prop_oneof![3 => any::<u8>(), 1 => prop::sample::select(b") (".to_vec())], 0..16),
        (pid, parent, session) in any::<(u32, u32, u32)>(),
    ) {
        let mut line = format!("{pid} (").into_bytes();
        line.extend(&name);
        line.extend(format!(") S {parent} {pid} {session} 34816 4242 4194560 0\n").as_bytes());
        prop_assert_eq!(parse_stat(&line), Some(Stat { parent, session }));
    }

    /// Bug: a short name could mean another Terminal than the caller saw. A name finds exactly the
    /// one Terminal it fits among those, else none.
    #[test]
    fn a_short_name_means_the_one_terminal_it_fits(
        ids in prop::collection::hash_set((0u128..4, 0u128..4), 1..6),
        take in 0usize..33, upper: bool, of in (0u128..4, 0u128..4),
    ) {
        let make = |(a, z): (u128, u128)| Uuid::from_u128(0xabcdef00 << 96 | a << 92 | z << 40);
        let ids: Vec<Uuid> = ids.into_iter().map(make).collect();
        let mut name = make(of).simple().to_string()[..take].to_string();
        if upper {
            name = name.to_uppercase();
        }
        let fits: Vec<&Uuid> = ids.iter()
            .filter(|i| i.simple().to_string().starts_with(&name.to_lowercase()))
            .collect();
        match resolve_id(&ids, &name) {
            Ok(t) => prop_assert_eq!(fits, vec![&t]),
            Err(e) if take < 8 => prop_assert_eq!(e.code, ErrorCode::BadRequest),
            Err(e) => {
                let code = if fits.is_empty() { ErrorCode::UnknownTerminal } else { ErrorCode::AmbiguousTerminal };
                prop_assert_ne!(fits.len(), 1);
                prop_assert_eq!(e.code, code);
            }
        }
        // The whole id finds a Terminal only among those the caller sees.
        let whole = resolve_id(&ids, &make(of).to_string());
        prop_assert_eq!(whole.map_err(|e| e.code), ids.iter().find(|i| **i == make(of)).copied().ok_or(ErrorCode::UnknownTerminal));
    }
}
