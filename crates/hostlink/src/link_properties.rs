//! Properties of one connection that fixed bugs left behind.

use super::testpeer::*;
use super::*;
use crate::errors::HostErrorCode;
use proptest::prelude::*;
use serde_json::json;
use std::sync::atomic::AtomicUsize;

const R11: ProtocolRange = ProtocolRange { min: 1, max: 1 };
const T5: Duration = Duration::from_secs(5);

/// A stream that takes nothing while `hold` is set, and says so in `held`.
struct Slow {
    w: Box<dyn Write + Send>,
    hold: Arc<AtomicBool>,
    held: Arc<AtomicBool>,
}
impl Write for Slow {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        while self.hold.load(Ordering::SeqCst) {
            self.held.store(true, Ordering::SeqCst);
            std::thread::sleep(Duration::from_micros(200));
        }
        self.w.write(b)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.w.flush()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Fate {
    Sent,
    Expired,
    TakenBack,
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    /// Bug: on a slow connection a request that had already been reported as failed was sent all
    /// the same, minutes later, and was done a second time. What is reported as not sent is
    /// never written.
    #[test]
    fn a_request_reported_as_not_sent_is_never_written(
        fates in prop::collection::vec(prop::sample::select(vec![
            Fate::Sent, Fate::Expired, Fate::TakenBack]), 1..12)
    ) {
        let (io, mut peer) = pair();
        let (hold, held) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let io = LinkIo {
            read: io.read,
            write: Box::new(Slow { w: io.write, hold: hold.clone(), held: held.clone() }),
        };
        peer.greet();
        let (link, ..) = Link::establish(io, R11, "1.5.0", Rec::new(), T5).unwrap();
        peer.expect("hello");
        hold.store(true, Ordering::SeqCst);
        let ask = |fate: Fate| {
            let (w, r) = slot();
            let written = Arc::new(AtomicBool::new(false));
            let wait = Duration::from_millis(if fate == Fate::Expired { 3 } else { 5000 });
            let id = link
                .request_marked(ClientMsg::RingIdentity, wait, w, Some(written.clone()))
                .unwrap();
            (id, r, written, fate)
        };
        // The one that is being written now.
        let first = ask(Fate::Sent);
        let deadline = Instant::now() + T5;
        while !held.load(Ordering::SeqCst) {
            assert!(Instant::now() < deadline, "nothing is written");
            std::thread::sleep(Duration::from_micros(200));
        }
        prop_assert_eq!(link.withdraw(first.0), Withdrawn::Started);
        let waiting: Vec<_> = fates.iter().map(|f| ask(*f)).collect();
        for (id, r, _, fate) in &waiting {
            match fate {
                Fate::Sent => {}
                Fate::Expired => {
                    let e = r.recv_timeout(T5).unwrap().unwrap_err();
                    prop_assert_eq!(e.code, HostErrorCode::Timeout);
                }
                Fate::TakenBack => {
                    prop_assert_eq!(link.withdraw(*id), Withdrawn::Unsent);
                    prop_assert_eq!(link.withdraw(*id), Withdrawn::Gone);
                }
            }
        }
        hold.store(false, Ordering::SeqCst);
        let last = ask(Fate::Sent);
        let sent = waiting.iter().filter(|w| w.3 == Fate::Sent).map(|w| w.0);
        for id in [first.0].into_iter().chain(sent).chain([last.0]) {
            prop_assert_eq!(peer.read_json()["id"].as_u64(), Some(id));
        }
        for (_, _, written, fate) in &waiting {
            prop_assert_eq!(written.load(Ordering::SeqCst), *fate == Fate::Sent);
        }
    }
}

#[derive(Debug, Clone)]
enum Said {
    Answer,
    /// An answer to nothing.
    Stray(u64),
    Error(String),
    Output(Vec<u8>),
    Terminals,
    Admin,
    TooLong(usize),
    HangsUp,
    WeClose,
}

#[derive(Debug, Clone, Copy)]
enum Start {
    Good,
    NoRoomForHello,
    NoThread(usize),
    WrongVersion,
    LongHello(usize),
    NotAHello,
    HangsUp,
}

/// How often the stream was cut. The thread that noticed the end may still be at it.
fn settled(cuts: &AtomicUsize) -> usize {
    let start = std::time::Instant::now();
    while cuts.load(Ordering::SeqCst) == 0 && start.elapsed() < T5 {
        std::thread::sleep(Duration::from_millis(1));
    }
    cuts.load(Ordering::SeqCst)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    /// Bug: a connection between two computers that could not start was left open and held its
    /// place until the program ended; one that sent something else than answers was believed.
    /// It ends at the first thing that is not an answer, and is cut exactly once however it ends.
    #[test]
    fn a_connection_between_hosts_takes_only_answers_and_is_cut_once(
        start in prop_oneof![
            8 => Just(Start::Good), 1 => Just(Start::NoRoomForHello),
            2 => (0usize..3).prop_map(Start::NoThread), 1 => Just(Start::WrongVersion),
            1 => prop_oneof![1usize..200_000, 1usize..1 << 30].prop_map(Start::LongHello), 1 => Just(Start::NotAHello),
            1 => Just(Start::HangsUp),
        ],
        answers in prop::collection::vec(prop_oneof![
            Just(Said::Answer), (900u64..999).prop_map(Said::Stray)], 0..5),
        end in prop_oneof![
            "[a-z ]{1,20}".prop_map(Said::Error),
            prop::collection::vec(any::<u8>(), 1..20).prop_map(Said::Output),
            Just(Said::Terminals), Just(Said::Admin), Just(Said::HangsUp), Just(Said::WeClose),
            (1usize..1 << 28).prop_map(Said::TooLong),
        ],
    ) {
        let announce = |len: usize| (len as u32).to_be_bytes().to_vec();
        let (io, mut peer) = pair();
        let cuts = Arc::new(AtomicUsize::new(0));
        let c = cuts.clone();
        let mut limits = LinkLimits::default();
        let mut peer_end = None;
        match start {
            Start::Good => peer.write(&hello_frame(1, 1, "1.6.0")),
            Start::NoRoomForHello => limits.queue_bytes = 1,
            Start::NoThread(i) => {
                peer.write(&hello_frame(1, 1, "1.6.0"));
                let name = ["link-writer", "link-reader", "link-reaper"][i];
                FAIL_SPAWN.with(|f| *f.borrow_mut() = Some(name.into()));
            }
            Start::WrongVersion => peer.write(&hello_frame(7, 9, "9.0.0")),
            Start::LongHello(n) => peer.write(&announce(ottiri_protocol::peer::PEER_HELLO_MAX + n)),
            Start::NotAHello => peer.write(&msg_frame(&ServerMsg::Terminals { list: vec![] })),
            Start::HangsUp => peer_end = Some(()),
        }
        let mut peer = Some(peer);
        if peer_end.is_some() {
            peer = None;
        }
        let rec = Rec::new();
        let up = Link::establish_bare(
            io, R11, "1.5.0", vec![], rec.clone(), T5, limits,
            Box::new(move |_: &str| { c.fetch_add(1, Ordering::SeqCst); }),
        );
        FAIL_SPAWN.with(|f| *f.borrow_mut() = None);
        if let (Start::LongHello(_), Err(LinkError::Failed(e))) = (start, &up) {
            prop_assert!(!e.contains("within"), "it waited for all of it: {}", e);
        }
        let Ok((link, _)) = up else {
            prop_assert!(!matches!(start, Start::Good));
            prop_assert_eq!(settled(&cuts), 1);
            return Ok(());
        };
        prop_assert!(matches!(start, Start::Good));
        let mut wire = peer.unwrap();
        for said in answers {
            match said {
                Said::Stray(id) => wire.reply(id, Ok(json!(1))),
                _ => {
                    let (w, r) = slot();
                    link.request(ClientMsg::PeerLinks { holders: vec![] }, T5, w).unwrap();
                    let id = wire.expect("peer.links")["id"].as_u64().unwrap();
                    wire.reply(id, Ok(json!(id)));
                    prop_assert_eq!(r.recv_timeout(T5).unwrap(), Ok(json!(id)));
                }
            }
        }
        prop_assert_eq!(cuts.load(Ordering::SeqCst), 0);
        let (w, open) = slot();
        link.request(ClientMsg::PeerLinks { holders: vec![] }, T5, w).unwrap();
        let mut keep = Some(wire);
        match end {
            Said::Error(message) => {
                keep.as_mut().unwrap().write(&msg_frame(&ServerMsg::Error { message, code: "x".into() }))
            }
            Said::Output(b) => keep.as_mut().unwrap().write(&out_frame(Uuid::nil(), &b)),
            Said::Terminals => {
                keep.as_mut().unwrap().write(&msg_frame(&ServerMsg::Terminals { list: vec![] }))
            }
            Said::Admin => keep.as_mut().unwrap()
                .write(&msg_frame(&ServerMsg::DesktopRingAdminNonce { op: Uuid::nil() })),
            Said::TooLong(n) => {
                keep.as_mut().unwrap().write(&announce(ottiri_protocol::peer::PEER_FRAME_MAX + n))
            }
            Said::HangsUp => keep = None,
            _ => link.close(),
        }
        prop_assert!(open.recv_timeout(T5).unwrap().is_err(), "left waiting");
        link.close();
        prop_assert!(link.is_closed());
        prop_assert_eq!(settled(&cuts), 1);
        let heard = rec.evs.lock().unwrap().clone();
        prop_assert!(heard.iter().all(|e| matches!(e, Ev::Closed(_))), "{:?}", heard);
        drop(keep);
    }
}
