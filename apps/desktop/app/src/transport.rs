//! One attachment per socket. Neither the UI nor the reader waits on a write.
use ottiri_client::{Event as Wire, Reader, Writer};
use ottiri_terminal::{Event, Transport};
use std::{
    collections::BTreeSet,
    sync::{
        Arc, Mutex,
        mpsc::{SyncSender, sync_channel},
    },
    thread,
};

const OUTPUT_LIMIT: usize = 8 * 1024 * 1024;
const EVENT_LIMIT: usize = 8192;
const INPUT_LIMIT: usize = 4 * 1024 * 1024;
const CHUNK: usize = 32 * 1024;
const IN_FLIGHT: usize = 512;

enum Write {
    Input(String),
    Resize(u16, u16),
}

#[derive(Default)]
struct State {
    events: Vec<Event>,
    bytes: usize,
    pending: BTreeSet<u64>,
    resizes: BTreeSet<u64>,
    closed: bool,
}

struct Shared {
    state: Mutex<State>,
    wake: Box<dyn Fn() + Send + Sync>,
}

impl Shared {
    fn stop(&self, reason: &str) {
        let mut s = self.state.lock().unwrap();
        if s.closed {
            return;
        }
        s.closed = true;
        let suffix = if s.pending.is_empty() {
            ""
        } else {
            " — delivery uncertain; nothing retried"
        };
        s.events.push(Event::Closed(format!("{reason}{suffix}")));
        drop(s);
        (self.wake)();
    }

    fn receive(&self, event: Wire) -> bool {
        let mut s = self.state.lock().unwrap();
        if s.closed {
            return false;
        }
        let event = match event {
            Wire::Size(c, r) => Event::Size(c, r),
            Wire::Output(data) => {
                s.bytes += data.len();
                Event::Output(data)
            }
            Wire::Ack(id) => {
                s.pending.remove(&id);
                s.resizes.remove(&id);
                return true;
            }
            Wire::Rejected(id, reason) => {
                s.pending.remove(&id);
                let reason = super::label(&reason);
                if s.resizes.remove(&id) {
                    Event::Status(format!("Resize refused: {reason}"))
                } else {
                    drop(s);
                    self.stop(&format!("Input refused: {reason}"));
                    return false;
                }
            }
            Wire::Ended => {
                drop(s);
                self.stop("Session ended");
                return false;
            }
        };
        if s.bytes > OUTPUT_LIMIT || s.events.len() >= EVENT_LIMIT {
            drop(s);
            self.stop("Display fell behind; reattach to recover");
            return false;
        }
        let notify = s.events.is_empty();
        // Keep adjacent tiny wire frames ordered without consuming one UI
        // queue slot per byte. Size and status events remain hard barriers.
        match (s.events.last_mut(), event) {
            (Some(Event::Output(prev)), Event::Output(bytes)) if prev.len() < 64 * 1024 => {
                prev.extend(bytes)
            }
            (_, event) => s.events.push(event),
        }
        drop(s);
        if notify {
            (self.wake)();
        }
        true
    }
}

pub struct Connection {
    shared: Arc<Shared>,
    sender: Option<SyncSender<(u64, Write)>>,
    next_id: u64,
}

impl Connection {
    pub fn new(mut reader: Reader, mut writer: Writer, wake: Box<dyn Fn() + Send + Sync>) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::default(),
            wake,
        });
        let (sender, rx) = sync_channel(IN_FLIGHT);
        let incoming = shared.clone();
        thread::spawn(move || {
            loop {
                match reader.next_event() {
                    Ok(event) => {
                        if !incoming.receive(event) {
                            break;
                        }
                    }
                    Err(_) => {
                        incoming.stop("Host disconnected");
                        break;
                    }
                }
            }
        });
        let outgoing = shared.clone();
        thread::spawn(move || {
            for (id, command) in rx {
                if outgoing.state.lock().unwrap().closed {
                    break;
                }
                let result = match command {
                    Write::Input(text) => writer.input(id, &text),
                    Write::Resize(cols, rows) => writer.resize(id, cols, rows),
                };
                if result.is_err() {
                    outgoing.stop("Host write failed");
                    break;
                }
            }
            let _ = writer.shutdown();
        });
        Self {
            shared,
            sender: Some(sender),
            next_id: 1024,
        }
    }

    fn notice(&self, message: &str) {
        let mut s = self.shared.state.lock().unwrap();
        if !s.closed && s.events.len() < EVENT_LIMIT {
            s.events.push(Event::Status(message.to_owned()));
            drop(s);
            (self.shared.wake)();
        }
    }

    fn send(&mut self, command: Write) {
        let Some(sender) = &self.sender else {
            return;
        };
        let mut s = self.shared.state.lock().unwrap();
        if s.closed {
            return;
        }
        let id = self.next_id;
        let resize = matches!(command, Write::Resize(..));
        if s.pending.len() >= IN_FLIGHT || sender.try_send((id, command)).is_err() {
            drop(s);
            self.shared
                .stop("Input queue full or unavailable; reattach");
            self.sender.take();
            return;
        }
        s.pending.insert(id);
        if resize {
            s.resizes.insert(id);
        }
        self.next_id += 1;
    }
}

