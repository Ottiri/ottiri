//! What a project manager started reports to it, and not to the user (ADR-0020): that a session
//! finished, needs an answer or ended. Who started a Terminal and still has that right says
//! [`Terminal::managed`].

use super::letters::From;
use super::registry::{now_ms, Daemon};
use super::rights_caller::Caller;
use super::rights_fence::WriteCheck;
use super::team_notes::{deliver, End};
use super::terminal::{KeysGateFactory, Terminal};
use ottiri_protocol::agent_control::{
    AgentError, AgentOp, ErrorCode, TerminalArg, WaitOutcome, Waited, NOTE,
};
use ottiri_protocol::msg::{AgentStatus, PermissionPrompt};
use ottiri_protocol::projects::{Answer, Manager, ANSWERS, ANSWERS_MAX};
use ottiri_protocol::ring::SignKey;
use serde_json::json;
use std::collections::{hash_map::Entry, HashMap};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// An agent that finishes for a moment only is not reported, and its prompt is read by then.
const SETTLES: Duration = Duration::from_secs(2);
/// How often a project manager that cannot be told is tried again, and for how long. Then the
/// user is told.
const AGAIN: Duration = Duration::from_secs(20);
const GIVES_UP: Duration = Duration::from_secs(600);
/// How often a message on another Host is asked after.
const LOOKS: Duration = Duration::from_secs(10);
/// What is kept of a question.
const QUESTION_MAX_CHARS: usize = 300;

/// The Terminals that a thread looks after now, and how often each changed since it began.
#[derive(Default)]
pub(crate) struct Started(Mutex<HashMap<Uuid, u64>>);

impl Started {
    fn lock(&self) -> MutexGuard<'_, HashMap<Uuid, u64>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether the project manager of that one is being told something.
    pub fn busy(&self, terminal: &Uuid) -> bool {
        self.lock().contains_key(terminal)
    }
}

/// The status of `t` is another one. Takes no lock that a caller can hold.
/// Each finish and each question is for one of the two: for the project manager while it is
/// hushed ([`Terminal::hush`]), else for the user.
pub(crate) fn changed(d: &Daemon, t: &Terminal, status: Option<AgentStatus>, at: Option<u64>) {
    let Some((_, answers)) = t.managed() else {
        // It had one when its last turn ended.
        if d.letters.lock().book.owes(&t.id) {
            d.letters.manager_told(t.id);
        }
        return;
    };
    match status {
        Some(AgentStatus::Finished) => t.hush(at),
        Some(AgentStatus::NeedsYou) if answers => {
            t.hush(at);
            asks(d, t, at.unwrap_or(0));
        }
        Some(AgentStatus::NeedsYou | AgentStatus::Ended) => {}
        _ => return,
    }
    // It lost that right while this looked: then it is for the user, as for any other session.
    let for_user = t
        .managed()
        .is_none_or(|(_, answers)| status == Some(AgentStatus::NeedsYou) && !answers);
    if for_user {
        t.unhush(at.unwrap_or(0));
    }
    if !look(d, t, true) {
        to_user(d, t, at.unwrap_or(0));
    }
}

/// `t` has a project manager that does not know yet what it did before it was started again.
/// The registry is locked.
pub(crate) fn restarted(d: &Daemon, t: &Terminal) {
    if t.restarted() && t.managed().is_some() {
        // The thread can still be telling something about the run before.
        look(d, t, t.first_look());
    } else if t.first_look() {
        d.letters.manager_told(t.id);
    }
}

/// Have a thread tell the project manager of `t`; `again`: also when one looks after it already.
fn look(d: &Daemon, t: &Terminal, again: bool) -> bool {
    match d.started.lock().entry(t.id) {
        Entry::Occupied(mut it) => {
            *it.get_mut() += u64::from(again);
            return true;
        }
        Entry::Vacant(it) => _ = it.insert(0),
    }
    let (weak, id) = (d.projects.daemon(), t.id);
    let work = move || {
        // Once more when something changed while this was telling.
        loop {
            let Some(d) = weak.upgrade() else { return };
            let before = d.started.lock().get(&id).copied();
            watch(&d, id);
            let mut busy = d.started.lock();
            if busy.get(&id).copied() == before {
                // It knows by now, or it is the user's.
                d.letters.manager_told(id);
                busy.remove(&id);
                return;
            }
        }
    };
    let name = "started".to_owned();
    let runs = std::thread::Builder::new().name(name).spawn(work).is_ok();
    if !runs {
        d.letters.manager_told(t.id);
        d.started.lock().remove(&t.id);
    }
    runs
}

