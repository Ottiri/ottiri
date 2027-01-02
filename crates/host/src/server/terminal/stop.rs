//! Stopping a turn from the Conversation (`term.stop`), and what Claude Code does after an
//! interruption that no hook reports.
//!
//! - **Esc goes only into the work that was meant.** The status stamp the person saw must be
//!   of the turn that goes on now, the agent works, no Permission Prompt is current or shown, and the
//!   agent's input is on the screen: over it, a menu or another view would take the Esc. All
//!   of it is checked when the key is queued and again as it is written, with the screen, the
//!   prompt and the status held.
//! - **Claude Code gives a message back.** Interrupted before it answered anything, it puts
//!   the message into its input again, where it would hold up every later message from the
//!   Conversation. If the input was empty before the Esc and nothing was typed shortly before
//!   or since, that text is taken out again (^C).
//! - **Claude Code goes on** with a message that waited, or with what "Yes" allowed. It says so
//!   on its screen only ([`claude_works_on`]).

use super::*;
use ottiri_core::prompt::claude_works_on;
use ottiri_protocol::msg::{STOP_NOT_NOW, STOP_NOT_WORKING};

/// How often the screen is looked at after an interruption, and for how long.
const LOOK: Duration = Duration::from_millis(60);
const LOOKS_FOR: Duration = Duration::from_secs(4);
/// The agent's input can be missing from a screen that is half drawn, for less than this.
const HALF_DRAWN: Duration = Duration::from_millis(400);
/// How long after it Claude Code must still say that it works before that counts: its screen
/// may be the old one for a moment.
const GOES_ON_AFTER: Duration = Duration::from_millis(900);

/// A turn of Claude Code that was interrupted or whose question was answered, while its screen
/// is watched.
pub(super) struct Interrupted {
    at: Instant,
    /// The status stamp the interruption made: any later status ends the watch. `None` after an
    /// answer: the watch ends when the agent does not need the person any more.
    stamp: Option<u64>,
    /// Counts the inputs up to the Esc of a Stop into an empty input: what appears there while
    /// no other input was queued is the message given back.
    clears: Option<u64>,
    /// What the last look found in the input.
    given_back: Option<String>,
    /// Since when every look saw it work.
    works_since: Option<Instant>,
}

impl Terminal {
    /// Stop the turn whose working status is stamped `status_at`.
    pub fn stop_turn(self: &Arc<Self>, d: &Arc<Daemon>, status_at: u64) -> Result<(), String> {
        self.reply_life()?;
        if ottiri_core::chat::typed_agent(&self.spec()).is_none() {
            return Err(SUBMIT_NOT_CHAT.into());
        }
        if !self.reply_writes {
            return Err(SUBMIT_UNSUPPORTED.into());
        }
        let since = Instant::now();
        let (g, p) = loop {
            let g = self.screen.lock().unwrap();
            let p = self.prompt.lock().unwrap();
            let may = Self::stoppable(&g, &p, &self.status.lock().unwrap(), status_at);
            match may {
                Ok(()) => break (g, p),
                Err(e) if e != STOP_NOT_NOW || since.elapsed() > HALF_DRAWN => return Err(e),
                Err(_) => {}
            }
            drop((p, g));
            std::thread::sleep(LOOK / 2);
        };
        let (dw, tw) = (Arc::downgrade(d), Arc::downgrade(self));
        self.queue_key(
            0x1b,
            Box::new(move |write| {
                let (Some(d), Some(t)) = (dw.upgrade(), tw.upgrade()) else {
                    return Err("the terminal is gone".into());
                };
                match t.write_stop(&d, status_at, write) {
                    // The input thread tries again.
                    Err(e) if e == STOP_NOT_NOW && since.elapsed() < 2 * HALF_DRAWN => {
                        Ok(Err(std::io::ErrorKind::WouldBlock.into()))
                    }
                    r => r,
                }
            }),
        )
        .inspect(|()| drop((p, g)))
    }

    /// Whether the turn whose working status is stamped `status_at` goes on.
    pub fn in_turn(&self, status_at: u64) -> Result<(), String> {
        let c = self.status.lock().unwrap();
        let works = c.tracker.status() == Some(AgentStatus::Working) && !c.tracker.waits();
        let same = works && c.same_turn(status_at);
        same.then_some(()).ok_or(STOP_NOT_WORKING.into())
    }

    /// Queue one key that is written through `gate`. The caller holds the screen or the prompt.
    fn queue_key(&self, key: u8, gate: KeysGate) -> Result<(), String> {
        let input = self.input.lock().unwrap();
        let tx = input.as_ref().ok_or("terminal has exited")?;
        let keys = Keys {
            data: vec![key],
            gate,
        };
        match tx.try_send(Input::Keys(Box::new(keys))) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => return Err("input backlog full".into()),
            Err(TrySendError::Disconnected(_)) => return Err("terminal has exited".into()),
        }
        self.queued.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    /// Whether an Esc now interrupts the turn seen at `status_at`, and nothing else.
    fn stoppable(
        g: &Option<Screen>,
        p: &PromptCell,
        c: &StatusCell,
        status_at: u64,
    ) -> Result<(), String> {
        // An agent that waits for its background has no turn to stop.
        let turn = c.tracker.status() == Some(AgentStatus::Working) && !c.tracker.waits();
        if !turn || !c.same_turn(status_at) {
            return Err(STOP_NOT_WORKING.into());
        }
        match Self::reply_wait(g, p, c) {
            None => Ok(()),
            Some(WaitReason::Prompt) => Err(STOP_NOT_WORKING.into()),
            Some(_) => Err(STOP_NOT_NOW.into()),
        }
    }

