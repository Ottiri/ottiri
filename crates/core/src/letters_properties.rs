//! Agents of each kind, on three Hosts, get messages, write to each other, stop, crash and start again.
//! Beside the [`Book`]s the test keeps what truly came out of each message, which no Host sees.

use super::*;
use proptest::prelude::*;
use std::collections::VecDeque;

const HOSTS: [&str; 3] = ["a", "b", "c"];
/// The text of what Ottiri says itself.
const NOTE: u32 = 9;
/// In turn on each Host. The first one is the project manager of the others.
const AGENTS: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    /// Names each message when it gets it, and at the end what it has read and what waits.
    Claude,
    /// Names all messages of the session at the end, and nothing before.
    Codex,
    /// Names the message that began a turn, and at the end what it has read.
    Pi,
    /// Says only that it works and that it is done.
    Mute,
}

#[derive(Clone, Copy, Debug)]
enum Outcome {
    Arrives,
    /// It arrives, and the sender does not hear of it.
    AnswerLost,
    Never,
    Refused,
    /// It waits there for a free input, and is not typed.
    Back,
}

#[derive(Clone, Debug)]
enum Step {
    /// From the Conversation, or typed in the Terminal.
    User {
        to: usize,
        text: u32,
        typed: bool,
    },
    Sends {
        from: usize,
        to: usize,
        text: u32,
    },
    /// What is on its way gets there.
    Lands {
        which: usize,
        how: Outcome,
    },
    /// The turn takes up what came meanwhile.
    Tool(usize),
    Starts(usize),
    Ends {
        who: usize,
        broke: Option<TurnBroke>,
        works: bool,
        /// The Host sees on the screen that it is over, and the report comes later.
        seen: bool,
    },
    /// What the agent left running is over. `wakes`: it goes on with the result. Else it can have lost
    /// its project manager meanwhile.
    WorkOver {
        who: usize,
        wakes: bool,
        managed: bool,
    },
    Needs(usize),
    /// It needs the user, who answers while the turn goes on. `reads`: that turn takes it up. `early`: they
    /// had typed something before.
    Answers {
        who: usize,
        early: bool,
        reads: bool,
        typed: bool,
    },
    Done(usize),
    /// It says in its own words that it is done.
    Says(usize),
    Note(usize),
    Exits(usize),
    /// The user closes it, and a new one takes its place.
    Closes(usize),
    Restarts(usize),
    Asks {
        host: usize,
        lost: bool,
    },
    /// That Host tells its agents what came back. `waited`: they found it out themselves.
    TellsBack {
        host: usize,
        waited: bool,
    },
    Time(u64),
}

fn step() -> impl Strategy<Value = Step> {
    let who = || 0..AGENTS;
    let how = prop_oneof![
        5 => Just(Outcome::Arrives),
        1 => Just(Outcome::AnswerLost),
        1 => Just(Outcome::Never),
        1 => Just(Outcome::Refused),
        2 => Just(Outcome::Back),
    ];
    let broke = prop_oneof![
        8 => Just(None),
        1 => Just(Some(TurnBroke::Failed)),
        1 => Just(Some(TurnBroke::Aborted)),
    ];
    prop_oneof![
        3 => (who(), 0u32..2, any::<bool>()).prop_map(|(to, text, typed)| Step::User { to, text, typed }),
        6 => (who(), who(), 0u32..2).prop_map(|(from, to, text)| Step::Sends { from, to, text }),
        7 => (0usize..8, how).prop_map(|(which, how)| Step::Lands { which, how }),
        3 => who().prop_map(Step::Tool),
        7 => who().prop_map(Step::Starts),
        7 => (who(), broke, prop::bool::weighted(0.2), prop::bool::weighted(0.3))
            .prop_map(|(who, broke, works, seen)| Step::Ends { who, broke, works, seen }),
        2 => (who(), any::<bool>(), prop::bool::weighted(0.7))
            .prop_map(|(who, wakes, managed)| Step::WorkOver { who, wakes, managed }),
        1 => who().prop_map(Step::Needs),
        4 => (who(), any::<bool>(), any::<bool>(), any::<bool>())
            .prop_map(|(who, early, reads, typed)| Step::Answers { who, early, reads, typed }),
        1 => who().prop_map(Step::Done),
        2 => who().prop_map(Step::Says),
        3 => who().prop_map(Step::Note),
        1 => who().prop_map(Step::Exits),
        1 => who().prop_map(Step::Closes),
        1 => (0..HOSTS.len()).prop_map(Step::Restarts),
        3 => (0..HOSTS.len(), prop::bool::weighted(0.2)).prop_map(|(host, lost)| Step::Asks { host, lost }),
        2 => (0..HOSTS.len(), prop::bool::weighted(0.3))
            .prop_map(|(host, waited)| Step::TellsBack { host, waited }),
        5 => prop::sample::select(vec![50u64, 1_600, 6_000, 20_000, 120_000]).prop_map(Step::Time),
    ]
}

/// One gives the work to a second, and that one to a third.
fn chain() -> impl Strategy<Value = Vec<Step>> {
    Just((0..AGENTS).collect::<Vec<_>>())
        .prop_shuffle()
        .prop_map(|who| {
            let lands = Step::Lands {
                which: 0,
                how: Outcome::Arrives,
            };
            let sends = |from, to| Step::Sends { from, to, text: 0 };
            vec![
                Step::User {
                    to: who[0],
                    text: 0,
                    typed: false,
                },
                Step::Starts(who[0]),
                sends(who[0], who[1]),
                lands.clone(),
                Step::Starts(who[1]),
                sends(who[1], who[2]),
                lands,
            ]
        })
}

/// The message of one comes back, when it has ended its turn.
fn back() -> impl Strategy<Value = Vec<Step>> {
    Just((0..AGENTS).collect::<Vec<_>>())
        .prop_shuffle()
        .prop_map(|who| {
            vec![
                Step::User {
                    to: who[0],
                    text: 0,
                    typed: false,
                },
                Step::Starts(who[0]),
                Step::Sends {
                    from: who[0],
                    to: who[1],
                    text: 0,
                },
                Step::Lands {
                    which: 0,
                    how: Outcome::Back,
                },
                Step::Ends {
                    who: who[0],
                    broke: None,
                    works: false,
                    seen: false,
                },
            ]
        })
}

type Roots = BTreeSet<usize>;

#[derive(Clone, Debug)]
struct Message {
    id: Uuid,
    print: Print,
    /// The requests that it came out of.
    roots: Roots,
    /// The request that it is.
    asks: Option<usize>,
    /// It came in the last moment: the agent's record does not have it yet.
    fresh: bool,
    /// The agent's hook named it.
    hooked: bool,
    /// The user typed it while this turn went on.
    during: bool,
    /// And after the agent had said that it needs them.
    after: bool,
}

#[derive(Clone, Debug)]
struct Agent {
    kind: Kind,
    id: Uuid,
    queue: VecDeque<Message>,
    /// What the running turn has read.
    turn: Option<Vec<Message>>,
    works: Roots,
    /// For what it said that it needs the user.
    held: Roots,
    /// What it had needed the user for, before the running turn.
    goes_on: Roots,
    /// It said so in this turn, and has no answer yet.
    waits: bool,
    /// When it said that, while the user can still say that it is done.
    needs: Option<u64>,
    /// For what its project manager is still to be told.
    note: Option<Roots>,
    record: Vec<Print>,
    /// How often it began a new one.
    records: u32,
    turns: usize,
    /// The report of the last turn, which the Host did not get yet.
    late: Option<End>,
    /// What that one proves as an answer, when it goes on with a request that the Host knows then.
    late_answers: Vec<usize>,
    /// What that turn had read.
    late_read: Vec<Uuid>,
    /// The words that it said, and not told yet.
    words: Vec<Said>,
    /// What it said in its last turn for its project manager.
    report: Option<String>,
    /// The user heard how that turn ended, or ended it.
    settled: bool,
    /// The first request that the last turn had read.
    asked: Option<usize>,
}

