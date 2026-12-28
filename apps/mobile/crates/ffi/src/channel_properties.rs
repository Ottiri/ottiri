//! A request is written once or never, and is told which of the two.

use super::*;
use ottiri_protocol::frame::{read_frame, Frame, MAX_FRAME_LEN};
use proptest::prelude::*;
use std::sync::atomic::AtomicBool;

/// The ids of the frames written so far.
#[derive(Clone, Default)]
struct Line(Arc<Mutex<Vec<u64>>>);

impl Write for Line {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        let Ok(Some(Frame::Json(j))) = read_frame(&mut &b[..], MAX_FRAME_LEN) else {
            panic!("not a frame");
        };
        let v: Value = serde_json::from_slice(&j).unwrap();
        lk(&self.0).push(v["id"].as_u64().unwrap_or(0));
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn message() -> ClientMsg {
    ClientMsg::SessionUnsubscribe {
        terminal: uuid::Uuid::nil(),
    }
}

fn wait(f: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    while !f() {
        assert!(Instant::now() < end, "the writer did not get there");
        std::thread::yield_now();
    }
}

#[derive(Debug, Clone)]
struct Ask {
    /// It has a check at write start, and what that says when the writer comes.
    gate: Option<bool>,
    /// The person takes it back while it waits.
    withdrawn: bool,
    /// Its time to be sent is over before the writer comes.
    late: bool,
    /// What the computer does: answers (again), or nothing before the end.
    answers: usize,
}

const LONG: Duration = Duration::from_secs(60);

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    // Bug: a change of rights that waited behind other messages went out although the right
    // had changed meanwhile, the person had left, or its time was over; and one that was never
    // written was reported as "may have happened".
    #[test]
    fn a_request_is_written_once_or_never_and_says_so(asks in prop::collection::vec(
        (prop::option::of(prop::bool::weighted(0.7)), prop::bool::weighted(0.2), prop::bool::weighted(0.2), 0..3usize)
            .prop_map(|(gate, withdrawn, late, answers)| Ask { gate, withdrawn, late, answers }), 1..10), slow_check: bool) {
        let line = Line::default();
        // A slow connection: the writer stands at the first frame.
        let slow = Arc::new(Mutex::new(()));
        let ch = Channel::with_writer(Box::new(line.clone()), 0, Opts { no_timer: true, hold: Some(slow.clone()), kill: None }).unwrap();
        let stands = lk(&slow);
        ch.send(&message()).unwrap();
        wait(|| ch.queued().0 == 0);

        let mut all = vec![];
        for a in &asks {
            let holds = Arc::new(AtomicBool::new(true));
            let h = holds.clone();
            let gate: Option<Gate> = a.gate.map(|_| Box::new(move |mark: &mut dyn FnMut() -> bool| {
                if h.load(Ordering::Acquire) { Ok(mark()) } else { Err("rights".to_string()) }
            }) as Gate);
            let told = Arc::new(Mutex::new(vec![]));
            let t = told.clone();
            let ticket = ch
                .request_then_by(&message(), a.late.then_some(Duration::ZERO), LONG, gate, move |r| lk(&t).push(r))
                .unwrap();
            all.push((a.clone(), ticket.id(), told, holds));
        }
        for (a, id, _, holds) in &all {
            holds.store(a.gate != Some(false), Ordering::Release);
            if a.withdrawn { prop_assert!(ch.cancel_queued(*id)); }
        }
        ch.send(&message()).unwrap();
        drop(stands);
        // The last frame has no id, as the first.
        wait(|| lk(&line.0).iter().filter(|id| **id == 0).count() == 2);

        let goes = |a: &Ask| !a.withdrawn && !a.late && a.gate != Some(false);
        let written: Vec<u64> = lk(&line.0).iter().copied().filter(|id| *id != 0).collect();
        prop_assert_eq!(written, all.iter().filter(|x| goes(&x.0)).map(|x| x.1).collect::<Vec<_>>());
        for (a, id, ..) in &all {
            // Too late to take it back.
            if goes(a) { prop_assert!(!ch.cancel_queued(*id)); }
            for n in 0..a.answers { ch.complete(*id, Outcome::Ok { ok: n.into() }); }
        }
        ch.fail_all();
        for (a, _, told, _) in &all {
            let told = lk(told);
            prop_assert_eq!(told.len(), 1, "told once");
            let want = if a.withdrawn {
                Err(RequestError::NotSent(NotSent::Cancelled))
            } else if goes(a) {
                if a.answers > 0 { Ok(Ok(Value::from(0))) } else { Err(RequestError::Unanswered(Unanswered::Ended)) }
            } else {
                // Which reason comes first does not matter when there are two.
                prop_assert!(matches!(&told[0], Err(RequestError::NotSent(_))));
                continue;
            };
            prop_assert_eq!(&told[0], &want);
        }

        // Its time ends while it is being checked: too late as well.
        if slow_check {
            let line = Line::default();
            let ch = Channel::with_writer(Box::new(line.clone()), 0, Opts { no_timer: true, ..Default::default() }).unwrap();
            let told = Arc::new(Mutex::new(vec![]));
            let t = told.clone();
            let short = Duration::from_millis(5);
            let gate: Gate = Box::new(move |mark: &mut dyn FnMut() -> bool| {
                std::thread::sleep(2 * short);
                Ok(mark())
            });
            let _ticket = ch.request_then_by(&message(), Some(short), LONG, Some(gate), move |r| lk(&t).push(r)).unwrap();
            ch.send(&message()).unwrap();
            wait(|| lk(&line.0).contains(&0));
            wait(|| !lk(&told).is_empty());
            prop_assert_eq!(&*lk(&line.0), &[0]);
            prop_assert!(matches!(&lk(&told)[..], [Err(RequestError::NotSent(_))]));
        }
    }
}
