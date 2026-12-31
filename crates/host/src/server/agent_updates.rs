//! This Host keeps its agents at their newest version (ADR-0017), behind the capability
//! `agent.updates`:
//!
//! - `agent_updates_info`: what is installed, what is newest, and how an update went.
//! - `agent_updates_now {agent?}`: look now, and also try again what failed. The one that is
//!   named is updated, even when the switch is off or a person went back from that version.
//! - `agent_updates_set {on}`: whether it updates them by itself.
//! - `agent_updates_commands {agent, commands}`: update that agent with these commands.
//! - `agent_updates_back {agent}`: start the version before again, until a newer one comes.
//!
//! Only a person decides these: this account, or a Desktop of the Ring. Agents have no tool for
//! it, and a phone cannot ask.
use super::{host_update::Requester, registry::Daemon, DaemonProbe};
use ottiri_agent_updates::{self as updates, is_newer, Agent, Env, Replaced};
use ottiri_protocol::{
    agent_updates::{AgentState, AgentUpdates, OlderAgent, COMMANDS_MAX, COMMAND_MAX},
    msg::TerminalInfo,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::{Condvar, Mutex, MutexGuard, OnceLock},
    time::{Duration, Instant},
};

/// A Host that just started has other things to do.
const FIRST: Duration = Duration::from_secs(120);
const AGAIN: Duration = Duration::from_secs(3600);
/// A version that did not work is not fetched again every hour.
const RETRY: Duration = Duration::from_secs(12 * 3600);

/// Tests only: an npm server on this machine. Without it a tested Host leaves the agents alone.
const TEST_NPM: &str = "TEST_NPM_OF_OTTIRI";

static KEEPER: OnceLock<Keeper> = OnceLock::new();

struct Keeper {
    file: PathBuf,
    /// The npm server of a test. Without one, a tested Host changes nothing by itself.
    test: Option<Option<String>>,
    state: Mutex<State>,
    /// The file is written without holding the state: every list of Terminals reads that.
    saving: Mutex<()>,
    woken: Condvar,
}

/// What stays over a restart.
#[derive(Serialize, Clone)]
struct Kept {
    on: bool,
    commands: BTreeMap<Agent, Vec<String>>,
    /// The version that a person went back from.
    held: BTreeMap<Agent, String>,
    replaced: Vec<Replaced>,
}

impl Default for Kept {
    fn default() -> Self {
        Self {
            on: true,
            commands: BTreeMap::new(),
            held: BTreeMap::new(),
            replaced: Vec::new(),
        }
    }
}

impl Kept {
    /// What can be read counts. When nothing can, a person may have switched it off.
    fn read(text: &[u8]) -> Self {
        fn each<T: serde::de::DeserializeOwned>(all: &Value) -> BTreeMap<Agent, T> {
            let all = all.as_object().into_iter().flatten();
            let read = |(agent, it): (&String, &Value)| {
                Some((Agent::of(agent)?, serde_json::from_value(it.clone()).ok()?))
            };
            all.filter_map(read).collect()
        }
        let all: Value = serde_json::from_slice(text).unwrap_or_default();
        let replaced = all["replaced"].as_array().into_iter().flatten();
        Self {
            on: all["on"].as_bool().unwrap_or(false),
            commands: each(&all["commands"]),
            held: each(&all["held"]),
            replaced: replaced
                .filter_map(|it| serde_json::from_value(it.clone()).ok())
                .collect(),
        }
    }
}

struct Failure {
    version: String,
    at: Instant,
    why: String,
}

#[derive(Default)]
struct State {
    kept: Kept,
    seen: BTreeMap<Agent, AgentState>,
    failed: BTreeMap<Agent, Failure>,
    /// Its updater had nothing newer than it when this version was out.
    waits: BTreeMap<Agent, String>,
    looking: bool,
    /// Somebody asked: also try what failed.
    asked: bool,
    /// Update these, whatever the switch says.
    wanted: BTreeSet<Agent>,
    /// Why the newest versions are not known.
    problem: Option<String>,
    /// The version that each session started with, by its process.
    runs: HashMap<Session, Option<String>>,
    /// Sessions whose version is still to be found out.
    new: Vec<(Session, Agent)>,
}