#[derive(Clone, Debug)]
struct Said {
    text: String,
    /// Something came after them.
    older: bool,
    turn: usize,
    /// The requests of this agent that its turn belonged to, when its Host can know them all.
    of: Option<Roots>,
}

struct Request {
    home: usize,
    print: Option<Print>,
    at: u64,
    /// The messages that one turn read are one: the first of them.
    with: usize,
    /// It answers what the agent needed.
    answer: bool,
    /// The user must hear of it.
    due: bool,
    heard: bool,
}

struct World {
    now: u64,
    ids: u128,
    books: [Book; 3],
    /// That Host keeps no receipts, and nobody sees what its agents pass on.
    old: Option<usize>,
    /// That one keeps receipts, and does not say in them what waits and what came back.
    silent: Option<usize>,
    /// The letters that it got and that no turn there ended after.
    plain: BTreeMap<Uuid, usize>,
    agents: Vec<Agent>,
    flying: Vec<(usize, usize, Message)>,
    /// What came back, and its sender does not know that.
    back: Vec<Message>,
    requests: Vec<Request>,
    by_id: BTreeMap<Uuid, usize>,
    finished: BTreeSet<Uuid>,
    /// Checks whose words are told also where an agent has several requests at a time. Which of them it
    /// speaks of is a guess then, and a wrong one is no fault.
    exact: bool,
}

fn host(agent: usize) -> usize {
    agent % HOSTS.len()
}

impl World {
    fn new(kinds: &[Kind], old: Option<usize>) -> World {
        let agent = |(n, kind): (usize, &Kind)| Agent {
            kind: *kind,
            id: Uuid::from_u128(0xa000 + n as u128),
            queue: VecDeque::new(),
            turn: None,
            works: Roots::new(),
            held: Roots::new(),
            goes_on: Roots::new(),
            waits: false,
            needs: None,
            note: None,
            record: Vec::new(),
            records: 0,
            turns: 0,
            late: None,
            late_answers: Vec::new(),
            late_read: Vec::new(),
            words: Vec::new(),
            report: None,
            settled: false,
            asked: None,
        };
        // Here every Host answers in the end.
        let mut books: [Book; 3] = Default::default();
        books.iter_mut().for_each(|it| it.limits.gone = u64::MAX);
        World {
            now: 1_000_000_000,
            ids: 1,
            books,
            old,
            silent: None,
            plain: BTreeMap::new(),
            agents: kinds.iter().enumerate().map(agent).collect(),
            flying: Vec::new(),
            back: Vec::new(),
            requests: Vec::new(),
            by_id: BTreeMap::new(),
            finished: BTreeSet::new(),
            exact: false,
        }
    }

    fn id(&mut self) -> Uuid {
        self.ids += 1;
        Uuid::from_u128(self.ids)
    }

    fn book(&mut self, agent: usize) -> &mut Book {
        &mut self.books[host(agent)]
    }

    /// Each request that something is still to come out of.
    fn open(&self) -> Roots {
        let mut all = Roots::new();
        for a in &self.agents {
            let read = a.turn.iter().flatten();
            a.queue
                .iter()
                .chain(read)
                .for_each(|m| all.extend(&m.roots));
            all.extend(&a.works);
            all.extend(&a.held);
            all.extend(a.note.iter().flatten());
        }
        self.flying
            .iter()
            .for_each(|(_, _, m)| all.extend(&m.roots));
        self.back.iter().for_each(|m| all.extend(&m.roots));
        all
    }

    fn request(&mut self, home: usize, id: Uuid, answer: bool) -> usize {
        let (n, at) = (self.requests.len(), self.now);
        let request = Request {
            home,
            print: None,
            at,
            with: n,
            answer,
            due: false,
            heard: false,
        };
        self.requests.push(request);
        if !self.exact && home < AGENTS && self.several(home) {
            let words = self.agents[home].words.iter_mut();
            words.for_each(|it| it.of = None);
        }
        self.by_id.insert(id, n);
        n
    }

    /// More than one request of `who` has no end yet. One that failed can still go on.
    fn several(&self, who: usize) -> bool {
        let ended = self.finished.iter().filter_map(|id| self.by_id.get(id));
        let ended: Roots = ended.copied().collect();
        let all = self.requests.iter().enumerate();
        all.filter(|(n, r)| r.home == who && !r.answer && !ended.contains(n))
            .count()
            > 1
    }

    /// The Host can know of it.
    fn known(&mut self, n: usize) {
        self.requests[n].due = !self.requests[n].answer;
    }

    fn roots(&self, who: usize) -> Roots {
        let read = self.agents[who].turn.iter().flatten();
        read.flat_map(|m| m.roots.iter().copied()).collect()
    }

    /// The project manager does not hear for the user of what they asked `who` themselves.
    fn of_others(&self, who: usize, roots: &Roots) -> Roots {
        let other = |n: &&usize| self.requests[**n].home != who;
        roots.iter().filter(other).copied().collect()
    }

    fn is_old(&self, who: usize) -> bool {
        self.old == Some(host(who))
    }

    fn user(&mut self, to: usize, text: u32, typed: bool) {
        if self.is_old(to) {
            return;
        }
        // Nobody can know what was typed there.
        let typed = typed && self.agents[to].kind != Kind::Mute;
        let id = self.id();
        let terminal = self.agents[to].id;
        let answers = self.books[host(to)].answers(terminal, self.now);
        let n = self.request(to, id, answers);
        // Before the Host hears of a message, nothing waits for it. Behind another message an answer gets a
        // turn of its own, and is a request with an end of its own.
        let a = &self.agents[to];
        let heard = !typed || (a.turn.is_some() && a.kind == Kind::Claude);
        let heard = heard && a.queue.is_empty();
        let runs = a.turn.is_some();
        let mut roots = if heard { a.held.clone() } else { Roots::new() };
        if runs && (!typed || a.kind == Kind::Claude) {
            // The running turn has its answer: it waits for nothing more when it ends. Where nobody
            // knows yet whose request that is, the message is one of its own.
            roots = std::mem::take(&mut self.agents[to].held);
            roots.retain(|_| answers);
        }
        roots.insert(n);
        // A text that stood in the record before is taken for that one.
        let text = text + 10 * self.agents[to].records;
        // Equal texts of the two kinds cannot be told apart, and need not.
        let print = (text, if typed { "typed" } else { "user" }.to_string());
        self.requests[n].print = Some(print.clone());
        let message = Message {
            id,
            print: print.clone(),
            roots,
            asks: Some(n),
            fresh: true,
            hooked: false,
            during: typed && runs,
            after: typed && runs && self.agents[to].waits,
        };
        let (terminal, now) = (self.agents[to].id, self.now);
        if !typed || self.agents[to].kind == Kind::Claude {
            self.agents[to].waits = false;
        }
        if typed {
            self.book(to).writes(terminal, now);
        } else {
            self.known(n);
            self.book(to).user_says(terminal, id, print.clone(), now);
            let needs = self.agents[to].needs;
            let counts = |at| self.books[host(to)].spoke_since(&terminal, at);
            assert!(
                needs.is_none_or(counts),
                "what it needed stands after the answer"
            );
        }
        let a = &mut self.agents[to];
        a.queue.push_back(message);
        if a.turn.is_some() && a.kind == Kind::Claude {
            a.queue.back_mut().unwrap().hooked = true;
            self.known(n);
            self.hook(to, Some(print), false, id);
        }
    }

