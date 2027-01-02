//! Where the Host keeps what the user is told about its sessions ([`ottiri_protocol::notice`]).
//! The rules decide what is there and call [`set`]; a device's `notice.seen` calls [`seen`]. Each
//! change goes to every device in the `terminals` list, and to [`super::push::Push::notices`], which
//! decides for itself what a phone gets.

use super::registry::{Daemon, Registry};
use ottiri_protocol::msg::{AgentStatus, TerminalInfo};
use ottiri_protocol::notice::{Notice, NoticeKind, WaitsFor};
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};
use uuid::Uuid;

/// What a device reads of one Terminal.
#[derive(Clone, PartialEq, Default, Debug)]
pub(crate) struct Told {
    /// The oldest first. Only of [`NoticeKind::Needed`] there can be several.
    pub notices: Vec<Notice>,
    pub waits_for: Option<WaitsFor>,
}

/// Locked last, never across another lock.
#[derive(Default)]
pub(crate) struct Notices(Mutex<HashMap<Uuid, Told>>);

impl Notices {
    fn lock(&self) -> MutexGuard<'_, HashMap<Uuid, Told>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn of(&self, terminal: &Uuid) -> Told {
        self.lock().get(terminal).cloned().unwrap_or_default()
    }

    /// Fills in what the `terminals` list says of them.
    pub fn tell(&self, info: &mut TerminalInfo) {
        let told = self.of(&info.terminal);
        // For devices that do not know notices: an end is only for the user when one says so.
        let says = |it: &Notice| {
            matches!(it.kind, NoticeKind::Finished | NoticeKind::Stopped)
                && it.at >= info.status_at_ms.unwrap_or(0)
        };
        let over = info.agent_status == Some(AgentStatus::Finished);
        info.quiet |= over && !told.notices.iter().any(says);
        (info.notices, info.waits_for) = (told.notices, told.waits_for);
    }

    /// Everything that is listed, for the file ([`super::letters`]).
    pub fn all(&self) -> HashMap<Uuid, Vec<Notice>> {
        let all = self.lock();
        let some = all.iter().filter(|(_, told)| !told.notices.is_empty());
        some.map(|(id, told)| (*id, told.notices.clone())).collect()
    }

    /// What the last run of this Host listed.
    pub fn restore(&self, terminal: Uuid, notices: Vec<Notice>) {
        let told = Told {
            notices,
            waits_for: None,
        };
        self.lock().insert(terminal, told);
    }
}

/// `told` is what the user is told about `terminal` from now on. A notice that was there stays seen.
/// With the registry locked. The caller sends the list, which often has more to say, when this is
/// `true`.
pub(crate) fn set(d: &Daemon, reg: &Registry, terminal: Uuid, mut told: Told) -> bool {
    let mut all = d.notices.lock();
    let before = all.get(&terminal).cloned().unwrap_or_default();
    for notice in &mut told.notices {
        let was = before.notices.iter().find(|it| it.id == notice.id);
        notice.seen |= was.is_some_and(|it| it.seen);
    }
    if told == before {
        return false;
    }
    match told == Told::default() {
        true => _ = all.remove(&terminal),
        false => _ = all.insert(terminal, told.clone()),
    }
    drop(all);
    if told.notices != before.notices {
        d.letters.notices_changed();
        if let Some(t) = reg.terminals.get(&terminal) {
            d.push.notices(terminal, t.run, &told.notices);
        }
    }
    true
}

/// Terminal `terminal` (its last run `run`) was closed.
pub(crate) fn closed(d: &Daemon, terminal: Uuid, run: u64) {
    let had = d.notices.lock().remove(&terminal);
    if had.is_some_and(|told| !told.notices.is_empty()) {
        d.push.notices(terminal, run, &[]);
        d.letters.notices_changed();
    }
}

/// `notice.seen` from a device that is shown `terminal`. A notice that is gone is no error.
pub(crate) fn seen(d: &Daemon, terminal: Uuid, notice: Uuid, done: bool) {
    let reg = d.reg.lock().unwrap_or_else(|e| e.into_inner());
    let mut told = d.notices.of(&terminal);
    if let Some(it) = told.notices.iter_mut().find(|it| it.id == notice) {
        it.seen = true;
        if done && it.kind == NoticeKind::Needed {
            told.notices.retain(|it| it.id != notice);
            let needs = |it: &Notice| it.kind == NoticeKind::Needed;
            if !told.notices.iter().any(needs) {
                d.letters.needs_no_more(terminal);
            }
        }
    }
    if set(d, &reg, terminal, told) && !reg.frozen {
        d.broadcast_terminals(&reg);
    }
}

/// The `call` of a Desktop that only a Host with [`super::Config::test_notices`] knows: `{terminal,
/// notices, waitsFor}` is what the user is told of it from now on.
pub(crate) const TEST_CALL: &str = "test_notices";

pub(crate) fn test_call(d: &Daemon, params: Value) -> Result<Value, String> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Args {
        terminal: Uuid,
        #[serde(default)]
        notices: Vec<Notice>,
        #[serde(default)]
        waits_for: Option<WaitsFor>,
    }
    let args: Args = serde_json::from_value(params).map_err(|e| e.to_string())?;
    let reg = d.reg.lock().unwrap_or_else(|e| e.into_inner());
    if !reg.terminals.contains_key(&args.terminal) {
        return Err(format!("unknown terminal {}", args.terminal));
    }
    let told = Told {
        notices: args.notices,
        waits_for: args.waits_for,
    };
    if set(d, &reg, args.terminal, told) {
        d.broadcast_terminals(&reg);
    }
    Ok(Value::Null)
}
