//! Properties of the send queue that fixed bugs left behind. Programs print, sessions change
//! their size and end, lists and answers are sent, the writer writes at random moments, and a
//! client reads all of it: what it knows must be right at every step.

use super::*;
use ottiri_protocol::frame::{read_frame, Frame, MAX_FRAME_LEN};
use proptest::prelude::*;

const PACE: PaceCfg = PaceCfg {
    idle: Duration::from_millis(500),
    burst: Duration::from_millis(50),
    window: Duration::from_secs(3),
};

#[derive(Debug, Clone, Copy)]
enum Step {
    /// The program of a session prints so many bytes.
    Prints(usize, usize),
    /// It prints without a pause, so many reads of [`READ`].
    Floods(usize, usize),
    Resizes(usize),
    Exits(usize),
    List,
    /// An answer to the change that the last list shows.
    Answer,
    /// The user types.
    Types,
    /// The writer gets to write, so many milliseconds later.
    Writes(u64),
}

const SESSIONS: usize = 4;
/// The most that is read of a program at once.
const READ: usize = 64 * 1024;
/// What a connection holds of output, and of everything.
const CAPS: (usize, usize) = (4 << 20, 8 << 20);

fn step() -> impl Strategy<Value = Step> {
    use Step::*;
    let bytes = prop_oneof![3 => 12usize..200, 2 => 12usize..READ];
    prop_oneof![
        8 => (0..SESSIONS, bytes).prop_map(|(s, n)| Prints(s, n)),
        3 => (0..SESSIONS, 1usize..14).prop_map(|(s, n)| Floods(s, n)),
        2 => (0..SESSIONS).prop_map(Resizes),
        1 => (0..SESSIONS).prop_map(Exits),
        1 => Just(List),
        1 => Just(Answer),
        1 => Just(Types),
        2 => (0u64..700).prop_map(Writes),
    ]
}

fn id(s: usize) -> Uuid {
    Uuid::from_u128(s as u128 + 1)
}

/// A record in the output: `P` or `S`, how many bytes, the number of the print (or how many a
/// state contains), and the size it was drawn at.
fn record(kind: u8, len: usize, n: u32, size: u8) -> Vec<u8> {
    let mut b = vec![b'.'; len.max(12)];
    b[0] = kind;
    b[1..5].copy_from_slice(&(len.max(12) as u32).to_be_bytes());
    b[5..9].copy_from_slice(&n.to_be_bytes());
    b[9] = size;
    b
}

/// A control frame about something: `#`, what, of which session, a number.
fn control(kind: u8, s: usize, n: u32) -> Arc<[u8]> {
    let mut b = vec![b'#', kind, s as u8];
    b.extend(n.to_be_bytes());
    Arc::from(b)
}

#[derive(Default, Clone)]
struct Session {
    printed: u32,
    size: u8,
    over: bool,
    /// Bytes printed since its last state.
    live: usize,
}

/// What the client knows of a session.
#[derive(Default)]
struct Shown {
    unread: Vec<u8>,
    knows: u32,
    size: u8,
    over: bool,
}

#[derive(Default)]
struct Client {
    shown: [Shown; SESSIONS],
    list: u32,
    events: u32,
}

