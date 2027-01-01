//! Properties of the kept list of Terminals that fixed bugs left behind.

use super::*;
use proptest::prelude::*;

fn process() -> impl Strategy<Value = ProcIdentity> {
    (any::<i32>(), any::<Option<u64>>())
        .prop_map(|(pid, start_time)| ProcIdentity { pid, start_time })
}

fn leader() -> impl Strategy<Value = Leader> {
    (
        any::<u32>(),
        any::<Option<u64>>(),
        prop::collection::vec(process(), 0..3),
    )
        .prop_map(|(pid, start_time, groups)| Leader {
            pid,
            start_time,
            groups,
        })
}

prop_compose! {
    fn terminal()(
        id in any::<u128>(),
        agent in prop::option::of("[a-z]{1,8}"),
        cwd in "/\\PC{0,20}",
        size in any::<(u16, u16)>(),
        created_at_ms in any::<u64>(),
        leader in prop::option::of(leader()),
        prompt_id_floor in any::<Option<u64>>(),
        closing in any::<bool>(),
        ended in any::<Option<i32>>(),
        title in prop::option::of("\\PC{0,20}"),
    ) -> PersistedTerminal {
        PersistedTerminal {
            terminal: Uuid::from_u128(id),
            spec: LaunchSpec { agent, cwd, ..Default::default() },
            meta: title.map(|t| ("title".to_string(), Value::from(t))).into_iter().collect(),
            cols: size.0,
            rows: size.1,
            created_at_ms,
            leader,
            prompt_id_floor,
            closing,
            unheard: false,
            ended,
            rights: TerminalRights::default(),
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// Bug: a session that had ended ran again after an update, because its end was not kept, and
    /// a process was named only by a number that another one may have by then. What the next start
    /// decides by comes back as it was.
    #[test]
    fn a_terminal_comes_back_from_the_list_as_it_was(
        list in prop::collection::vec(terminal(), 0..4),
    ) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("terminals.json");
        save_atomic(&path, &list).unwrap();
        let back = load(&path).unwrap();
        prop_assert!(back.moved_aside.is_none());
        prop_assert_eq!(back.terminals, list);
    }
}