    fn hook(&mut self, who: usize, message: Option<Print>, by_itself: bool, id: Uuid) {
        let (terminal, now) = (self.agents[who].id, self.now);
        self.new_turn(who, by_itself);
        self.book(who)
            .begins(terminal, message, by_itself, || id, now);
    }

    /// The Host hears of the running turn. When that is a new one, what was said before it is another
    /// matter, unless it goes on `by_itself`.
    fn new_turn(&mut self, who: usize, by_itself: bool) {
        let a = &mut self.agents[who];
        let book = &self.books[host(who)];
        if book.sessions.get(&a.id).is_none_or(|s| !s.turn) {
            a.settled = false;
            a.report = a.report.take().filter(|_| by_itself && a.note.is_some());
        }
    }

    fn sends(&mut self, from: usize, to: usize, text: u32, mut roots: Roots, note: bool) {
        if self.is_old(from) {
            roots.clear();
        }
        let id = self.id();
        let print = (text, format!("from {from}"));
        let message = Message {
            id,
            print: print.clone(),
            roots,
            asks: None,
            fresh: true,
            hooked: false,
            during: false,
            after: false,
        };
        let (me, other, now) = (self.agents[from].id, self.agents[to].id, self.now);
        let target = match host(from) == host(to) {
            true => To::Here(other),
            false => To::Host(HOSTS[host(to)].to_string()),
        };
        self.book(from)
            .sends(me, id, target, Some(print), note, now);
        self.flying.push((from, to, message));
    }

    fn lands(&mut self, which: usize, how: Outcome) {
        if self.flying.is_empty() {
            return;
        }
        let (from, to, message) = self.flying.remove(which % self.flying.len());
        let (id, now, terminal) = (message.id, self.now, self.agents[to].id);
        let away = host(from) != host(to);
        let waits = matches!(how, Outcome::Back) && !self.is_old(from) && !self.is_old(to);
        match how {
            Outcome::Refused if !away => self.book(to).returned(id),
            Outcome::Never | Outcome::Back if !away => {
                self.book(to).dropped(id, ReturnReason::NotReady, now);
                self.comes_back(message);
            }
            Outcome::Back if waits => {
                let print = Some(message.print.clone());
                let new = self.book(to).arrives(id, None, terminal, print, now);
                assert!(new);
                self.book(to).dropped(id, ReturnReason::NotReady, now);
                if self.silent != Some(host(to)) {
                    self.comes_back(message);
                }
            }
            Outcome::Never | Outcome::Refused | Outcome::Back => {}
            _ => {
                if away {
                    let new =
                        self.book(to)
                            .arrives(id, None, terminal, Some(message.print.clone()), now);
                    assert!(new);
                }
                self.gets(to, message);
            }
        }
        if away && self.is_old(to) && matches!(how, Outcome::Arrives) {
            let follow = Follow {
                from: self.agents[from].id,
                to: terminal.to_string(),
                reply: Some(id),
                at: now,
            };
            self.book(from).follows(id, follow);
            self.plain.insert(id, to);
        } else if away {
            self.book(from).landed(id, matches!(how, Outcome::Refused));
            if waits {
                self.book(from).waits_there(id, id);
            }
        }
    }

    fn gets(&mut self, to: usize, message: Message) {
        let now = self.now;
        self.book(to).handed(message.id, now);
        let print = message.print.clone();
        self.agents[to].queue.push_back(message);
        if self.agents[to].turn.is_some() && self.agents[to].kind == Kind::Claude {
            self.agents[to].queue.back_mut().unwrap().hooked = true;
            let id = self.id();
            self.hook(to, Some(print), false, id);
        }
    }

    /// Of its own notes Ottiri tells nobody.
    fn comes_back(&mut self, message: Message) {
        if message.print.0 != NOTE {
            self.back.push(message);
        }
    }

    fn tells_back(&mut self, n: usize, waited: bool) {
        let now = self.now;
        for it in self.books[n].backs() {
            let at = self.back.iter().position(|m| m.id == it.letter);
            let mut message = self.back.remove(at.expect("told twice, or of a note"));
            let Some(who) = self.agents.iter().position(|a| a.id == it.by) else {
                self.books[n].back_unheard(it.letter);
                continue;
            };
            assert_eq!(host(who), n, "only the Host of the sender tells it");
            if waited {
                self.books[n].returned_there(it.reply);
                self.books[n].returned(it.letter);
                continue;
            }
            (message.id, message.print) = (self.id(), (NOTE, "from ottiri".to_string()));
            (message.fresh, message.hooked) = (true, false);
            let print = Some(message.print.clone());
            self.books[n].tells_back(it.by, &[it.letter], message.id, print, now);
            self.gets(who, message);
            self.books[n].returned(it.letter);
        }
        assert_eq!(self.books[n].backs(), [], "told once");
    }

    fn reads(&mut self, who: usize, all: bool) {
        let a = &mut self.agents[who];
        let n = if all { a.queue.len() } else { 1 };
        let new: Vec<Message> = a.queue.drain(..n).collect();
        a.record.extend(new.iter().map(|m| m.print.clone()));
        if a.turn.is_some() && new.iter().any(|m| m.asks.is_some()) {
            // Whether the turn had those already when it spoke, nobody knows.
            let words = a.words.iter_mut().filter(|it| it.turn == a.turns);
            words.for_each(|it| it.of = None);
        }
        a.turn.get_or_insert_default().extend(new);
    }

    fn reports(&mut self, who: usize) {
        if let Some(end) = self.agents[who].late.take() {
            let (id, now, terminal) = (self.id(), self.now, self.agents[who].id);
            let answers = std::mem::take(&mut self.agents[who].late_answers);
            let read = std::mem::take(&mut self.agents[who].late_read);
            let book = self.book(who);
            let read: Vec<Uuid> = read
                .into_iter()
                .filter(|id| book.items.contains_key(id))
                .collect();
            let needs = book.sessions.get(&terminal).is_some_and(|s| s.needs);
            if book.answers(terminal, now) || (needs && book.is_for_open(&read, now)) {
                answers
                    .into_iter()
                    .for_each(|n| (self.requests[n].answer, self.requests[n].due) = (true, false));
            }
            let asked = self.agents[who].asked;
            asked.into_iter().for_each(|n| _ = self.by_id.insert(id, n));
            self.book(who).ends(terminal, end, || id, now);
        }
    }

    /// A turn began: what comes of it is later than what `who` had said of the same request.
    fn goes_on(&mut self, who: usize) {
        let roots = self.roots(who);
        if roots.iter().any(|n| self.requests[*n].home == who) {
            self.more_comes(who);
        }
    }

    fn more_comes(&mut self, who: usize) {
        let words = self.agents[who].words.iter_mut();
        words.for_each(|it| it.older = true);
    }

    /// What it had said of these does not count for sure any more.
    fn drops_words(&mut self, who: usize, roots: &Roots) {
        let words = self.agents[who].words.iter_mut();
        let of = |it: &&mut Said| it.of.as_ref().is_some_and(|of| !of.is_disjoint(roots));
        words.filter(of).for_each(|it| it.of = None);
    }

