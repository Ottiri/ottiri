//! What arrives of the typing of one person, whatever the connection does.

use super::*;
use proptest::prelude::*;

const TICK: u64 = 100;

enum Sent {
    /// … over this connection.
    Input(Stroke, String, u64),
    Ask,
}

/// One view, its connections, and the session behind them.
struct World {
    now: u64,
    typing: Typing<u32>,
    /// The Host knows the numbers.
    numbers: bool,
    // The connection: its name, what is on its way, and whether anything moves.
    open: u32,
    way: Vec<Sent>,
    moves: bool,
    /// Until when what is sent is refused, and how long the view does not hear of it.
    refuses: (u64, u64),
    back: Vec<(u64, u64)>,
    /// The view has noticed.
    away: Option<(u64, Option<u64>)>,
    // The session.
    writers: Writers,
    seen: Seen,
    wrote: Vec<u32>,
    /// What the list in the window says.
    listed: Seen,
    typed: u32,
    /// A word is typed as soon as the connection is back, before the new screen is seen.
    at_once: bool,
    lost: Vec<(Why, u32)>,
}

impl World {
    fn new(numbers: bool) -> Self {
        let seen = Seen {
            run: Some(7),
            asks: None,
        };
        Self {
            now: 1_000_000,
            typing: Typing::default(),
            numbers,
            open: 1,
            way: vec![],
            moves: true,
            refuses: (0, 0),
            back: vec![],
            away: None,
            writers: Writers::default(),
            seen,
            wrote: vec![],
            listed: seen,
            typed: 0,
            at_once: false,
            lost: vec![],
        }
    }

    fn line(&self) -> Line<u32> {
        let gone = self.away.is_some_and(|it| it.1.is_none());
        Line {
            open: (!gone).then_some(self.open),
            away: self.away,
        }
    }

    fn types(&mut self, count: u32) {
        let words: Vec<String> = (0..count)
            .map(|it| format!("{} ", self.typed + it))
            .collect();
        let line = self.line();
        let pieces = words.iter().map(String::as_str);
        let kept = self.typing.add(pieces, self.now, self.listed, line);
        self.typed += count;
        if !kept {
            self.lost.push((Why::TooLong, self.typed));
        }
        self.look();
    }

    fn take(&mut self, step: Step<u32>) -> bool {
        match step {
            Step::Nothing | Step::Wait => return false,
            Step::Ask(_) => {
                if self.now >= self.refuses.0 && !self.way.iter().any(|it| matches!(it, Sent::Ask))
                {
                    self.way.push(Sent::Ask);
                }
                return false;
            }
            Step::Send(open, piece) => {
                let writer = self.typing.writer;
                let stroke = Stroke { writer, n: piece.n };
                self.typing.sent(open);
                if self.now < self.refuses.0 {
                    self.back.push((self.now + self.refuses.1, piece.n));
                } else {
                    self.way.push(Sent::Input(stroke, piece.text, open.into()));
                }
            }
            Step::Lost(why, _) => self.lost.push((why, self.typed)),
        }
        true
    }

    fn look(&mut self) {
        loop {
            let step = self.typing.step(self.now, self.line());
            if !self.take(step) {
                return;
            }
        }
    }

    fn arrive(&mut self, count: usize) {
        for sent in self.way.drain(..count).collect::<Vec<_>>() {
            match sent {
                Sent::Input(stroke, text, on) => {
                    if !self.numbers || self.writers.is_new(stroke, on) {
                        self.writers.wrote(stroke, on);
                        self.wrote.push(text.trim().parse().unwrap());
                    }
                }
                Sent::Ask => {
                    // The answers come in the order of what was sent.
                    for (_, n) in std::mem::take(&mut self.back) {
                        self.typing.came_back(n, true);
                    }
                    let (writer, on) = (self.typing.writer, self.open.into());
                    let last = self.numbers.then(|| self.writers.asks(writer, on));
                    let (now, line, seen) = (self.now, self.line(), self.seen);
                    let step = self.typing.answer(now, self.open, last, seen, line);
                    self.take(step);
                    self.listed = seen;
                }
            }
        }
    }

    fn pass(&mut self, ms: u64) {
        for _ in 0..ms / TICK {
            self.now += TICK;
            let now = self.now;
            for (_, n) in self.back.extract_if(.., |it| it.0 <= now) {
                self.typing.came_back(n, true);
            }
            if self.moves {
                self.arrive(self.way.len());
                if self.away.is_none_or(|it| it.1.is_some()) {
                    self.listed = self.seen;
                }
            }
            self.look();
        }
    }