/// What was for the project manager is for the user after all, if it still stands. The list that
/// says so goes out after this.
fn to_user(d: &Daemon, t: &Terminal, at: u64) -> bool {
    let (Some(status), Some(now)) = t.status_now() else {
        return false;
    };
    let gives = now == at && t.unhush(at);
    if gives && status == AgentStatus::Finished {
        d.letters.give(t.id);
    }
    gives
}

/// [`to_user`], and the list.
fn give(d: &Daemon, t: &Terminal, at: u64) {
    let reg = d.reg.lock().unwrap_or_else(|e| e.into_inner());
    let listed = reg.terminals.get(&t.id).is_some_and(|it| it.run == t.run);
    if listed && !reg.frozen && !t.close_intent() && to_user(d, t, at) {
        d.broadcast_terminals(&reg);
    }
}

/// The project manager of `t` is another one, or may do less: what it can no longer do something
/// about is for the user.
pub(crate) fn follow(d: &Daemon, t: &Terminal) {
    let (status, at) = t.status_now();
    let at = at.unwrap_or(0);
    let left = match (status, t.managed()) {
        (Some(AgentStatus::NeedsYou), managed) => !managed.is_some_and(|(_, answers)| answers),
        (Some(AgentStatus::Finished), None) => at > t.seen(),
        _ => false,
    };
    if left {
        to_user(d, t, at);
    }
}

/// A question is the user's when the project manager cannot answer it, does not run, or has not
/// answered it for too long, also when it was told of it.
/// Apart from `watch`: that can be busy for long with telling the project manager.
fn asks(d: &Daemon, t: &Terminal, at: u64) {
    let (weak, id, run) = (d.projects.daemon(), t.id, t.run);
    let work = move || {
        let began = Instant::now();
        let mut last_there = began;
        std::thread::sleep(SETTLES);
        loop {
            let Some(d) = weak.upgrade() else { return };
            let reg = d.reg.lock().unwrap_or_else(|e| e.into_inner());
            let t = reg.terminals.get(&id).filter(|t| t.run == run).cloned();
            drop(reg);
            let asked = (Some(AgentStatus::NeedsYou), Some(at));
            let Some(t) = t.filter(|t| t.status_now() == asked && !t.for_user()) else {
                return;
            };
            if runs(&d, &t) != Some(false) {
                last_there = Instant::now();
            }
            if !PermissionPrompt::answerable(t.info().permission_prompt.as_ref())
                || last_there.elapsed() >= d.cfg.manager_back
                || began.elapsed() >= d.cfg.manager_answers
            {
                return give(&d, &t, at);
            }
            let again = AGAIN.min(d.cfg.manager_back).min(d.cfg.manager_answers);
            drop((t, d));
            std::thread::sleep(again);
        }
    };
    let name = "asks".to_owned();
    if std::thread::Builder::new().name(name).spawn(work).is_err() {
        to_user(d, t, at);
    }
}

/// Whether the project manager of `t` runs. `None`: nobody knows.
fn runs(d: &Arc<Daemon>, t: &Arc<Terminal>) -> Option<bool> {
    let (manager, _) = t.managed()?;
    let Some(host) = elsewhere(d, &manager) else {
        return Some(here(d, &manager.key).is_some());
    };
    let wait = AgentOp::Wait {
        target: TerminalArg::new(manager.key),
        reply: None,
        after: None,
        run: None,
        timeout_s: Some(0),
    };
    let (run, no) = (t.run, AtomicBool::new(false));
    let from = Caller::Terminal { t: t.clone(), run };
    let host = SignKey::parse(&host).ok()?;
    match super::peer_forward::forward(d, &from, &host, wait, &no) {
        Ok(it) => {
            let it: Waited = serde_json::from_value(it).ok()?;
            Some(it.outcome != WaitOutcome::Ended)
        }
        Err(e) => (e.code == ErrorCode::UnknownTerminal).then_some(false),
    }
}

/// The other Host that `manager` is on.
fn elsewhere(d: &Daemon, manager: &Manager) -> Option<String> {
    let here = d.ring.sign_key_if_any();
    manager.host.clone().filter(|it| here.as_ref() != Some(it))
}

fn here(d: &Daemon, key: &str) -> Option<Arc<Terminal>> {
    let reg = d.reg.lock().unwrap_or_else(|e| e.into_inner());
    let mut all = reg.terminals.values();
    let found = all.find(|t| t.manager_key() == key && !t.is_exited());
    found.cloned()
}

/// What the project manager of a Terminal does not know yet.
struct News {
    t: Arc<Terminal>,
    status: AgentStatus,
    at: u64,
}

