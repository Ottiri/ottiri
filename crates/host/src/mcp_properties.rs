//! Properties of the agent's tool server that fixed bugs left behind.

use super::*;
use ottiri_core::agent_status::{TERMINAL_ID_ENV, TERMINAL_KEY_ENV};
use proptest::prelude::*;
use std::sync::atomic::AtomicBool;

fn held() -> impl Strategy<Value = Option<Held>> {
    prop::option::weighted(
        0.8,
        (any::<bool>(), any::<bool>(), any::<bool>(), any::<bool>()),
    )
    .prop_map(|h| {
        h.map(|(user, control, link, answer_prompts)| Held {
            agent: true,
            user,
            control,
            link,
            answer_prompts,
            ..Held::default()
        })
    })
}

proptest! {
    /// Bug: an agent went on with the tools of rights it no longer had, or was not told of new ones.
    /// Once it has a list, it is told exactly when that is out of date.
    #[test]
    fn a_client_is_told_exactly_when_its_list_is_out_of_date(
        steps in prop::collection::vec((0usize..3, held()), 1..20), claimed: bool,
    ) {
        let mut t = Tools { now: None, listed: None, ready: false, done: false, claimed, once: false };
        let mut has: Option<Vec<&str>> = None;
        for (what, h) in steps {
            match what {
                0 => t.ready = true,
                1 => {
                    t.listed = Some(t.names());
                    has = t.listed.clone();
                }
                _ => t.now = h,
            }
            let old = has.as_ref().is_some_and(|l| *l != t.names());
            let told = t.stale();
            prop_assert_eq!(told, t.ready && old);
            if told { has = Some(t.names()); }
            prop_assert!(!t.stale());
        }
    }

    /// Bug: a line without an end filled the memory, and what followed it was lost.
    #[test]
    fn a_long_line_is_refused_and_the_next_one_read(
        lines in prop::collection::vec((0usize..4, 0usize..6), 1..5), chunk in 1usize..70_000, ends: bool,
    ) {
        let lines: Vec<Vec<u8>> = lines.iter().enumerate().map(|(i, (size, more))| {
            vec![b'a' + i as u8; [0, 10, LINE_MAX - 3, 2 * LINE_MAX][*size] + more]
        }).collect();
        let mut input = lines.join(&b'\n');
        if ends { input.push(b'\n'); }
        let mut r = std::io::BufReader::with_capacity(chunk, &input[..]);
        for (i, l) in lines.iter().enumerate() {
            // An empty rest is the end, not a line.
            if i + 1 == lines.len() && !ends && l.is_empty() { break; }
            let want = if l.len() > LINE_MAX { Err(()) } else { Ok(l.clone()) };
            prop_assert!(read_line(&mut r).unwrap() == Some(want), "line {}", i);
        }
        prop_assert!(read_line(&mut r).unwrap().is_none());
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 64, ..Default::default() })]
    /// Bug: an agent that starts its tool server without Ottiri's variables would have acted as the
    /// user. Without a whole identity it stops before it asks the Daemon anything.
    #[test]
    fn a_server_without_an_identity_asks_nothing(
        terminal in prop_oneof![
            Just(None), Just(Some(String::new())), Just(Some(format!("{}.7", uuid::Uuid::from_u128(1)))),
            "[a-z0-9.-]{0,12}".prop_map(Some),
        ],
        key in prop::option::of("[a-f0-9]{0,4}"),
    ) {
        let asked = Arc::new(AtomicBool::new(false));
        let seen = asked.clone();
        let send: Arc<SendFn> = Arc::new(move |_, _, _, _| {
            seen.store(true, Ordering::SeqCst);
            Err(CallError::Unreachable("test".into()))
        });
        let env = |k: &str| match k {
            TERMINAL_ID_ENV => terminal.clone().map(OsString::from),
            TERMINAL_KEY_ENV => key.clone().map(OsString::from),
            _ => None,
        };
        let whole = matches!(claim_from_env(&env), Ok(Some(_)));
        let ids = terminal.as_deref().is_some_and(|t| t.len() > 36);
        prop_assert_eq!(whole, ids && key.as_ref().is_some_and(|k| !k.is_empty()));
        let args = ["--terminal-only", "--socket", "/none"].map(OsString::from);
        let code = mcp_main(&args, &env, &b""[..], std::io::sink(), send, &mut std::io::sink());
        prop_assert_eq!(code, if whole { 0 } else { 2 });
        prop_assert!(whole || !asked.load(Ordering::SeqCst));
    }
}