    fn starts(&mut self, who: usize) {
        self.reports(who);
        let a = &mut self.agents[who];
        if a.turn.is_some() || a.queue.is_empty() {
            return;
        }
        a.turns += 1;
        if !a.held.is_empty() {
            // The Host hears of what was typed before only now, and takes it for the answer.
            let typed = a.queue.iter().filter(|m| !m.hooked && m.print.1 == "typed");
            typed
                .filter_map(|m| m.asks)
                .for_each(|n| self.requests[n].answer = true);
        }
        // It can have needed that before a restart, and for a request that its Host knows only by now.
        let front = a.queue.front().and_then(|m| m.asks);
        let terminal = a.id;
        if self.books[host(who)].answers(terminal, self.now) {
            front
                .into_iter()
                .for_each(|n| self.requests[n].answer = true);
        }
        let a = &mut self.agents[who];
        a.goes_on = std::mem::take(&mut a.held);
        a.waits = false;
        let queue = a.queue.iter_mut();
        queue.for_each(|m| (m.during, m.after) = (false, false));
        // Claude Code takes one, the others take all.
        let claude = a.kind == Kind::Claude;
        let left = std::mem::take(&mut a.works);
        self.reads(who, !claude);
        let first = &mut self.agents[who].turn.as_mut().unwrap()[0];
        first.roots.extend(left);
        let first = first.clone();
        self.goes_on(who);
        let print =
            matches!(self.agents[who].kind, Kind::Claude | Kind::Pi).then_some(first.print.clone());
        let id = self.id();
        // Codex: what the user typed is known by this id, if it is known at all.
        let typed = self.agents[who].turn.iter().flatten().find_map(|m| m.asks);
        if let Some(n) = typed {
            let mut read = self.agents[who].turn.iter().flatten();
            let named = self.agents[who].kind != Kind::Codex && first.asks == Some(n);
            if named || read.all(|m| m.print.1 == "typed") {
                self.known(n);
            }
            self.by_id.insert(id, n);
        }
        self.hook(who, print, false, id);
        self.names_queue(who);
    }

    /// The hook of each message that came before the turn began and is not in it.
    fn names_queue(&mut self, who: usize) {
        let queue = self.agents[who].queue.iter_mut();
        let new: Vec<Message> = queue
            .filter_map(|m| (!std::mem::replace(&mut m.hooked, true)).then(|| m.clone()))
            .collect();
        for m in new {
            m.asks.into_iter().for_each(|n| self.known(n));
            self.hook(who, Some(m.print), false, m.id);
        }
    }

    /// An older Host says that a turn of `who` is over, and not what it had read.
    fn ends_there(&mut self, who: usize) {
        if !self.is_old(who) {
            return;
        }
        self.plain.retain(|_, to| *to != who);
        let a = &mut self.agents[who];
        let read = a.turn.iter_mut().flatten();
        a.queue.iter_mut().chain(read).for_each(|m| m.roots.clear());
        a.works.clear();
    }

    fn ends(&mut self, who: usize, broke: Option<TurnBroke>, works: bool, seen: bool) {
        if self.agents[who].turn.is_some() {
            self.ends_there(who);
        }
        let Some(read) = self.agents[who].turn.take() else {
            return;
        };
        if std::mem::take(&mut self.agents[who].waits) && read.iter().any(|m| m.after) {
            // The answer was typed, and is known now.
            let (terminal, now) = (self.agents[who].id, self.now);
            let typed = read.iter().filter(|m| !m.hooked && m.print.1 == "typed");
            let typed: Vec<usize> = typed.filter_map(|m| m.asks).collect();
            if self.book(who).answers(terminal, now) {
                typed.iter().for_each(|n| self.requests[*n].answer = true);
            }
            self.agents[who].late_answers = typed;
            self.agents[who].late_read = read.iter().map(|m| m.id).collect();
            self.agents[who].held.clear();
            self.agents[who].needs = None;
        }
        let roots: Roots = read.iter().flat_map(|m| m.roots.iter().copied()).collect();
        if broke.is_some() {
            // The request can have stopped with that, and its words with it.
            self.agents[who]
                .words
                .iter_mut()
                .for_each(|it| it.of = None);
        }
        let asked: Vec<usize> = read.iter().filter_map(|m| m.asks).collect();
        self.new_turn(who, false);
        // What was typed in a turn with the answer belongs to that.
        let book = &self.books[host(who)];
        if book
            .sessions
            .get(&self.agents[who].id)
            .is_some_and(|s| s.answering)
        {
            let typed = read.iter().filter(|m| !m.hooked && m.print.1 == "typed");
            typed
                .filter_map(|m| m.asks)
                .for_each(|n| self.requests[n].answer = true);
        }
        for n in &asked {
            self.known(*n);
            self.requests[*n].with = self.requests[asked[0]].with;
        }
        if broke == Some(TurnBroke::Aborted) {
            // The user did that there themselves.
            let home = roots
                .iter()
                .chain(&self.agents[who].goes_on)
                .filter(|n| self.requests[**n].home == who);
            for n in home.copied().collect::<Vec<_>>() {
                self.requests[n].due = false;
            }
            // Which of them a mute one had read is not known.
            if self.agents[who].kind == Kind::Mute {
                let all = self.requests.iter_mut().filter(|r| r.home == who);
                all.for_each(|r| r.due = false);
            }
        }
        // Only Claude Code goes on by itself.
        let works = works && broke.is_none() && self.agents[who].kind == Kind::Claude;
        let note = who != 0 && !roots.is_empty();
        let others = self.of_others(who, &roots);
        let a = &mut self.agents[who];
        if works {
            a.works.extend(&roots);
        }
        if note {
            a.note.get_or_insert_default().extend(&others);
        }
        let prints = |all: &mut dyn Iterator<Item = &Message>| -> Vec<Print> {
            all.map(|m| m.print.clone())
                .filter(|it| it.1 != "work")
                .collect()
        };
        let waiting = a.queue.iter().filter(|m| !m.fresh);
        let mut end = End {
            ours: Vec::new(),
            id: Some(format!("{who}-{}", a.turns)),
            read: match a.kind {
                Kind::Claude | Kind::Pi => Some(prints(&mut read.iter())),
                Kind::Codex => {
                    let from = a.record.len().saturating_sub(20);
                    Some(a.record[from..].to_vec())
                }
                Kind::Mute => None,
            },
            whole: a.kind == Kind::Codex,
            waiting: match a.kind {
                Kind::Claude => prints(&mut waiting.into_iter()),
                _ => Vec::new(),
            },
            broke,
            works,
            owes: a.note.is_some(),
        };
        let all = end.read.iter().flatten().chain(&end.waiting);
        end.ours = all.filter(|it| it.1.starts_with("from")).cloned().collect();
        let (terminal, now) = (a.id, self.now);
        let id = self.id();
        self.agents[who].asked = asked.first().copied();
        if let Some(first) = asked.first() {
            self.by_id.insert(id, *first);
        }
        let idle = broke == Some(TurnBroke::Aborted) || end.waiting.is_empty();
        let screen = matches!(self.agents[who].kind, Kind::Codex | Kind::Mute);
        if seen && screen && broke.is_none() {
            let blind = End {
                owes: end.owes,
                ..End::default()
            };
            self.book(who).ends(terminal, blind, || id, now);
            self.agents[who].late = Some(end);
        } else {
            self.book(who).ends(terminal, end, || id, now);
        }
        // What was typed and not read yet is not known.
        let open = self.open();
        let mut asked = self.requests.iter().enumerate();
        let goes_on = works || asked.any(|(n, r)| r.home == who && r.due && open.contains(&n));
        // Before a late report nobody knows that.
        if goes_on && self.agents[who].late.is_none() {
            self.more_comes(who);
        }
        // It was made for one that waits.
        let print = self.books[host(who)]
            .items
            .get(&id)
            .and_then(|it| it.print.clone());
        let mut queue = self.agents[who].queue.iter();
        if let Some(n) = queue
            .find(|m| print.as_ref() == Some(&m.print))
            .and_then(|m| m.asks)
        {
            self.by_id.insert(id, n);
        }
        let a = &mut self.agents[who];
        a.settled = broke == Some(TurnBroke::Aborted);
        if !idle {
            a.report = None;
        }
        // By the end of the next turn the record has it.
        a.queue.iter_mut().for_each(|m| m.fresh = false);
        if broke == Some(TurnBroke::Aborted) {
            // Back in the input box: the hook names them when they come again.
            a.queue.iter_mut().for_each(|m| m.hooked = false);
        }
        if a.kind == Kind::Claude && !a.queue.is_empty() && broke != Some(TurnBroke::Aborted) {
            // The next turn begins at once, and no hook tells of it.
            a.turns += 1;
            a.goes_on = std::mem::take(&mut a.held);
            let left = std::mem::take(&mut a.works);
            self.reads(who, false);
            self.agents[who].turn.as_mut().unwrap()[0]
                .roots
                .extend(left);
            self.goes_on(who);
        }
    }