fn news(d: &Daemon, id: Uuid) -> Option<News> {
    let reg = d.reg.lock().unwrap_or_else(|e| e.into_inner());
    let t = reg.terminals.get(&id).filter(|_| !reg.frozen)?.clone();
    drop(reg);
    let (status, at) = t.status_now();
    let (status, at) = (status?, at.unwrap_or(0));
    let open = status != AgentStatus::Working && !t.close_intent() && at > t.seen();
    (open && t.managed().is_some()).then_some(News { t, status, at })
}

/// Tell what there is to tell about Terminal `id`.
fn watch(d: &Arc<Daemon>, id: Uuid) -> Option<()> {
    std::thread::sleep(SETTLES);
    let Some(news) = news(d, id) else {
        return tell_restarted(d, id);
    };
    let (t, at) = (&news.t, news.at);
    let (_, answers) = t.managed()?;
    let answers = answers && PermissionPrompt::answerable(t.info().permission_prompt.as_ref());
    let what = match news.status {
        AgentStatus::NeedsYou if answers => {
            "needs an answer. Read its question with ottiri_read, then answer it with ottiri_answer"
        }
        AgentStatus::NeedsYou => "needs an answer from the user, who can see that",
        AgentStatus::Ended => "ended: its agent does not run any more",
        _ => "finished its turn. Read its answer with ottiri_read",
    };
    let still = {
        let (d, t) = (Arc::downgrade(d), t.clone());
        move || {
            t.seen() < at
                && d.upgrade().is_some_and(|d| {
                    self::news(&d, t.id).is_some_and(|it| it.at == at && it.t.run == t.run)
                })
        }
    };
    let what = match d.letters.report(&id) {
        Some(words) => format!("{what}. It says: \"{words}\""),
        None => what.to_owned(),
    };
    if tell(d, t, &what, &still) {
        t.saw(Some(at));
        d.letters.reported_to_manager(&id);
    } else if still() {
        give(d, t, at);
    }
    Some(())
}

fn tell_restarted(d: &Arc<Daemon>, id: Uuid) -> Option<()> {
    let reg = d.reg.lock().unwrap_or_else(|e| e.into_inner());
    let t = reg.terminals.get(&id).filter(|_| !reg.frozen)?.clone();
    drop(reg);
    if !t.restarted() || t.managed().is_none() {
        return None;
    }
    let still = || t.restarted() && !t.is_exited() && !t.close_intent();
    let what = "was started again and can have stopped in the middle. Read how far it got with \
                ottiri_read";
    tell(d, &t, what, &still);
    t.set_restarted(false);
    Some(())
}

/// Somebody else than its project manager closed `t` (registry locked).
pub(crate) fn closed(d: &Arc<Daemon>, t: &Arc<Terminal>, by: &'static str) {
    if t.managed().is_none() {
        return d.letters.closes(d, t, false);
    }
    d.letters.closes(d, t, true);
    let (host, id) = (d.clone(), t.id);
    let (d, t) = (d.clone(), t.clone());
    let work = move || {
        tell(&d, &t, &format!("was closed by {by}"), &|| true);
        d.letters.manager_told(t.id);
    };
    let name = "started".to_owned();
    if std::thread::Builder::new().name(name).spawn(work).is_err() {
        host.letters.manager_told(id);
    }
}

enum Got {
    There,
    /// The project manager does not run.
    Nobody,
    /// It was busy with something else, or its computer is out of reach.
    NotNow,
}