/// A process and when its Terminal began: numbers of processes come again.
type Session = (u32, u64);

/// This process serves an Ottiri profile, whose settings lie in `config`. Not beside that folder:
/// a Host does not start in a profile with files that its build does not know.
pub fn enable(config: &Path) {
    let file = config.join("agent-updates.json");
    let kept = match std::fs::read(&file) {
        Ok(text) => Kept::read(&text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Kept::default(),
        Err(error) => {
            crate::log!(
                "WARN",
                "agents are not updated: agent-updates.json: {error}"
            );
            Kept::read(&[])
        }
    };
    let tested = ottiri_pair::feed::tested() || cfg!(debug_assertions);
    let local = std::env::var(TEST_NPM).ok();
    let local = local.filter(|it| it.starts_with("http://127.0.0.1:"));
    let _ = KEEPER.set(Keeper {
        file,
        test: tested.then_some(local),
        state: Mutex::new(State {
            kept,
            ..Default::default()
        }),
        saving: Mutex::new(()),
        woken: Condvar::new(),
    });
}

pub(super) fn enabled() -> bool {
    KEEPER.get().is_some()
}

/// Set for a session whose agent is older than the installed one.
pub(super) fn older(info: &TerminalInfo) -> Option<OlderAgent> {
    let keeper = KEEPER.get()?;
    let pid = info.pid.filter(|_| info.exit_code.is_none())?;
    let session = (pid, info.created_at_ms);
    let agent = Agent::of(info.spec.direct_agent()?)?;
    let mut state = keeper.lock();
    let Some(runs) = state.runs.get(&session) else {
        // It started a moment ago, so it runs what is installed now. During an update nobody can
        // look, and until its end the version before counts.
        let known = state.seen.get(&agent).filter(|_| state.looking);
        let known = known.and_then(|it| it.version.clone());
        if known.is_none() && keeper.test != Some(None) {
            state.new.push((session, agent));
            keeper.woken.notify_all();
        }
        state.runs.insert(session, known);
        return None;
    };
    let (runs, installed) = (runs.clone()?, state.seen.get(&agent)?.version.clone()?);
    is_newer(&installed, &runs).then_some(OlderAgent { runs, installed })
}

/// This Host serves now: look after the agents until it ends.
pub(super) fn serving(probe: DaemonProbe) {
    let Some(keeper) = KEEPER.get() else { return };
    let started = std::thread::Builder::new()
        .name("agent-updates".into())
        .spawn(move || keeper.keep(&probe));
    if let Err(error) = started {
        crate::log!("WARN", "agents are not kept up to date: {error}");
    }
}

fn env() -> Env {
    let vars = ottiri_platform::process::environment_for_terminals();
    let mut env = Env {
        vars,
        home: std::env::temp_dir(),
    };
    let home = env.get(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
    if let Some(home) = home.map(PathBuf::from).filter(|it| it.is_dir()) {
        env.home = home;
    }
    env
}

impl Keeper {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn keep(&self, probe: &DaemonProbe) {
        let first = if self.test.is_some() {
            Duration::ZERO
        } else {
            FIRST
        };
        let mut next = Instant::now() + first;
        while !probe.exiting() {
            let new = {
                let state = self.lock();
                let waits = |state: &mut State| {
                    state.new.is_empty()
                        && !state.asked
                        && Instant::now() < next
                        && !probe.exiting()
                };
                let short = Duration::from_millis(500);
                let mut state = state;
                while waits(&mut state) {
                    let got = self.woken.wait_timeout(state, short);
                    state = got.unwrap_or_else(|e| e.into_inner()).0;
                }
                std::mem::take(&mut state.new)
            };
            if probe.exiting() {
                return;
            }
            if !new.is_empty() {
                self.note(&new);
            }
            let (asked, busy) = {
                let state = self.lock();
                (state.asked, state.looking)
            };
            if busy {
                std::thread::sleep(Duration::from_millis(200));
            } else if asked || Instant::now() >= next {
                let look = std::panic::AssertUnwindSafe(|| self.look(asked, probe));
                if std::panic::catch_unwind(look).is_err() {
                    crate::log!("WARN", "looking after the agents ended with a fault");
                }
                let mut state = self.lock();
                state.looking = false;
                state.seen.values_mut().for_each(|it| it.updating = false);
                drop(state);
                next = Instant::now() + AGAIN;
            }
            probe.tell();
        }
    }

    /// Which version the sessions that just started run.
    fn note(&self, new: &[(Session, Agent)]) {
        let env = env();
        for agent in Agent::ALL {
            let pids = new.iter().filter(|it| it.1 == agent).map(|it| it.0);
            let pids: Vec<_> = pids.collect();
            if pids.is_empty() {
                continue;
            }
            let Some(install) = updates::find(agent, &env) else {
                continue;
            };
            let mut state = self.lock();
            for pid in pids {
                state.runs.insert(pid, install.version.clone());
            }
            // It can have been updated by somebody else.
            let seen = state.seen.entry(agent).or_default();
            seen.agent = agent.command().into();
            seen.version = install.version;
            if seen.how.is_empty() {
                seen.how = install.kind.words();
            }
        }
    }

    /// Look at all agents, and update those that are behind.
    fn look(&self, asked: bool, probe: &DaemonProbe) {
        let wanted = {
            let mut state = self.lock();
            (state.looking, state.asked) = (true, false);
            if asked {
                state.failed.clear();
            }
            if asked || state.kept.on {
                state.problem = None;
            }
            std::mem::take(&mut state.wanted)
        };
        if self.test == Some(None) {
            return;
        }
        let env = env();
        for agent in Agent::ALL {
            let Some(install) = updates::find(agent, &env) else {
                self.lock().seen.remove(&agent);
                continue;
            };
            let quiet = !asked && !self.lock().kept.on;
            let newest = match &self.test {
                // Switched off, it asks nobody until a person wants to know.
                _ if quiet => Err("switched off".into()),
                test => {
                    let local = test.as_ref().and_then(|it| it.as_deref());
                    ottiri_pair::feed::newest_at_npm(agent.package(), local)
                }
            };
            let (new, commands) = {
                let mut state = self.lock();
                let commands = state.kept.commands.get(&agent).cloned().unwrap_or_default();
                let before = state.seen.get(&agent).and_then(|it| it.newest.clone());
                if let (Err(why), false) = (&newest, quiet) {
                    crate::log!("INFO", "{}: {why}", agent.command());
                    state.problem = Some(why.clone());
                }
                // Without an answer, what was the newest still says something.
                let newest = newest.ok().or(before);
                let seen = AgentState {
                    agent: agent.command().into(),
                    how: install.kind.words(),
                    version: install.version.clone(),
                    newest: newest.clone(),
                    can: install.kind.known() || !commands.is_empty(),
                    back: updates::may_go_back(agent, &install, &state.kept.replaced),
                    ..Default::default()
                };
                let version = install.version.clone().unwrap_or_default();
                let new = newest.filter(|newest| is_newer(newest, &version));
                let new = new.filter(|new| {
                    let failed = state.failed.get(&agent);
                    let failed =
                        failed.is_some_and(|it| it.version == *new && it.at.elapsed() < RETRY);
                    let held = state.kept.held.get(&agent) == Some(new);
                    let wanted = wanted.contains(&agent);
                    seen.can && (wanted || state.kept.on && !held && !failed)
                });
                state.seen.insert(
                    agent,
                    AgentState {
                        updating: new.is_some(),
                        ..seen
                    },
                );
                (new, commands)
            };
            let Some(new) = new else { continue };
            probe.tell();
            let version = install.version.clone().unwrap_or_default();
            let done = updates::alone(&env).and_then(|_alone| match commands.is_empty() {
                true => updates::update(agent, &install, &new, &env, &mut |it| self.keep_old(it)),
                false => updates::by_commands(&commands, &env),
            });
            let now = updates::find(agent, &env);
            let mut state = self.lock();
            let installed = now.as_ref().and_then(|it| it.version.clone());
            let better = installed
                .as_ref()
                .is_some_and(|now| is_newer(now, &version));
            state.waits.remove(&agent);
            if done.is_ok() && !better {
                // Not a failure: a manager can get a version later, and channels differ.
                crate::log!(
                    "INFO",
                    "{} stays at {version}: nothing newer",
                    agent.command()
                );
                state.waits.insert(agent, new.clone());
            }
            let failed = done.err();
            match failed {
                Some(why) => {
                    crate::log!("WARN", "{} stays at {version}: {why}", agent.command());
                    state.failed.insert(
                        agent,
                        Failure {
                            version: new,
                            at: Instant::now(),
                            why,
                        },
                    );
                }
                None => {
                    state.failed.remove(&agent);
                    if better {
                        crate::log!(
                            "INFO",
                            "{} {version} -> {}",
                            agent.command(),
                            installed.as_deref().unwrap_or("?")
                        );
                    }
                }
            }
            let back = now.and_then(|it| updates::may_go_back(agent, &it, &state.kept.replaced));
            if let Some(seen) = state.seen.get_mut(&agent) {
                (seen.updating, seen.version, seen.back) = (false, installed, back);
            }
        }
        let mut replaced = self.lock().kept.replaced.clone();
        if replaced.is_empty() {
            return;
        }
        if let Ok(_alone) = updates::alone(&env) {
            updates::tidy(&env, &mut replaced);
            self.lock().kept.replaced = replaced;
            self.save();
        }
    }

    /// Before anything moves: this Host can be ended at every moment.
    fn keep_old(&self, one: Replaced) {
        updates::add(&mut self.lock().kept.replaced, one);
        self.save();
    }

    fn save(&self) {
        let _one = self.saving.lock().unwrap_or_else(|e| e.into_inner());
        let kept = self.lock().kept.clone();
        let text = serde_json::to_vec_pretty(&kept).unwrap_or_default();
        if let Err(error) = super::ring::write_private(&self.file, &text) {
            crate::log!("WARN", "agent-updates.json cannot be written: {error}");
        }
    }

    fn info(&self) -> AgentUpdates {
        let state = self.lock();
        let agents = state.seen.iter().map(|(agent, seen)| {
            let version = seen.version.as_deref().unwrap_or_default();
            // It no longer matters once the agent has that version in another way.
            let failed = state.failed.get(agent);
            let failed = failed.filter(|it| !seen.updating && is_newer(&it.version, version));
            AgentState {
                waits: seen.newest.is_some() && state.waits.get(agent) == seen.newest.as_ref(),
                failed: failed.map(|it| it.why.clone()),
                held: seen.newest.is_some() && state.kept.held.get(agent) == seen.newest.as_ref(),
                commands: state.kept.commands.get(agent).cloned().unwrap_or_default(),
                ..seen.clone()
            }
        });
        AgentUpdates {
            on: state.kept.on,
            problem: state.problem.clone(),
            looking: state.looking || state.asked,
            agents: agents.collect(),
        }
    }

    /// Not with the state locked for long: every list of Terminals asks it.
    fn back(&self, agent: Agent) -> Result<(), String> {
        let (left, replaced) = {
            let mut state = self.lock();
            if state.looking {
                return Err("an update runs now; try again when it is done".into());
            }
            state.looking = true;
            let seen = state.seen.get(&agent);
            // The newest can be unknown, and then it is this one that must not come again.
            let left = seen.and_then(|it| it.newest.clone().or(it.version.clone()));
            (left, state.kept.replaced.clone())
        };
        let env = env();
        let done = updates::alone(&env)
            .and_then(|_alone| updates::back(agent, &env, &replaced, &mut |it| self.keep_old(it)));
        let now = updates::find(agent, &env);
        {
            let mut state = self.lock();
            let state = &mut *state;
            state.looking = false;
            let back = now.as_ref();
            let back = back.and_then(|it| updates::may_go_back(agent, it, &state.kept.replaced));
            if let Some(seen) = state.seen.get_mut(&agent) {
                (seen.version, seen.back) = (now.and_then(|it| it.version), back);
            }
            if let Some(left) = left.filter(|_| done.is_ok()) {
                state.kept.held.insert(agent, left);
            }
        }
        self.save();
        done
    }

    fn wake(&self, state: &mut State) {
        state.asked = true;
        self.woken.notify_all();
    }
}

#[derive(Deserialize)]
struct Switch {
    on: bool,
}

#[derive(Deserialize)]
struct Now {
    agent: Option<Agent>,
}

#[derive(Deserialize)]
struct Which {
    agent: Agent,
}

#[derive(Deserialize)]
struct Commands {
    agent: Agent,
    commands: Vec<String>,
}

pub(super) fn is(method: &str) -> bool {
    enabled() && method.starts_with("agent_updates_")
}

pub(super) fn call(
    d: &Daemon,
    who: Requester,
    method: &str,
    params: Value,
) -> Result<Value, String> {
    fn read<T: serde::de::DeserializeOwned>(params: Value) -> Result<T, String> {
        serde_json::from_value(params).map_err(|error| error.to_string())
    }
    let keeper = KEEPER.get().ok_or("this is not an Ottiri Host")?;
    super::host_update::authorized(d, who)?;
    if ottiri_protocol::agent_updates::person_only(method) {
        let reg = d.reg.lock().unwrap_or_else(|e| e.into_inner());
        super::rights_person::check(&reg, who.ingress, who.pid).map_err(|it| it.to_string())?;
    }
    match method {
        "agent_updates_info" => {}
        "agent_updates_now" => {
            let Now { agent } = read(params)?;
            let mut state = keeper.lock();
            state.wanted.extend(agent);
            keeper.wake(&mut state);
        }
        "agent_updates_set" => {
            let Switch { on } = read(params)?;
            let mut state = keeper.lock();
            state.kept.on = on;
            if on {
                keeper.wake(&mut state);
            }
            drop(state);
            keeper.save();
        }
        "agent_updates_commands" => {
            let Commands { agent, commands } = read(params)?;
            let commands = commands.into_iter().map(|it| it.trim().to_owned());
            let commands: Vec<_> = commands.filter(|it| !it.is_empty()).collect();
            if commands.len() > COMMANDS_MAX || commands.iter().any(|it| it.len() > COMMAND_MAX) {
                return Err("these are too many or too long commands".into());
            }
            let mut state = keeper.lock();
            match commands.is_empty() {
                true => _ = state.kept.commands.remove(&agent),
                false => _ = state.kept.commands.insert(agent, commands),
            }
            keeper.wake(&mut state);
            drop(state);
            keeper.save();
        }
        "agent_updates_back" => {
            keeper.back(read::<Which>(params)?.agent)?;
            super::artifacts::changed(d);
        }
        _ => return Err(format!("unknown method {method}")),
    }
    Ok(json!(keeper.info()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_that_cannot_be_read_never_switches_updates_on() {
        let mut kept = Kept {
            on: false,
            ..Default::default()
        };
        kept.commands.insert(Agent::Codex, vec!["update".into()]);
        let mut text = serde_json::to_value(&kept).unwrap();
        // From a build that knows more.
        text["commands"]["another"] = json!(["x"]);
        text["replaced"] = json!([{ "agent": "another" }]);
        let read = Kept::read(text.to_string().as_bytes());
        assert_eq!((read.on, &read.commands), (false, &kept.commands));
        assert!(!Kept::read(b"{ half").on && !Kept::read(b"").on);
    }
}