    /// The Esc of a Stop, on the input thread.
    fn write_stop(
        &self,
        d: &Daemon,
        status_at: u64,
        write: &mut WriteNow<'_>,
    ) -> Result<std::io::Result<usize>, String> {
        self.reply_life()?;
        let managed = self.managed().is_some();
        let g = self.screen.lock().unwrap();
        let p = self.prompt.lock().unwrap();
        let mut c = self.status.lock().unwrap();
        Self::stoppable(&g, &p, &c, status_at)?;
        let claude = c.tracker.agent() == Some(HookAgent::Claude);
        // What was typed a moment ago may not be on the screen yet: it would look like the
        // message given back.
        let wrote = moment_of(self.wrote_at.load(Ordering::SeqCst));
        let empty =
            Self::composer_empty(&g) && self.all_fed() && wrote.elapsed() >= EMPTY_COMPOSER_QUIET;
        // This one is not counted yet.
        let clears = (claude && empty).then(|| self.written.lock().unwrap().0 + 1);
        let r = write();
        if !matches!(r, Ok(n) if n > 0) {
            return Ok(r);
        }
        self.user_stops();
        let changed = c.tracker.on_input(b"\x1b");
        let changed = self.stamped(d, &mut c, changed, How::Stopped, managed);
        drop(c);
        drop(p);
        drop(g);
        crate::log!("INFO", "terminal {}: its turn was stopped", self.id);
        if let Some((status, stamp)) = changed {
            if claude {
                self.watch_interrupted(d, stamp, clears);
            }
            self.follow_status(d, status, stamp);
            super::super::agent::changed(d, self);
        }
        Ok(r)
    }

    /// Claude Code's turn was interrupted by a key, which made the status stamped `stamp`.
    pub(super) fn watch_interrupted(&self, d: &Daemon, stamp: Option<u64>, clears: Option<u64>) {
        let now = Instant::now();
        *self.interruption.lock().unwrap() = Some(Interrupted {
            at: now,
            stamp,
            clears,
            given_back: None,
            works_since: None,
        });
        d.prompts.at(self.id, now + LOOK);
    }

    /// A key may have answered the question Claude Code asks.
    pub(super) fn watch_answered(&self, d: &Daemon) {
        self.watch_interrupted(d, None, None);
    }

    /// The prompt worker's look at the screen after an interruption or an answer.
    pub fn read_after_interruption(self: &Arc<Self>, d: &Arc<Daemon>) {
        let mut watch = self.interruption.lock().unwrap();
        let Some(w) = watch.as_mut() else {
            return;
        };
        let now = Instant::now();
        let g = self.screen.lock().unwrap();
        let p = self.prompt.lock().unwrap();
        let mut c = self.status.lock().unwrap();
        let Some(s) = g.as_ref() else {
            *watch = None;
            return;
        };
        let (status, stamp) = c.listed();
        let over = match w.stamp {
            Some(_) => stamp != w.stamp,
            // It can be answered before a hook says that it asks.
            None => !matches!(status, Some(AgentStatus::Working | AgentStatus::NeedsYou)),
        };
        if over || now.duration_since(w.at) > LOOKS_FOR {
            *watch = None;
            return;
        }
        d.prompts.at(self.id, now + LOOK);
        if claude_works_on(&s.model) {
            let since = *w.works_since.get_or_insert(now);
            if now.duration_since(w.at) < GOES_ON_AFTER || now.duration_since(since) < 3 * LOOK {
                return;
            }
            if status == Some(AgentStatus::Working) {
                return;
            }
            let changed = c.tracker.on_resumed();
            let changed = self.stamped(d, &mut c, changed, How::Seen, false);
            drop((c, p, g));
            *watch = None;
            drop(watch);
            // The end of an interruption that comes only now is read from the screen too.
            self.refusing.store(true, Ordering::SeqCst);
            if let Some((status, stamp)) = changed {
                self.follow_status(d, status, stamp);
                super::super::agent::changed(d, self);
            }
            return;
        }
        w.works_since = None;
        let Some(count) = w.clears else {
            return;
        };
        let untouched = || self.queued.load(Ordering::SeqCst) == count;
        let input = composer_text_on(s.agent, &s.model).filter(|t| !t.is_empty());
        if !untouched() || Self::reply_wait(&g, &p, &c).is_some() || input.is_none() {
            w.given_back = None;
            return;
        }
        // It is the same twice: whole.
        if w.given_back != input {
            w.given_back = input;
            return;
        }
        let (stamp, back) = (w.stamp, w.given_back.take());
        drop(c);
        let tw = Arc::downgrade(self);
        let since = Instant::now();
        let queued = self.queue_key(
            0x03,
            Box::new(move |write| {
                let gone = || "the message given back changed".to_string();
                let t = tw.upgrade().ok_or_else(gone)?;
                t.reply_life()?;
                let g = t.screen.lock().unwrap();
                let p = t.prompt.lock().unwrap();
                let c = t.status.lock().unwrap();
                // Nobody typed: only this key was queued since.
                let untouched = t.queued.load(Ordering::SeqCst) <= count + 1
                    && t.written.lock().unwrap().0 == count
                    && c.listed().1 == stamp;
                let same = g
                    .as_ref()
                    .is_some_and(|s| composer_text_on(s.agent, &s.model) == back)
                    && Self::reply_wait(&g, &p, &c).is_none();
                match (untouched, same) {
                    (true, true) => Ok(write()),
                    // Half drawn: the input thread tries again.
                    (true, false) if since.elapsed() < HALF_DRAWN => {
                        Ok(Err(std::io::ErrorKind::WouldBlock.into()))
                    }
                    _ => Err(gone()),
                }
            }),
        );
        if queued.is_ok() {
            *watch = None;
        }
    }
}