/// Tell the project manager of `t`. Whether it was told.
fn tell(d: &Arc<Daemon>, t: &Arc<Terminal>, what: &str, still: &dyn Fn() -> bool) -> bool {
    let began = Instant::now();
    // Also while a message waits for a project manager that works.
    let still = &|| still() && began.elapsed() < GIVES_UP;
    let mut last_there = began;
    loop {
        // Without one, `follow` gave it to the user.
        let Some((manager, _)) = t.managed() else {
            return false;
        };
        let got = match elsewhere(d, &manager) {
            None => here_to(d, t, &manager.key, what, still),
            Some(host) => away_to(d, t, &host, &manager.key, what, still),
        };
        match got {
            Got::There => return true,
            Got::Nobody if last_there.elapsed() >= d.cfg.manager_back => return false,
            Got::Nobody => {}
            Got::NotNow => last_there = Instant::now(),
        }
        let again = Instant::now() + AGAIN.min(d.cfg.manager_back);
        while Instant::now() < again {
            if !still() {
                return false;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }
}

fn here_to(
    d: &Arc<Daemon>,
    t: &Arc<Terminal>,
    key: &str,
    what: &str,
    still: &dyn Fn() -> bool,
) -> Got {
    let Some(manager) = here(d, key) else {
        return Got::Nobody;
    };
    let who = match super::rights_ops::tab_name(&t.record().1) {
        Some(name) => format!("{name:?} ({})", t.id),
        None => format!("The session {}", t.id),
    };
    let text = format!("{NOTE}{who}, which you started, {what}.");
    let still = |_: &Arc<Daemon>| still();
    match deliver(d.clone(), From::Note(t.id), &manager, text, &still) {
        End::Done => Got::There,
        End::Never => Got::Nobody,
        End::Old | End::Failed => Got::NotNow,
    }
}

fn away_to(
    d: &Arc<Daemon>,
    t: &Arc<Terminal>,
    host: &str,
    key: &str,
    what: &str,
    still: &dyn Fn() -> bool,
) -> Got {
    let Ok(host) = SignKey::parse(host) else {
        return Got::Nobody;
    };
    let from = Caller::Terminal {
        t: t.clone(),
        run: t.run,
    };
    let target = TerminalArg {
        host: None,
        terminal: key.to_owned(),
    };
    let no = AtomicBool::new(false);
    let ask = |op| super::peer_forward::forward(d, &from, &host, op, &no);
    let missing = |e: &AgentError| match e.code {
        ErrorCode::UnknownTerminal | ErrorCode::NoRight => Got::Nobody,
        _ => Got::NotNow,
    };
    let note = AgentOp::Send {
        target: target.clone(),
        text: format!("{NOTE}This session, which you started, {what}."),
        letter: None,
    };
    let sent = match super::peer_forward::forward_note(d, &from, &host, note) {
        Ok(sent) => sent,
        Err(e) => return missing(&e),
    };
    let reply = sent.get("reply").and_then(|it| it.as_str()?.parse().ok());
    let looks = LOOKS.min(d.cfg.manager_back).max(Duration::from_secs(1));
    // It waits there for a free input, and comes back when none gets free.
    let began = Instant::now();
    loop {
        let waited = ask(AgentOp::Wait {
            target: target.clone(),
            reply,
            after: None,
            run: None,
            timeout_s: Some(looks.as_secs()),
        });
        let waited = waited.map(serde_json::from_value::<Waited>);
        match waited {
            Ok(Ok(it)) => match it.outcome {
                WaitOutcome::Timeout => {}
                WaitOutcome::Returned | WaitOutcome::Ended | WaitOutcome::Relaunched => {
                    return Got::NotNow
                }
                _ => return Got::There,
            },
            Ok(Err(_)) => return Got::NotNow,
            // What was sent can still arrive when that computer is back.
            Err(e) if e.code == ErrorCode::HostOffline && began.elapsed() < GIVES_UP => {
                std::thread::sleep(looks);
            }
            Err(e) => return missing(&e),
        }
        if !still() {
            return Got::NotNow;
        }
    }
}

/// `gate`, and what its project manager answered is kept with `t` for the user to see.
pub(crate) fn noting(
    d: &Arc<Daemon>,
    t: &Arc<Terminal>,
    prompt: u64,
    option: u32,
    gate: KeysGateFactory,
) -> KeysGateFactory {
    let shown = t.info().permission_prompt.filter(|it| it.id == prompt);
    let answer = shown.and_then(|it| {
        Some(Answer {
            at: now_ms(),
            question: it.text.chars().take(QUESTION_MAX_CHARS).collect(),
            answer: it.options.get(option as usize)?.label.clone(),
        })
    });
    let (d, t) = (Arc::downgrade(d), t.clone());
    Box::new(move |check: WriteCheck| {
        let (mut gate, mut answer, t) = (gate(check), answer, t);
        Box::new(move |write| {
            let wrote = gate(write)?;
            if let (Some(d), Some(answer), Ok(_)) = (d.upgrade(), answer.take(), &wrote) {
                let t = t.clone();
                // Not on the thread that writes: this waits for the registry.
                let keep = move || keep(&d, &t, answer);
                _ = std::thread::Builder::new()
                    .name("answer".into())
                    .spawn(keep);
            }
            Ok(wrote)
        })
    })
}

fn keep(d: &Arc<Daemon>, t: &Arc<Terminal>, answer: Answer) {
    let reg = d.reg.lock().unwrap_or_else(|e| e.into_inner());
    let Some(t) = reg.terminals.get(&t.id).filter(|_| !reg.frozen) else {
        return;
    };
    let mut all = Answer::all(&t.record().1);
    all.push(answer);
    all.drain(..all.len().saturating_sub(ANSWERS_MAX));
    let patch = [(ANSWERS.to_owned(), json!(all))].into_iter().collect();
    let (spec, meta) = t.updated(None, Some(patch));
    if let Err(e) = d.apply_record(&reg, t, spec, meta) {
        crate::log!("WARN", "an answer is not kept: {}", String::from(e));
    }
    d.broadcast_terminals(&reg);
}