fn chunks(mut text: &str) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        if text.is_empty() {
            return None;
        }
        let mut end = text.len().min(CHUNK);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        let (first, rest) = text.split_at(end);
        text = rest;
        Some(first)
    })
}

impl Transport for Connection {
    fn drain(&mut self) -> Vec<Event> {
        let mut s = self.shared.state.lock().unwrap();
        if s.closed {
            self.sender.take();
        }
        s.bytes = 0;
        std::mem::take(&mut s.events)
    }
    fn input(&mut self, data: &[u8]) {
        let Ok(text) = std::str::from_utf8(data) else {
            self.notice("Unsupported terminal encoding; event not sent");
            return;
        };
        if text.len() > INPUT_LIMIT {
            self.notice("Input exceeds 4 MiB; not sent");
            return;
        }
        // This UI is the only sender. Every queued item has an outstanding
        // request until its receipt arrives, so admitting the complete paste
        // here guarantees capacity for the closing marker as well.
        let required = chunks(text).count();
        if self.shared.state.lock().unwrap().pending.len() + required > IN_FLIGHT {
            self.notice("Input backlog full; nothing sent");
            return;
        }
        for chunk in chunks(text) {
            self.send(Write::Input(chunk.to_owned()));
        }
    }
    fn resize(&mut self, cols: u16, rows: u16) {
        if cols != 0 && rows != 0 && u32::from(cols) * u32::from(rows) <= 1_000_000 {
            self.send(Write::Resize(cols, rows));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn shared() -> Shared {
        Shared {
            state: Mutex::default(),
            wake: Box::new(|| {}),
        }
    }
    #[test]
    fn near_full_queue_refuses_the_whole_paste() {
        let (sender, rx) = sync_channel(IN_FLIGHT);
        let mut connection = Connection {
            shared: Arc::new(shared()),
            sender: Some(sender),
            next_id: 1024,
        };
        connection
            .shared
            .state
            .lock()
            .unwrap()
            .pending
            .extend(1..IN_FLIGHT as u64);
        connection.input(format!("\x1b[200~{}\x1b[201~", "a".repeat(CHUNK)).as_bytes());
        assert!(rx.try_recv().is_err());
        assert!(matches!(&connection.drain()[..], [Event::Status(_)]));
        connection.input(b"x");
        assert!(rx.try_recv().is_ok());
    }
    #[test]
    fn unicode_paste_is_reassembled_exactly() {
        let text = format!("{}{}", "a".repeat(CHUNK - 1), "界".repeat(800_000));
        assert!(chunks(&text).all(|s| s.len() <= CHUNK));
        assert_eq!(chunks(&text).collect::<String>(), text);
    }
    #[test]
    fn loss_distinguishes_confirmed_and_outstanding_writes() {
        for confirmed in [false, true] {
            let q = shared();
            q.state.lock().unwrap().pending.insert(1024);
            if confirmed {
                assert!(q.receive(Wire::Ack(1024)));
            }
            q.stop("Lost");
            q.stop("Again");
            let s = q.state.lock().unwrap();
            assert!(
                matches!(&s.events[..], [Event::Closed(msg)] if msg.contains("uncertain") != confirmed)
            );
        }
    }
    #[test]
    fn resize_rejection_does_not_close_the_terminal() {
        let q = shared();
        q.state.lock().unwrap().resizes.insert(1024);
        assert!(q.receive(Wire::Rejected(1024, "out of range".into())));
        assert!(q.receive(Wire::Output(vec![42])));
        assert!(matches!(
            &q.state.lock().unwrap().events[..],
            [Event::Status(_), Event::Output(_)]
        ));
    }

    /// What a person types after a refused input does not go out: an Enter could run half a command.
    #[test]
    fn nothing_is_typed_after_a_refused_input() {
        let (sender, rx) = sync_channel(IN_FLIGHT);
        let mut connection = Connection {
            shared: Arc::new(shared()),
            sender: Some(sender),
            next_id: 1024,
        };
        connection.input(b"rm -r build");
        let Ok((id, Write::Input(_))) = rx.try_recv() else {
            panic!("the first input goes out");
        };
        connection
            .shared
            .receive(Wire::Rejected(id, "no room".into()));
        assert!(matches!(&connection.drain()[..], [Event::Closed(why)] if why.contains("no room")));
        connection.input(b"\r");
        assert!(rx.try_recv().is_err());
    }
    #[test]
    fn small_frames_coalesce_without_crossing_resize() {
        let q = shared();
        for _ in 0..10_000 {
            assert!(q.receive(Wire::Output(vec![42])));
        }
        assert!(q.receive(Wire::Size(80, 24)));
        assert!(q.receive(Wire::Output(vec![43])));
        assert!(
            matches!(&q.state.lock().unwrap().events[..], [Event::Output(a), Event::Size(80,24), Event::Output(b)] if a == &vec![42;10_000] && b == &[43])
        );
    }
    #[test]
    fn overflow_stops_instead_of_skipping_vt_bytes() {
        let q = shared();
        assert!(q.receive(Wire::Output(vec![0; OUTPUT_LIMIT])));
        assert!(!q.receive(Wire::Output(vec![1])));
        assert!(!q.receive(Wire::Size(80, 24)));
        assert!(matches!(
            &q.state.lock().unwrap().events[..],
            [Event::Output(_), Event::Closed(_)]
        ));
    }
}