    /// Everything in the agent is gone.
    fn cut(&mut self, who: usize, exits: bool) {
        self.ends_there(who);
        self.reports(who);
        // The request can have stopped with that, and its words with it.
        self.agents[who]
            .words
            .iter_mut()
            .for_each(|it| it.of = None);
        let mut lost = self.roots(who);
        let a = &mut self.agents[who];
        let busy = a.turn.is_some() || !a.works.is_empty() || !a.queue.is_empty();
        if !busy && !exits {
            return;
        }
        let unknown = |m: &Message| !m.hooked && m.print.1 == "typed";
        if !exits && a.turn.is_none() && a.works.is_empty() && a.queue.iter().all(unknown) {
            // Typed, and gone before the Host heard of it.
            return a.queue.clear();
        }
        a.queue.iter().for_each(|m| lost.extend(&m.roots));
        lost.extend(std::mem::take(&mut a.works));
        lost.extend(std::mem::take(&mut a.held));
        (a.turn, a.queue, a.waits) = (None, VecDeque::new(), false);
        a.record.clear();
        a.records += 1;
        if busy && who != 0 {
            let others = self.of_others(who, &lost);
            let a = &mut self.agents[who];
            a.note.get_or_insert_default().extend(&others);
        }
    }

    fn run(&mut self, step: &Step) {
        match *step {
            Step::User { to, text, typed } => self.user(to, text, typed),
            Step::Sends { from, to, text } => {
                if self.agents[from].turn.is_some() && from != to {
                    // A tool runs, and its hook says so.
                    let id = self.id();
                    self.hook(from, None, false, id);
                    let roots = self.roots(from);
                    self.sends(from, to, text, roots, false);
                }
            }
            Step::Lands { which, how } => self.lands(which, how),
            Step::Tool(who) => {
                if self.agents[who].turn.is_some() {
                    let id = self.id();
                    self.hook(who, None, false, id);
                    self.reads(who, true);
                }
            }
            Step::Starts(who) => self.starts(who),
            Step::Ends {
                who,
                broke,
                works,
                seen,
            } => self.ends(who, broke, works, seen),
            Step::WorkOver {
                who,
                wakes,
                managed,
            } => {
                let a = &mut self.agents[who];
                if a.turn.is_some() || a.works.is_empty() {
                    return;
                }
                let roots = std::mem::take(&mut a.works);
                let (terminal, now) = (a.id, self.now);
                if !wakes {
                    a.note = a.note.take().filter(|_| managed);
                    return self.book(who).works_no_more(terminal, managed, now);
                }
                a.turns += 1;
                a.goes_on = std::mem::take(&mut a.held);
                let id = self.id();
                let print = (0, "work".to_string());
                let woke = Message {
                    id,
                    print,
                    roots,
                    asks: None,
                    fresh: false,
                    hooked: false,
                    during: false,
                    after: false,
                };
                // The record does not count that as a message.
                self.agents[who].turn = Some(vec![woke]);
                self.goes_on(who);
                self.hook(who, None, true, id);
                self.names_queue(who);
            }
            Step::Needs(who) => {
                let a = &self.agents[who];
                // Of what was typed before a turn, nobody knows that one reads more than one.
                let early = |m: &&Message| m.print.1 == "typed" && !m.hooked && !m.during;
                let read = a.turn.iter().flatten();
                let one = a.kind == Kind::Claude || read.filter(early).count() == 0;
                let alone = a.turn.as_ref().is_some_and(|all| {
                    all[0].print.1 == "typed" && all.iter().filter(|m| !m.during).count() == 1
                });
                if a.turn.is_some() && (one || alone) && !self.is_old(who) {
                    let id = self.id();
                    self.hook(who, None, false, id);
                    self.agents[who].held = self.roots(who);
                    let a = &mut self.agents[who];
                    a.waits = true;
                    let all = a.queue.iter_mut().chain(a.turn.iter_mut().flatten());
                    all.for_each(|m| m.after = false);
                    let (terminal, now) = (self.agents[who].id, self.now);
                    let at = self.book(who).needs(terminal, now);
                    self.agents[who].needs = Some(at);
                }
            }
            Step::Answers {
                who,
                early,
                reads,
                typed,
            } => {
                if self.agents[who].turn.is_some() && !self.is_old(who) {
                    if early {
                        self.user(who, 0, true);
                        // It reads the two in different moments, and this one may be the last.
                        self.run(&Step::Tool(who));
                    }
                    self.run(&Step::Needs(who));
                    self.user(who, 1, typed);
                    if reads {
                        self.run(&Step::Tool(who));
                    }
                }
            }
            Step::Done(who) => {
                let (terminal, now) = (self.agents[who].id, self.now);
                // With a message of the user the notice went, and there is nothing to press.
                let stands = self.agents[who].needs.take();
                if stands.is_none_or(|at| self.book(who).spoke_since(&terminal, at)) {
                    return;
                }
                self.agents[who].held.clear();
                self.agents[who].waits = false;
                self.book(who).needs_no_more(terminal, now);
            }
            Step::Says(who) => {
                if self.agents[who].turn.is_some() && !self.is_old(who) {
                    let id = self.id();
                    self.hook(who, None, false, id);
                    let text = id.to_string();
                    let (terminal, now) = (self.agents[who].id, self.now);
                    let hears = self
                        .book(who)
                        .says_done(terminal, text.clone(), who != 0, now);
                    // What only agents asked for is never told to the user.
                    let read = self.agents[who].turn.iter().flatten();
                    let letters = read.clone().all(|m| m.print.1.starts_with("from"));
                    let asked = self.book(who).is_asked(&terminal);
                    assert!(hears != Hears::Asker || !asked);
                    assert!(hears != Hears::UserAtTheEnd || asked || !letters);
                    let user = !matches!(hears, Hears::Asker | Hears::Manager);
                    let all: Roots = self.roots(who);
                    let mine = |n: &&usize| self.requests[**n].home == who;
                    let of: Roots = all.iter().filter(mine).copied().collect();
                    let read = self.agents[who].turn.iter().flatten();
                    let known = read.clone().all(|m| m.print.1 != "typed" || m.hooked);
                    let known = known && self.agents[who].kind != Kind::Mute && !of.is_empty();
                    let known = known && (self.exact || !self.several(who));
                    let of = (known && self.old.is_none()).then_some(of);
                    let older = false;
                    let turn = self.agents[who].turns;
                    self.drops_words(who, &all);
                    let said = user.then_some(Said {
                        text,
                        older,
                        turn,
                        of,
                    });
                    self.agents[who].words.extend(said);
                    self.agents[who].report = (who != 0).then(|| id.to_string());
                }
            }
            Step::Note(who) => {
                if self.agents[who].turn.is_some() {
                    return;
                }
                let Some(roots) = self.agents[who].note.take() else {
                    return;
                };
                let (terminal, now) = (self.agents[who].id, self.now);
                if !self.book(who).owes(&terminal) {
                    // It had nothing that its Host knew of.
                    assert!(roots.is_empty());
                    return;
                }
                if !self.is_old(who) {
                    // It quotes what that turn said, and when it gets nowhere, the user hears of the end
                    // unless they know it.
                    let a = self.agents[who].clone();
                    let book = self.book(who);
                    assert_eq!(book.report(&terminal), a.report, "words of another turn");
                    let settled = a.settled || book.is_asked(&terminal);
                    assert_eq!(book.is_settled(&terminal), settled, "one end for a turn");
                }
                self.sends(who, 0, NOTE, roots, true);
                self.book(who).manager_told(terminal, now);
            }
            Step::Exits(who) => {
                self.cut(who, true);
                let owes = self.agents[who].note.is_some();
                let (terminal, now) = (self.agents[who].id, self.now);
                self.book(who).exits(terminal, owes, now);
            }
            Step::Closes(who) => {
                self.cut(who, true);
                let note = self.agents[who].note.take();
                let (terminal, now) = (self.agents[who].id, self.now);
                let name = Some(format!("agent {who}"));
                self.book(who).closes(terminal, name, note.is_some(), now);
                if let Some(roots) = note {
                    self.sends(who, 0, NOTE, roots, true);
                    self.book(who).manager_told(terminal, now);
                }
                while let Some(n) = self.flying.iter().position(|(_, to, _)| *to == who) {
                    self.lands(n, Outcome::Never);
                }
                self.agents[who].id = self.id();
                (self.agents[who].report, self.agents[who].settled) = (None, false);
                self.agents[who].needs = None;
                for r in self.requests.iter_mut().filter(|r| r.home == who) {
                    (r.home, r.answer, r.due) = (usize::MAX, true, false);
                }
            }
            Step::Restarts(n) => {
                // What was on its way from here or to here may have got there before.
                let text = serde_json::to_string(&self.books[n]).unwrap();
                let limits = self.books[n].limits;
                self.books[n] = serde_json::from_str(&text).unwrap();
                self.books[n].limits = limits;
                let all = std::mem::take(&mut self.flying);
                for (from, to, message) in all {
                    match (host(from) == n, host(to) == n) {
                        (false, false) => self.flying.push((from, to, message)),
                        (true, true) => self.comes_back(message),
                        _ => {}
                    }
                }
                for who in (0..AGENTS).filter(|who| host(*who) == n) {
                    self.cut(who, false);
                }
                let boss = self.agents[0].id;
                let now = self.now;
                self.books[n].restarts(|it| *it != boss, now);
                for who in (0..AGENTS).filter(|who| host(*who) != n) {
                    let away: Vec<Uuid> = self.books[host(who)].away.keys().copied().collect();
                    let on: Vec<Uuid> = self.flying.iter().map(|(_, _, m)| m.id).collect();
                    for id in away.into_iter().filter(|id| !on.contains(id)) {
                        self.book(who).landed(id, false);
                    }
                }
            }
            Step::Asks { host, lost } => {
                if self.old == Some(host) || lost {
                    return;
                }
                let (now, me) = (self.now, HOSTS[host]);
                for (key, letters) in self.books[host].questions(now) {
                    let other = HOSTS.iter().position(|it| **it == key).unwrap();
                    assert_ne!(other, host);
                    if self.old == Some(other) {
                        self.books[host].refuses(&key, &letters, now);
                    } else {
                        let mut answer = self.books[other].answers_for(&letters, now);
                        if self.silent == Some(other) {
                            let all = answer.iter_mut();
                            all.for_each(|it| {
                                (it.back, it.held, it.pending) = (None, false, false)
                            });
                        }
                        self.books[host].learns(&key, me, answer, now);
                    }
                }
                for (letter, key, _) in self.books[host].followed() {
                    let mut seen = Receipt::new(letter, ReceiptState::Reading);
                    if !self.plain.contains_key(&letter) {
                        (seen.state, seen.why) = (ReceiptState::Lost, Some(NoticeWhy::Unchecked));
                    }
                    self.books[host].learns(&key, me, vec![seen], now);
                }
            }
            Step::TellsBack { host, waited } => {
                if self.old != Some(host) {
                    self.tells_back(host, waited);
                }
            }
            Step::Time(ms) => {
                self.now += ms;
                for who in 0..AGENTS {
                    self.reports(who);
                    self.agents[who]
                        .queue
                        .iter_mut()
                        .for_each(|m| m.fresh = false);
                }
            }
        }
    }