    /// Nothing moves for `ms`; the view notices after `notices`. `cut`: the connection is then
    /// replaced, and of what was on its way only `got` pieces had arrived. The old connection can
    /// also bring the rest `late`: so many ticks after the new one is there.
    /// What is on the way to the Host refuses for `lead` before the view notices, and for
    /// `again` after it is over.
    fn outage(
        &mut self,
        ms: u64,
        notices: u64,
        (lead, again, hears): (u64, u64, u64),
        cut: Option<(usize, Option<u64>)>,
        types: &[(u64, u32)],
    ) {
        self.moves = false;
        let begin = self.now;
        while self.now < begin + notices + ms {
            let at = self.now - begin;
            if at == notices.saturating_sub(lead) {
                self.refuses = (begin + notices + ms, hears);
            }
            if at == notices {
                self.away = Some((self.now, None));
            }
            for (_, count) in types.iter().filter(|it| it.0 * TICK == at) {
                self.types(*count);
            }
            self.pass(TICK);
        }
        let (mut rest, mut later) = (vec![], 0);
        if let Some((got, late)) = cut {
            let got = got.min(self.way.len());
            self.arrive(got);
            rest = std::mem::take(&mut self.way);
            rest.retain(|it| late.is_some() && matches!(it, Sent::Input(..)));
            // An older Host takes what an old connection brings whenever it comes.
            later = late.filter(|_| self.numbers).unwrap_or(0);
            self.open += 1;
        }
        // It can be over before anybody noticed.
        let since = self
            .away
            .filter(|it| it.1.is_none())
            .map_or(self.now, |it| it.0);
        self.away = Some((since, Some(self.now)));
        self.refuses = (self.now + again, hears);
        self.moves = true;
        if self.at_once && self.listed != self.seen {
            self.types(1);
        }
        self.look();
        // The new connection is slower than the end of the old one, or faster.
        self.pass(later * TICK);
        let new = std::mem::replace(&mut self.way, rest);
        self.way.extend(new);
        self.pass(again + 2_000);
    }
}

/// Ticks: how long before the view notices something is refused, and how long after the end.
fn refusals() -> impl Strategy<Value = (u64, u64)> {
    (0..6u64, 0..6u64).prop_map(|(lead, again)| (lead * TICK, again * TICK))
}

fn cut() -> impl Strategy<Value = Option<(usize, Option<u64>)>> {
    prop::option::of((0..30usize, prop::option::of(0..8u64)))
}

fn keys() -> impl Strategy<Value = Vec<(u64, u32)>> {
    prop::collection::vec((0..90u64, 1..5u32), 0..25)
}

proptest! {
    /// After short outages everything is there, once and in its order, whether the connection
    /// came back or was replaced, and whatever of it had arrived.
    #[test]
    fn typing_survives_short_outages(
        outages in prop::collection::vec((0..=49u64, 1..30u64, refusals(), cut(), keys()), 1..5),
    ) {
        let mut world = World::new(true);
        world.types(3);
        for (ms, notices, (lead, again), cut, keys) in outages {
            world.outage(ms * TICK, notices * TICK, (lead, again, TICK), cut, &keys);
        }
        world.types(2);
        world.pass(1_000);
        prop_assert_eq!(world.lost, vec![]);
        prop_assert_eq!(world.wrote, (0..world.typed).collect::<Vec<_>>());
    }

    /// Whatever happens: nothing twice and nothing out of order, nothing typed in an outage that
    /// was too long, and nothing into a question or a run that the person had not seen. What is
    /// missing was either reported, or an older Host cannot tell.
    #[test]
    fn nothing_comes_late_or_twice(
        numbers in any::<bool>(),
        ms in 0..120u64, notices in 1..30u64,
        (lead, again) in refusals(), hears in 1..4u64,
        cut in cut(), keys in keys(),
        change in prop::option::of(any::<bool>()), asked in any::<bool>(),
        idle in any::<bool>(), at_once in any::<bool>(),
    ) {
        let mut world = World::new(numbers);
        // The person answers a question, and another one can take its place.
        world.seen.asks = asked.then_some(Question::Prompt(0));
        world.listed = world.seen;
        world.types(3);
        world.pass(if idle { 8_000 } else { 1_000 });
        match change {
            Some(true) => world.seen.asks = Some(Question::Prompt(1)),
            // The Host was started again, and knows no numbers.
            Some(false) => {
                world.seen.run = Some(8);
                world.writers = Writers::default();
            }
            None => {}
        }
        // On the connection that was there it is a key like any other.
        world.at_once = at_once && change.is_some() && cut.is_some();
        // Without a new connection, what was sent before the outage was noticed still arrives.
        world.outage(ms * TICK, notices * TICK, (lead, again, hears * TICK), cut, &keys);
        let typed = world.typed;
        let sent: u32 = 3 + keys.iter().filter(|it| it.0 < notices).map(|it| it.1).sum::<u32>();
        prop_assert!(world.wrote.is_sorted_by(|a, b| a < b), "{:?}", world.wrote);
        let arrived = world.wrote.len() as u32;
        if ms * TICK > KEPT_MS || change.is_some() {
            prop_assert!(world.wrote.iter().all(|it| *it < sent), "{:?} of {}", world.wrote, sent);
        }
        if arrived < typed && (numbers || sent == 3) {
            prop_assert!(!world.lost.is_empty(), "{arrived} of {typed} and not a word");
        }
        if arrived == typed && (idle || change != Some(false)) {
            prop_assert_eq!(&world.lost, &vec![]);
        }
        // The next words are typed on the screen as it is now.
        world.types(1);
        world.pass(1_000);
        prop_assert_eq!(world.wrote.last(), Some(&typed));
    }
}
