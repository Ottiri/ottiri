//! Properties of serving other Hosts that fixed bugs left behind.

use super::super::property_kit::{bench, few, host};
use super::*;
use proptest::prelude::*;

#[derive(Clone, Debug)]
enum Step {
    Open(ConnId),
    End(ConnId),
    CutAll,
    Stop,
}

proptest! {
    /// Bug: a Peer connection that arrived while the Daemon was exiting was served, and a message
    /// of a connection that had ended was still carried out. Nothing starts after the cut.
    #[test]
    fn no_request_starts_after_the_cut(steps in prop::collection::vec(prop_oneof![
        6 => (0u64..6).prop_map(Step::Open),
        2 => (0u64..6).prop_map(Step::End),
        1 => Just(Step::CutAll),
        1 => Just(Step::Stop),
    ], 1..30)) {
        let b = Budget::default();
        let mut gates: Vec<(ConnId, Arc<PeerGate>, bool)> = Vec::new();
        let mut stopped = false;
        for s in steps {
            match s {
                Step::Open(c) => {
                    let g = b.gate_inner(c, None);
                    if !gates.iter().any(|(_, o, _)| Arc::ptr_eq(o, &g)) {
                        gates.push((c, g, stopped));
                    }
                }
                Step::End(c) => {
                    b.forget_gate(c);
                    for (_, g, cut) in gates.iter_mut().filter(|(n, _, _)| *n == c) {
                        g.cut();
                        *cut = true;
                    }
                }
                Step::CutAll => {
                    b.abort_all();
                    gates.iter_mut().for_each(|(_, _, cut)| *cut = true);
                }
                Step::Stop => {
                    b.stop();
                    stopped = true;
                    gates.iter_mut().for_each(|(_, _, cut)| *cut = true);
                }
            }
            for (_, g, cut) in &gates {
                prop_assert_eq!(g.enter().is_none(), *cut);
            }
        }
    }

    /// Bug: an answer larger than the other Host reads ended the connection between them, with
    /// every other call on it. It is refused in a short message instead.
    #[test]
    fn every_answer_fits_the_frame_the_other_host_reads(
        n in prop_oneof![0usize..64, PEER_FRAME_MAX - 1100..PEER_FRAME_MAX + 100],
        c in "[a\"\n\u{e9}]",
        failed: bool,
    ) {
        let text = c.repeat(n / c.len());
        let r = if failed {
            Err(AgentError::new(ErrorCode::Failed, text))
        } else {
            Ok(Value::String(text))
        };
        let size = |r: &Result<Value, AgentError>| match r {
            Ok(v) => serde_json::to_vec(v).unwrap().len(),
            Err(e) => e.wire().len(),
        };
        let out = bounded(r.clone());
        prop_assert!(size(&out) + RES_OVERHEAD <= PEER_FRAME_MAX);
        if size(&r) + RES_OVERHEAD <= PEER_FRAME_MAX {
            prop_assert_eq!(out, r);
        } else {
            prop_assert_eq!(out.unwrap_err().code, ErrorCode::TooLarge);
        }
    }

    /// Bug: a refusal repeated the message type the other side had sent, whatever it was.
    #[test]
    fn a_refusal_repeats_nothing_of_an_unknown_type(t in "\\PC{0,20}|peer\\.[a-z]{0,6}") {
        let said = known_type(&t);
        prop_assert!(said == "message" || ["peer.op", "peer.forget", "peer.links"].contains(&said));
        prop_assert!(said == "message" || said == t);
    }

    /// Bug: a Peer could send without end. Past its frames or bytes of a minute it is over, and
    /// what is counted does not grow with what it sends.
    #[test]
    fn a_peer_is_cut_off_at_its_traffic_of_a_minute(
        max in (1u32..40, 1usize..4000),
        sent in prop::collection::vec(prop::option::of(0usize..400), 1..80),
    ) {
        let mut t = Traffic::new(max.0, max.1);
        let (mut frames, mut bytes) = (0, 0);
        for s in sent {
            let ok = match s {
                Some(n) => { bytes += n; t.bytes(n) }
                None => { frames += 1; t.frame() }
            };
            prop_assert_eq!(ok, frames <= max.0 as usize && bytes <= max.1);
            prop_assert!(t.buckets.len() <= 60);
        }
    }
}

proptest! {
    #![proptest_config(few(24))]
    /// Bug: ending a Peer's session came back while one of its messages was still being typed, so
    /// a person who had removed a computer still saw it type. The cut waits for what has begun.
    #[test]
    fn the_cut_returns_only_when_everything_begun_is_done(begun in 1usize..5) {
        let g = Arc::new(PeerGate::default());
        let done = AtomicBool::new(false);
        let mut entries: Vec<_> = (0..begun).map(|_| g.enter().unwrap()).collect();
        std::thread::scope(|s| {
            s.spawn(|| {
                g.cut();
                done.store(true, Ordering::SeqCst);
            });
            while !g.is_cut() {
                std::thread::yield_now();
            }
            let mut early = false;
            while let Some(e) = entries.pop() {
                assert!(g.enter().is_none());
                std::thread::sleep(Duration::from_millis(2));
                early |= done.load(Ordering::SeqCst);
                drop(e);
            }
            prop_assert!(!early);
            Ok(())
        })?;
        prop_assert!(done.load(Ordering::SeqCst));
    }

    /// Bug: one computer could take every worker, and a refused request still counted. The bounds
    /// per connection, per Host and in all hold, and a place is free again when its request ends.
    #[test]
    fn requests_of_other_hosts_stay_within_every_bound(
        (inflight, per_host, all, minute) in (1usize..5, 1usize..5, 1usize..7, 3u32..12),
        steps in prop::collection::vec(prop_oneof![
            3 => (0usize..3, 0usize..2).prop_map(Some),
            2 => Just(None),
        ], 1..120),
    ) {
        let mut b = bench();
        let cfg = b.cfg();
        (cfg.peer_inflight, cfg.peer_host_workers) = (inflight, per_host);
        (cfg.peer_workers, cfg.peer_ops_per_minute) = (all, minute as _);
        let conns: Vec<Arc<AtomicUsize>> = (0..6).map(|_| Arc::default()).collect();
        let mut open: Vec<(usize, usize, Slot)> = Vec::new();
        let mut asked = [0usize; 3];
        for s in steps {
            match s {
                Some((h, c)) => {
                    let conn = h * 2 + c;
                    let of = |f: &dyn Fn(&(usize, usize, Slot)) -> bool| open.iter().filter(|x| f(x)).count();
                    let room = of(&|x| x.1 == conn) < inflight && of(&|x| x.0 == h) < per_host && open.len() < all;
                    let key = SignKey::parse(&host(h)).unwrap();
                    match admit(&b.d, &key, &conns[conn]) {
                        Ok(slot) => {
                            prop_assert!(room && asked[h] < minute as usize);
                            asked[h] += 1;
                            open.push((h, conn, slot));
                        }
                        Err(e) if room => {
                            prop_assert_eq!(e.code, ErrorCode::RateLimited);
                            prop_assert_eq!(asked[h], minute as usize);
                        }
                        Err(e) => prop_assert_eq!(e.code, ErrorCode::LimitReached),
                    }
                }
                None => drop((!open.is_empty()).then(|| open.remove(0))),
            }
            prop_assert_eq!(b.d.peer_budget.workers(), open.len());
        }
    }
}