    /// What the user hears now, and whether that is right.
    fn hears(&mut self) -> Result<Vec<Told>, TestCaseError> {
        let now = self.now;
        let open = self.open();
        let old = self.old;
        let books = self.books.iter_mut().enumerate();
        let told: Vec<Told> = books
            .filter(|(n, _)| Some(*n) != old)
            .flat_map(|(_, book)| {
                let told = book.tick(now);
                // No step is that short: whatever is due was told.
                assert_ne!(book.next(now), Some(now + 1), "it wakes for nothing");
                told
            })
            .collect();
        for one in &told {
            let home = self
                .agents
                .iter()
                .position(|a| a.id == one.session)
                .unwrap();
            let over = matches!(one.what, What::Finished { .. } | What::Stopped(_));
            let book = &self.books[host(home)];
            let runs = book.sessions.get(&one.session).is_some_and(|s| s.turn);
            self.agents[home].settled |= over && !runs;
            let What::Finished {
                asks,
                lost,
                took,
                words,
                ..
            } = &one.what
            else {
                for r in self
                    .requests
                    .iter_mut()
                    .filter(|r| r.home == home && r.at <= now)
                {
                    r.heard = true;
                }
                continue;
            };
            let ends = asks.iter().filter_map(|id| self.by_id.get(id));
            let ends: Roots = ends.map(|n| self.requests[*n].with).collect();
            // Equal messages cannot be told apart, and an answer and what it is for are one.
            let unclear = |n: &usize| {
                let (me, all) = (&self.requests[*n], self.requests.iter());
                let same = |r: &&Request| r.home == home && r.print == me.print;
                me.answer || all.filter(same).count() > 1
            };
            let of_these = |said: &Said| {
                let of = said.of.as_ref().filter(|of| !of.iter().any(unclear))?;
                Some(of.iter().any(|n| ends.contains(&self.requests[*n].with)))
            };
            let all = self.agents[home].words.iter();
            let theirs: Vec<Option<bool>> = all.map(of_these).collect();
            prop_assert!(
                words.is_some() || !theirs.contains(&Some(true)),
                "an end without its words: {one:?}"
            );
            if let Some(words) = words {
                let all = &mut self.agents[home].words;
                let at = all.iter().position(|it| it.text == words.text);
                let at = at.expect("it said that, and it was not told");
                let said = all.remove(at);
                prop_assert!(
                    words.older || !said.older,
                    "an early word stands as the result"
                );
                prop_assert!(
                    ends.is_empty() || theirs[at] != Some(false),
                    "words of another request: {one:?}"
                );
                // Older ones for these do not count any more.
                let mut n = 0;
                all.retain(|_| {
                    n += 1;
                    let n = if n > at { n } else { n - 1 };
                    theirs[n] != Some(true)
                });
            }
            // It says that something could not be checked, after the time for that.
            let unsure =
                *took >= SILENT && lost.iter().any(|(_, why)| *why == NoticeWhy::Unchecked);
            if self.agents[home].kind == Kind::Mute {
                let over = |(n, r): &(usize, &mut Request)| {
                    r.home == home && (unsure || !open.contains(n))
                };
                let all = self.requests.iter_mut().enumerate().filter(over);
                all.for_each(|(_, r)| r.heard = true);
            }
            for id in asks {
                prop_assert!(self.finished.insert(*id), "two ends for one request");
                let Some(n) = self.by_id.get(id) else {
                    prop_assert!(false, "an end that nobody asked for: {one:?}");
                    unreachable!();
                };
                // Which messages a mute agent has read together is not known.
                let with = self.requests[*n].with;
                let mute = self.agents[home].kind == Kind::Mute;
                // An answer belongs to the request that it is for.
                let same_turn = |r: &Request| !mute && !r.answer && r.with == with;
                let all: Vec<usize> = (0..self.requests.len())
                    .filter(|other| other == n || same_turn(&self.requests[*other]))
                    .collect();
                for n in all {
                    prop_assert!(
                        unsure || !open.contains(&n),
                        "over while something is open: {one:?}"
                    );
                    // Equal messages cannot be told apart: each end is for one of them.
                    let print = self.requests[n].print.clone();
                    let same = |r: &Request| r.home == home && r.print == print;
                    let twin = |r: &&mut Request| same(r) && r.due && !r.heard;
                    match self.requests[n].heard {
                        false => self.requests[n].heard = true,
                        true => self
                            .requests
                            .iter_mut()
                            .filter(twin)
                            .take(1)
                            .for_each(|r| r.heard = true),
                    }
                }
            }
        }
        Ok(told)
    }
}