impl Client {
    /// Reads what one write sent. How much output it had for each session.
    fn read(&mut self, mut buf: &[u8], sessions: &[Session]) -> Result<Vec<usize>, TestCaseError> {
        let mut got = vec![0; SESSIONS];
        while !buf.is_empty() {
            if buf[0] == b'#' {
                let (kind, s) = (buf[1], buf[2] as usize);
                let n = u32::from_be_bytes(buf[3..7].try_into().unwrap());
                buf = &buf[7..];
                match kind {
                    b'z' => self.shown[s].size = n as u8,
                    b'x' => {
                        prop_assert_eq!(self.shown[s].knows, sessions[s].printed, "last words");
                        prop_assert!(self.shown[s].unread.is_empty());
                        self.shown[s].over = true;
                        self.events += 1;
                    }
                    b'a' => {
                        prop_assert!(self.list >= n, "an answer before its list");
                        self.events += 1;
                    }
                    _ => {
                        prop_assert!(n > self.list, "an older list");
                        self.list = n;
                        let after = u32::from_be_bytes(buf[..4].try_into().unwrap());
                        buf = &buf[4..];
                        prop_assert!(self.events >= after, "a list before what it shows");
                    }
                }
                continue;
            }
            let Frame::Output { terminal, data } =
                read_frame(&mut buf, MAX_FRAME_LEN).unwrap().unwrap()
            else {
                unreachable!()
            };
            prop_assert!(data.len() <= MERGE_MAX, "a frame of {} bytes", data.len());
            let s = terminal.as_u128() as usize - 1;
            got[s] += data.len();
            let shown = &mut self.shown[s];
            prop_assert!(!shown.over, "output after the end");
            shown.unread.extend(data);
            while shown.unread.len() >= 10 {
                let word =
                    |at: usize| u32::from_be_bytes(shown.unread[at..at + 4].try_into().unwrap());
                let (len, n, size) = (word(1) as usize, word(5), shown.unread[9]);
                // A state clears what was there, also one that was cut short.
                let end = len.min(shown.unread.len());
                if let Some(at) = shown.unread[10..end].iter().position(|b| *b == b'S') {
                    shown.unread.drain(..10 + at);
                    continue;
                }
                if shown.unread.len() < len {
                    break;
                }
                if shown.unread[0] == b'S' {
                    prop_assert!(n >= shown.knows, "an older state");
                    shown.knows = n;
                } else {
                    prop_assert_eq!(n, shown.knows, "a print is missing or comes twice");
                    shown.knows += 1;
                }
                prop_assert_eq!(size, shown.size, "drawn at another size");
                shown.unread.drain(..len);
            }
        }
        Ok(got)
    }
}

/// What the writer writes at `now`.
fn write(ob: &Outbox, now: Instant) -> Vec<u8> {
    let mut buf = Vec::new();
    if ob.paced {
        let batch = ob.inner.lock().unwrap().take_paced(now).0;
        write_paced(&mut buf, batch).unwrap();
    } else if ob.queued_bytes() > 0 {
        write_batch(&mut buf, ob.next_batch().unwrap()).unwrap();
    }
    buf
}

/// The state of a session in place of what is queued, as a Terminal sends it.
fn send_state(ob: &Outbox, s: usize, of: &Session, state: usize, urgent: bool) {
    ob.drop_output(id(s));
    let data = record(b'S', state, of.printed, of.size);
    ob.push_snapshot(id(s), &data, 256 * 1024, urgent);
}

