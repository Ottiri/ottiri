//! Typing in one terminal of this window. During a short outage it is kept and sent when the
//! session is back. The rules are [`ottiri_protocol::typing`]; this is the clock, the connection
//! and the words for them.

use crate::hosts::{Output, access, chunks};
use ottiri_hostlink::{
    HostAccess, HostError, HostErrorCode, Manager, handle::InputTarget, status::now_ms,
};
use ottiri_protocol::{
    cap,
    typing::{Arrived, KEPT_MS, Line, Piece, Seen, Step, Stroke, Typing, Why},
};
use ottiri_terminal::{CONNECTED, Event};
use std::{
    sync::{Arc, Mutex, Weak},
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

pub const KEPT: &str = "Reconnecting… your typing is kept";
const NOT_SENT: &str = "What you typed was not sent";
const PARTLY: &str = "Only a part of what you typed was sent";

/// Whether a terminal's status is about typing that waits or was lost. It matters more than the
/// connection, which is the reason for it.
pub fn says(status: &str) -> bool {
    [KEPT, NOT_SENT, PARTLY]
        .iter()
        .any(|it| status.starts_with(it))
}

fn lost(why: Why, part: bool) -> String {
    let what = if part { PARTLY } else { NOT_SENT };
    match why {
        Why::TooLong => format!("{what}."),
        Why::OtherRun => format!("{what}: the session was started again."),
        Why::Asks => format!("{what}: there is a question now."),
    }
}

/// How often the connection is looked at while something waits for it.
const LOOK: Duration = Duration::from_millis(25);
/// The same once the outage is too long for anything to be sent.
const LOOK_LATER: Duration = Duration::from_millis(500);
/// An answer that takes longer is asked for again.
const ANSWER: Duration = Duration::from_secs(3);

/// A new connection that has brought no screen after this time brings none.
const SCREEN: Duration = Duration::from_secs(1);

/// How long after a new screen the status may still name the old connection.
const STATUS: Duration = Duration::from_secs(3);

/// A connection to the Host, and the count of the window that owns it.
type On = (InputTarget, u64);
type Answer = (On, Option<Result<(Option<u64>, Option<Seen>), ()>>);

struct Hand {
    me: Weak<Mutex<Hand>>,
    /// The numbers of what was refused after it was sent.
    back: Arc<Mutex<Vec<(u64, HostError)>>>,
    manager: Arc<Manager>,
    host: String,
    id: Uuid,
    output: Arc<Output>,
    typing: Typing<On>,
    /// The last connection that could be typed on, and the number of its screen.
    drawn: Option<(On, u64)>,
    /// A connection whose screen has not come, since when.
    undrawn: Option<(On, Instant)>,
    /// The last time without any way to the Host, as when another window takes over the connection.
    gone: Option<(u64, Option<u64>)>,
    /// What the last list said: the one of a new connection can be empty at first.
    seen: Seen,
    asked: Option<(Instant, Arc<Mutex<Answer>>)>,
    /// The connection was replaced just now; the status can say so a little later.
    replaced: Option<Instant>,
    /// The terminal shows [`KEPT`].
    told: bool,
    looks: bool,
}

pub struct Typed(Arc<Mutex<Hand>>);

/// The connection as it is now.
struct Way {
    /// `None`: there is none at the moment.
    host: Option<HostAccess>,
    line: Line<On>,
    numbers: bool,
    seen: Seen,
}

impl Typed {
    pub fn new(manager: Arc<Manager>, host: String, id: Uuid, output: Arc<Output>) -> Self {
        Self(Arc::new_cyclic(|me| {
            Mutex::new(Hand {
                me: me.clone(),
                back: Arc::default(),
                manager,
                host,
                id,
                output,
                typing: Typing::default(),
                drawn: None,
                undrawn: None,
                gone: None,
                seen: Seen::default(),
                asked: None,
                replaced: None,
                told: false,
                looks: false,
            })
        }))
    }

    /// The window attached again over the same connection: its screen comes anew.
    pub fn moved(&self, output: Arc<Output>) {
        let mut hand = self.0.lock().unwrap();
        hand.output = output;
        hand.drawn = hand.drawn.map(|(target, _)| (target, 0));
    }

    pub fn input(&self, text: &str) {
        let mut hand = self.0.lock().unwrap();
        let way = hand.way();
        if !hand.typing.add(chunks(text), now_ms(), way.seen, way.line) {
            return hand.notice(format!("{NOT_SENT}."));
        }
        // The key has wiped the words.
        hand.told = false;
        hand.go(&way);
        hand.look(way.line);
    }

    /// Input that is worth nothing later, such as the mouse.
    pub fn now_or_never(&self, text: &str) {
        let mut hand = self.0.lock().unwrap();
        let way = hand.way();
        if let (false, Some(host), Some((target, _))) =
            (hand.typing.holds(), way.host, way.line.open)
        {
            let _ = host.term_input(hand.id, text.into(), None, None, Some(target));
        }
    }

    /// The connection was replaced: what it took last may be lost with it.
    pub fn replaced(&self) {
        let mut hand = self.0.lock().unwrap();
        hand.replaced = Some(Instant::now());
        let way = hand.way();
        hand.look(way.line);
    }
}

impl Hand {
    /// Look at the connection until nothing waits for it any more.
    fn look(&mut self, line: Line<On>) {
        if self.looks || !self.waits(line) {
            return;
        }
        let weak = self.me.clone();
        let looks = thread::Builder::new().name("typing".into()).spawn(move || {
            let mut wait = LOOK;
            loop {
                thread::sleep(wait);
                let Some(hand) = weak.upgrade() else {
                    return;
                };
                let mut hand = hand.lock().unwrap();
                let way = hand.way();
                hand.go(&way);
                if !hand.waits(way.line) {
                    hand.looks = false;
                    return;
                }
                let gone = way.line.away.filter(|it| it.1.is_none());
                let long = gone.is_some_and(|it| now_ms().saturating_sub(it.0) > KEPT_MS);
                wait = if long { LOOK_LATER } else { LOOK };
            }
        });
        self.looks = looks.is_ok();
    }
    fn waits(&self, line: Line<On>) -> bool {
        self.typing.busy(line) || self.just_replaced()
    }

    fn just_replaced(&self) -> bool {
        self.replaced.is_some_and(|at| at.elapsed() < STATUS)
    }

    fn way(&mut self) -> Way {
        let Ok(host) = access(&self.manager, &self.host) else {
            let since = self.gone.filter(|it| it.1.is_none());
            let since = since.map_or_else(now_ms, |it| it.0);
            self.gone = Some((since, None));
            return Way {
                host: None,
                line: Line {
                    open: None,
                    away: self.gone,
                },
                numbers: false,
                seen: self.seen,
            };
        };
        if let Some((_, back @ None)) = &mut self.gone {
            *back = Some(now_ms());
        }
        let snapshot = host.snapshot();
        let status = snapshot.status;
        let target = InputTarget {
            config_generation: status.config_generation,
            link_generation: status.link_generation,
        };
        let target = (target, host.owner());
        // A new connection first brings the screen, so that the person sees where it goes.
        // The name alone can also change, such as when its computer leaves the Ring: then none comes.
        let screen = self.output.screen();
        let drawn = match self.drawn {
            Some((on, before)) if on != target && screen <= before => {
                let first = self.undrawn.filter(|it| it.0 == target);
                let first = first.unwrap_or((target, Instant::now()));
                self.undrawn = Some(first);
                first.1.elapsed() > SCREEN
            }
            _ => true,
        };
        let open = (status.usable() && !status.interrupted && drawn).then_some(target);
        // Just after a new screen the status may still name the connection before.
        let named = self.drawn.is_none_or(|it| it.0 != target) || !self.just_replaced();
        if open.is_some() && named {
            self.drawn = Some((target, screen));
        }
        let info = snapshot.terminals.as_ref();
        let info = info.and_then(|it| it.iter().find(|it| it.terminal == self.id));
        self.seen = info.map_or(self.seen, Seen::of);
        Way {
            host: Some(host),
            line: Line {
                open,
                // `None` is before any time.
                away: status.away.max(self.gone),
            },
            numbers: status.daemon_capabilities.iter().any(|it| it == cap::TYPED),
            seen: self.seen,
        }
    }

    fn notice(&mut self, text: String) {
        self.told = text == KEPT;
        self.output
            .push(|queue| queue.events.push(Event::Status(text)));
    }

    /// Do what can be done now.
    fn go(&mut self, way: &Way) {
        if !self.take_back() {
            return;
        }
        let mut step = self.answered(way);
        loop {
            match step.unwrap_or_else(|| self.typing.step(now_ms(), way.line)) {
                Step::Nothing => {
                    if self.told {
                        self.notice(CONNECTED.into());
                    }
                    return;
                }
                Step::Wait => break,
                Step::Ask(target) => {
                    self.ask(way, target);
                    break;
                }
                Step::Send(target, piece) => {
                    self.typing.sent(target);
                    self.send(way, target, piece);
                    if !self.take_back() {
                        return;
                    }
                }
                Step::Lost(why, part) => self.notice(lost(why, part)),
            }
            step = None;
        }
        if !self.told && self.typing.holds() && way.line.open.is_none() {
            self.notice(KEPT.into());
        }
    }

    fn send(&self, way: &Way, target: On, piece: Piece) {
        let Some(host) = &way.host else {
            return;
        };
        let (me, back) = (self.me.clone(), self.back.clone());
        let writer = self.typing.writer;
        let n = piece.n;
        let refused = move |error| {
            back.lock().unwrap().push((n, error));
            // It can come before `send` returns, or much later: then nobody looks any more.
            let _ = thread::Builder::new().name("typing".into()).spawn(move || {
                let Some(hand) = me.upgrade() else {
                    return;
                };
                let mut hand = hand.lock().unwrap();
                let way = hand.way();
                hand.go(&way);
                hand.look(way.line);
            });
        };
        host.term_typing(self.id, piece.text, Stroke { writer, n }, target.0, refused);
    }

    /// Take back what was refused. `false`: it is refused for good, and the person knows.
    fn take_back(&mut self) -> bool {
        let back = std::mem::take(&mut *self.back.lock().unwrap());
        for (n, error) in back {
            if !passing(&error) {
                self.typing.forget();
                self.notice(format!("{NOT_SENT}: {}", crate::label(&error.message)));
                return false;
            }
            let unknown = matches!(
                error.code,
                HostErrorCode::Timeout | HostErrorCode::Indeterminate
            );
            self.typing.came_back(n, !unknown);
        }
        true
    }

    fn ask(&mut self, way: &Way, target: On) {
        let Some(host) = &way.host else {
            return;
        };
        if let Some((at, answer)) = &self.asked
            && at.elapsed() < ANSWER
            && answer.lock().unwrap().0 == target
        {
            return;
        }
        // The answer can come before this call returns, so it is only put down here.
        let answer = Arc::new(Mutex::new((target, None)));
        self.asked = Some((Instant::now(), answer.clone()));
        let put = move |it| answer.lock().unwrap().1 = Some(it);
        // Without the numbers the Host cannot tell, as an older one. After any answer at least the
        // list is the current one.
        let told = move |reply: Result<serde_json::Value, HostError>| match reply {
            Err(error) if passing(&error) => put(Err(())),
            reply => {
                let arrived = reply.ok().and_then(|it| serde_json::from_value(it).ok());
                let arrived = arrived.map(|it: Arrived| (it.last, it.seen));
                put(Ok(arrived.unzip()));
            }
        };
        if way.numbers {
            let writer = self.typing.writer;
            host.term_typed(self.id, writer, Box::new(told));
        } else {
            host.reply_status(self.id, Vec::new(), Box::new(told));
        }
    }

    fn answered(&mut self, way: &Way) -> Option<Step<On>> {
        let (target, answer) = *self.asked.as_ref()?.1.lock().unwrap();
        let answer = answer?;
        self.asked = None;
        let (last, seen) = answer.ok()?;
        let seen = seen.unwrap_or(way.seen);
        Some(self.typing.answer(now_ms(), target, last, seen, way.line))
    }
}

/// The connection is at fault, not what was sent.
fn passing(error: &HostError) -> bool {
    use HostErrorCode::{Busy, Indeterminate, Offline, Timeout};
    matches!(error.code, Offline | Timeout | Busy | Indeterminate)
}