fn kind() -> impl Strategy<Value = Kind> {
    prop_oneof![3 => Just(Kind::Claude), 2 => Just(Kind::Codex), 2 => Just(Kind::Pi), 1 => Just(Kind::Mute)]
}

/// Plays `steps`, and then all that is left to its end, except for the agent that `hangs`.
fn plays(
    kinds: &[Kind],
    steps: &[Step],
    hangs: Option<usize>,
    (old, silent): (Option<usize>, Option<usize>),
    exact: bool,
) -> Result<(), TestCaseError> {
    let mut w = World::new(kinds, old);
    (w.exact, w.silent) = (exact, silent);
    for step in steps {
        w.run(step);
        w.hears()?;
    }
    for _ in 0..60 {
        w.run(&Step::Lands {
            which: 0,
            how: Outcome::Arrives,
        });
        for who in (0..AGENTS).filter(|who| Some(*who) != hangs) {
            w.run(&Step::Starts(who));
            w.run(&Step::WorkOver {
                who,
                wakes: false,
                managed: true,
            });
            w.run(&Step::Ends {
                who,
                broke: None,
                works: false,
                seen: false,
            });
            w.run(&Step::Note(who));
            w.run(&Step::Done(who));
        }
        for host in 0..HOSTS.len() {
            w.run(&Step::Asks { host, lost: false });
            let waited = false;
            w.run(&Step::TellsBack { host, waited });
        }
        w.run(&Step::Time(1_000));
        w.hears()?;
    }
    for _ in 0..40 {
        w.run(&Step::Time(5 * 60_000));
        for host in 0..HOSTS.len() {
            w.run(&Step::Asks { host, lost: false });
        }
        w.hears()?;
    }
    let untold = |m: &&Message| !m.roots.is_empty();
    prop_assert!(
        w.back.iter().find(untold).is_none(),
        "a sender waits for what came back"
    );
    // Where an agent needs the user, they know why it does not go on: as long as the notice stands.
    let stands = w.agents.iter().enumerate().any(|(who, a)| {
        a.needs
            .is_some_and(|at| !w.books[host(who)].spoke_since(&a.id, at))
    });
    let needs: Roots = w
        .by_id
        .iter()
        .filter(|_| stands)
        .filter(|(id, n)| {
            let home = w.requests[**n].home;
            home < AGENTS && {
                let book = &w.books[host(home)];
                book.asks().contains(id) && book.walk(**id).needs
            }
        })
        .map(|(_, n)| w.requests[*n].with)
        .collect();
    for (n, r) in w.requests.iter().enumerate() {
        // Which messages a mute agent has read together is not known.
        let same = |it: &usize| {
            let mute = r.home < AGENTS && kinds[r.home] == Kind::Mute;
            *it == r.with || (mute && w.requests[*it].home == r.home)
        };
        prop_assert!(
            r.heard || !r.due || needs.iter().any(same),
            "never heard of request {n} of agent {}",
            r.home
        );
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 600, ..Default::default() })]
    /// The user hears of the end of a request never while something of it goes on, once, and always in
    /// the end: that it is over, that the session stopped, or that there is no news. They hear of no
    /// end that they did not ask for. Each sender of a message that came back after it had waited is told
    /// once, unless it found that out, and nobody is told of a note.
    #[test]
    fn a_request_ends_once_when_all_that_came_out_of_it_is_over(
        kinds in prop::collection::vec(kind(), AGENTS),
        first in prop::option::of(prop_oneof![chain(), back()]),
        steps in prop::collection::vec(step(), 1..90),
        hangs in prop::option::weighted(0.2, 0..AGENTS),
        old in prop::option::weighted(0.3, 1..HOSTS.len()),
        silent in prop::option::weighted(0.2, 0..HOSTS.len()),
    ) {
        let steps: Vec<Step> = first.into_iter().flatten().chain(steps).collect();
        plays(&kinds, &steps, hangs, (old, silent), false)?;
    }
}

/// Found by chance, and rare. While the user's next message still waits, a letter of the first request is
/// handed over: what the agent says then is for the next one, and takes nothing from the first.
#[test]
fn words_for_the_next_request_leave_those_of_the_first() {
    let user = |text, typed| Step::User { to: 0, text, typed };
    let sends = |from, to| Step::Sends { from, to, text: 0 };
    let lands = |which| Step::Lands {
        which,
        how: Outcome::Arrives,
    };
    let ends = Step::Ends {
        who: 0,
        broke: None,
        works: false,
        seen: false,
    };
    let steps = [
        user(0, false),
        Step::Starts(0),
        sends(0, 3),
        lands(0),
        Step::Starts(3),
        sends(3, 2),
        lands(0),
        user(1, false),
        sends(3, 1),
        Step::Says(0),
        lands(0),
        Step::Closes(3),
        Step::Starts(2),
        sends(2, 3),
        ends,
        lands(1),
        lands(0),
        Step::Says(0),
        Step::Closes(1),
        user(0, true),
        Step::Restarts(1),
    ];
    plays(&[Kind::Claude; AGENTS], &steps, None, (None, None), true).unwrap();
}