/// Runs `steps` against a queue and a client, then lets the writer write what is left.
fn run(steps: Vec<Step>, state: usize, paced: bool, mobile: bool) -> Result<(), TestCaseError> {
    let ob = Outbox::with_pace(CAPS.0, CAPS.1, None, paced.then_some(PACE), mobile);
    let mut sessions = vec![Session::default(); SESSIONS];
    let mut client = Client::default();
    let (mut now, mut list, mut events) = (Instant::now(), 0, 0);
    let mut ended = false;
    let done = (0..400).map(|_| Step::Writes(500));
    for step in steps.into_iter().chain(done) {
        match step {
            Step::Prints(s, _) | Step::Floods(s, _) if !sessions[s].over => {
                let (len, times) = match step {
                    Step::Floods(_, times) => (READ, times),
                    Step::Prints(_, len) => (len, 1),
                    _ => unreachable!(),
                };
                let t = &mut sessions[s];
                for _ in 0..times {
                    let data = record(b'P', len, t.printed, t.size);
                    t.printed += 1;
                    let (knew, full) = (ob.is_behind(id(s)), ob.queued_bytes() + len);
                    if !ob.try_live(id(s), Arc::from(data)) {
                        send_state(&ob, s, t, state, false);
                        t.live = 0;
                        continue;
                    }
                    t.live += len;
                    // A state is asked for again only for what was printed after it.
                    let much = t.live > PACED_BEHIND || full > CAPS.0 / 2;
                    let behind = !knew && ob.is_behind(id(s));
                    prop_assert!(!behind || much && t.live > len, "a state for nothing");
                    let g = ob.inner.lock().unwrap();
                    let waits = g.q.iter().filter(|o| {
                        matches!(o, Out::Output { terminal, state: false, .. } if *terminal == id(s))
                    });
                    let waits: usize = waits.map(Out::len).sum();
                    prop_assert!(!paced || waits <= PACED_BEHIND.max(len), "{waits} wait");
                }
            }
            Step::Resizes(s) if !sessions[s].over => {
                let t = &mut sessions[s];
                t.size = t.size.wrapping_add(1);
                ob.push_size(id(s), control(b'z', s, t.size.into()));
            }
            Step::Exits(s) if !sessions[s].over => {
                let small = state.min(64 * 1024);
                if ob.is_behind(id(s)) {
                    if ob.queued_bytes() + small > CAPS.0 {
                        continue; // No room for its last words: the connection ends.
                    }
                    send_state(&ob, s, &sessions[s], small, true);
                }
                sessions[s].over = true;
                ob.push_about(id(s), control(b'x', s, 0));
                events += 1;
                ended = true;
            }
            Step::List => {
                list += 1;
                let mut f = control(b'l', 0, list).to_vec();
                f.extend(u32::to_be_bytes(events));
                ob.push_terminals(Arc::from(f));
            }
            Step::Answer => {
                ob.push_control(control(b'a', 0, list));
                events += 1;
            }
            Step::Types => ob.note_input_at(now),
            Step::Writes(after) => {
                now += Duration::from_millis(after);
                let got = client.read(&write(&ob, now), &sessions)?;
                // At most what the rate allows, and a piece of each that is larger.
                let most = PACED_RATE as usize / 2 + SESSIONS * READ;
                let all: usize = got.iter().sum();
                prop_assert!(!paced || ended || all <= most, "{all} bytes at once");
                ended = false;
                for t in ob.caught_up() {
                    let s = t.as_u128() as usize - 1;
                    if !sessions[s].over {
                        send_state(&ob, s, &sessions[s], state, false);
                        sessions[s].live = 0;
                    }
                }
            }
            _ => {}
        }
        if !ob.is_open() {
            // Without a pace a client that reads nothing connects again.
            prop_assert!(!paced, "the connection ended");
            return Ok(());
        }
    }
    prop_assert_eq!(ob.queued_bytes(), 0, "it never ends");
    prop_assert_eq!(client.list, list);
    prop_assert_eq!(client.events, events);
    for (s, t) in sessions.iter().enumerate() {
        let shown = &client.shown[s];
        prop_assert_eq!(
            (shown.knows, shown.size, shown.over),
            (t.printed, t.size, t.over)
        );
        prop_assert!(shown.unread.is_empty() && !ob.is_behind(id(s)));
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Bug: a program that prints without end filled the Relay's queue, and every key waited
    /// behind it. What stands for dropped output came behind the end of its session, a size before
    /// the output it is for, and a list that an answer belongs to was replaced by one behind the
    /// answer.
    #[test]
    fn a_client_knows_what_happened_in_the_order_it_happened(
        steps in prop::collection::vec(step(), 1..70),
        state in prop_oneof![1 => Just(100usize), 3 => 100usize..2_500_000],
        paced in any::<bool>(),
        mobile in any::<bool>(),
    ) {
        run(steps, state, paced, mobile)?;
    }

    /// Bug: a state larger than the limit asked for the next one with any new output, for ever, and
    /// ended the connection when the queue had no room; its end made one frame of several MB; and
    /// a size was dropped with the output before it.
    #[test]
    fn a_large_state_is_sent_once_and_in_pieces(
        flood in 9usize..14,
        both in any::<bool>(),
        writes in 0usize..6,
        then in prop::collection::vec(prop_oneof![
            2 => (12usize..9000).prop_map(|n| Step::Prints(0, n)),
            2 => (0u64..300).prop_map(Step::Writes),
            1 => Just(Step::Resizes(0)),
        ], 1..8),
        exits in any::<bool>(),
        state in 600_000usize..2_500_000,
        mobile in any::<bool>(),
    ) {
        let mut steps = vec![Step::Floods(0, flood)];
        steps.extend(both.then_some(Step::Floods(1, flood)));
        steps.extend((0..writes).map(|_| Step::Writes(500)));
        steps.extend(then);
        steps.extend(exits.then_some(Step::Exits(0)));
        run(steps, state, true, mobile)?;
    }
}