/// The user heard that there is no news, and wrote again. Also when one turn reads both, they hear of what
/// they wrote then, and not before it had its time.
#[test]
fn a_message_after_no_news_has_news_of_its_own() {
    let sends = |from, to| Step::Sends { from, to, text: 0 };
    let lands = || Step::Lands {
        which: 0,
        how: Outcome::Arrives,
    };
    let user = |text| Step::User {
        to: 1,
        text,
        typed: false,
    };
    let mut w = World::new(&[Kind::Claude; AGENTS], None);
    let first = [
        user(0),
        Step::Starts(1),
        sends(1, 3),
        lands(),
        Step::Starts(3),
    ];
    first.iter().for_each(|step| w.run(step));
    let waits = |w: &mut World| {
        let began = w.now;
        while w.hears().unwrap().is_empty() {
            w.run(&Step::Time(60_000));
            assert!(w.now - began < 24 * 3_600_000, "never heard of it");
        }
        w.now - began
    };
    let before = waits(&mut w);
    w.run(&user(1));
    w.run(&Step::Tool(1));
    w.run(&Step::Ends {
        who: 1,
        broke: None,
        works: false,
        seen: false,
    });
    assert!(waits(&mut w) >= before);
}

/// What the user typed answers what the agent needed for a request on another Host. It belongs to that one
/// and is no request of its own, also when this Host learns only after it that the request is open.
#[test]
fn an_answer_read_with_a_letter_belongs_to_its_request() {
    let sends = |from, to| Step::Sends { from, to, text: 0 };
    let lands = || Step::Lands {
        which: 0,
        how: Outcome::Arrives,
    };
    let steps = [
        Step::User {
            to: 2,
            text: 0,
            typed: false,
        },
        Step::Starts(2),
        sends(2, 3),
        lands(),
        Step::Starts(3),
        sends(3, 0),
        lands(),
        Step::Starts(0),
        Step::Answers {
            who: 0,
            early: false,
            reads: false,
            typed: true,
        },
        sends(2, 0),
        lands(),
        Step::Tool(0),
        Step::Ends {
            who: 0,
            broke: None,
            works: false,
            seen: true,
        },
        Step::Asks {
            host: 2,
            lost: false,
        },
    ];
    let mut kinds = [Kind::Claude; AGENTS];
    kinds[0] = Kind::Codex;
    // The late report of a Codex shows that it had read the answer together with a letter of that.
    plays(&kinds, &steps, None, (None, None), false).unwrap();
    let ends = |who| Step::Ends {
        who,
        broke: None,
        works: false,
        seen: false,
    };
    // The program is another one by then, and hangs.
    let steps = [
        steps[0].clone(),
        Step::Starts(2),
        sends(2, 0),
        lands(),
        Step::Starts(0),
        sends(0, 1),
        lands(),
        Step::Needs(0),
        ends(2),
        Step::Note(2),
        ends(0),
        lands(),
        Step::Restarts(0),
        Step::User {
            to: 0,
            text: 0,
            typed: true,
        },
        Step::Asks {
            host: 2,
            lost: false,
        },
        Step::Starts(0),
    ];
    plays(
        &[Kind::Claude; AGENTS],
        &steps,
        Some(0),
        (None, None),
        false,
    )
    .unwrap();
}

/// A session that is asked without end keeps its newest requests, and the user is told of each that
/// it gives up. What is over and asked for no more goes in the end.
#[test]
fn the_book_has_an_end() {
    let (mut book, who, other) = (Book::default(), Uuid::from_u128(1), Uuid::from_u128(2));
    let mut told = Vec::new();
    for n in 0..1_200u32 {
        let (now, id) = (1_000 + n as u64, |k: u128| {
            Uuid::from_u128((n as u128) << 8 | k << 64)
        });
        book.user_says(who, id(1), (n, "user".into()), now);
        book.sends(who, id(2), To::Here(other), None, false, now);
        book.returned(id(2));
        told.extend(book.tick(now));
    }
    assert_eq!(told.len(), 1_200 - ASKS_MAX);
    assert!(told.iter().all(|one| matches!(one.what, What::NoNews(..))));
    assert!(book.items.len() <= ITEMS_MAX);
    told.extend(book.tick(KEPT * 2));
    assert_eq!(told.len(), 1_200);
    assert!(book.tick(KEPT * 3).is_empty() && book.items.is_empty());
}

/// After the file was lost, what Ottiri wrote is still not taken for the user's: not at the start of a
/// turn, not at its end, and not when a message of the user stands beside it.
#[test]
fn a_letter_that_is_not_known_is_nobodys() {
    let (who, letter) = (Uuid::from_u128(1), (1, "letter".to_string()));
    let user = (2, "user".to_string());
    for (named, typed) in [(true, false), (false, false), (true, true), (false, true)] {
        let mut book = Book::default();
        if named {
            book.names(who, &letter, || Uuid::from_u128(2), 1);
        }
        let named = named.then(|| letter.clone());
        book.begins(who, named, false, || Uuid::from_u128(3), 1);
        let mut read = vec![letter.clone()];
        read.extend(typed.then(|| user.clone()));
        let end = End {
            read: Some(read),
            ours: vec![letter.clone()],
            ..End::default()
        };
        book.ends(who, end, || Uuid::from_u128(4), 2);
        assert_eq!(book.is_asked(&who), typed);
    }
}

/// A Host that lost its record of a letter that it had: the user is told that this could not be
/// checked, and only when what is known to have come out of the letter is over too.
#[test]
fn a_host_that_lost_its_record_closes_only_that_letter() {
    let id = Uuid::from_u128;
    let (who, there, third) = (id(1), id(2), id(3));
    let (ask, letter, passed_on) = (id(4), id(5), id(6));
    let session = |terminal| {
        Some(NoticeSession {
            terminal: Some(TerminalRef::local(terminal)),
            name: None,
        })
    };
    for before in [ReceiptState::Waiting, ReceiptState::Reading] {
        let mut book = Book::default();
        let print = (1, "user".to_string());
        book.user_says(who, ask, print.clone(), 1);
        book.begins(who, Some(print.clone()), false, || id(7), 1);
        book.sends(who, letter, To::Host("b".into()), None, false, 1);
        book.landed(letter, false);
        let end = End {
            read: Some(vec![print]),
            ..End::default()
        };
        book.ends(who, end, || id(8), 1);
        let mut receipt = Receipt::new(letter, before);
        receipt.session = session(there);
        receipt.sent = vec![LetterRef {
            letter: passed_on,
            host: Some("c".into()),
        }];
        book.learns("b", "a", vec![receipt], 2);
        let mut next = Receipt::new(passed_on, ReceiptState::Reading);
        next.session = session(third);
        book.learns("c", "a", vec![next.clone()], 2);

        // More than once: the first answer of that kind can be one that came too early.
        for now in [3, 4, 5] {
            let lost = Receipt::new(letter, ReceiptState::Unknown);
            book.learns("b", "a", vec![lost], now);
        }
        assert_eq!(book.tick(60_000), [], "{before:?}: the third goes on");
        let waits = book.waits_for(&who);
        let waits: Vec<_> = waits.iter().filter_map(|it| it.terminal.as_ref()).collect();
        assert_eq!(waits.len(), 1, "{before:?}: {waits:?}");
        assert_eq!(waits[0].terminal, third, "{before:?}");

        next.state = ReceiptState::Ended;
        book.learns("c", "a", vec![next], 60_001);
        assert_eq!(book.tick(60_001), [], "{before:?}: it has to settle");
        let told = book.tick(120_000);
        let [Told {
            what: What::Finished { asks, lost, .. },
            ..
        }] = &told[..]
        else {
            panic!("{before:?}: {told:?}");
        };
        assert_eq!(asks, &[ask], "{before:?}");
        let lost: Vec<_> = lost
            .iter()
            .map(|(who, why)| (who.terminal.as_ref().map(|it| it.terminal), *why))
            .collect();
        assert_eq!(
            lost,
            [(Some(there), NoticeWhy::Unchecked)],
            "{before:?}: what could not be checked is named"
        );
    }
}
