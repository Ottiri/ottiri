//! The page about the agents of one computer. The computer decides and does everything
//! (`agent_updates_*`); this shows its last answer.
use super::*;
use ottiri_protocol::{
    agent_updates::{AgentState as Agent, AgentUpdates},
    cap::AGENT_UPDATES,
};
use serde_json::json;

#[derive(Default)]
pub(super) struct Agents {
    /// The last answer of each Host.
    said: HashMap<String, AgentUpdates>,
    /// Questions that wait for one, by Host. The page asks again and again.
    asking: HashSet<String>,
    /// The Host on the page, and why its last answer was a refusal.
    shown: String,
    refused: String,
    /// It was only a look. The next one that works takes it away.
    passing: bool,
}

pub(super) fn older(info: &TerminalInfo) -> String {
    let words = |it: &ottiri_protocol::agent_updates::OlderAgent| {
        let (runs, installed) = (label(&it.runs), label(&it.installed));
        format!(
            "It runs {} {runs}. A new session gets {installed}.",
            kind(info)
        )
    };
    info.older_agent.as_ref().map(words).unwrap_or_default()
}

fn name(agent: &str) -> &str {
    match agent {
        "claude" => "Claude",
        "codex" => "Codex",
        "pi" => "Pi",
        other => other,
    }
}

/// The end of a reason says what went wrong, and a label keeps only so much.
fn end(why: &str) -> String {
    match why.chars().count().checked_sub(220) {
        None | Some(0) => why.into(),
        Some(more) => format!("…{}", why.chars().skip(more).collect::<String>()),
    }
}

fn row(agent: &Agent) -> AgentRow {
    let version = agent.version.as_deref();
    let newest = agent.newest.as_deref();
    let behind = newest
        .is_some_and(|newest| ottiri_agent_updates::is_newer(newest, version.unwrap_or_default()));
    let versions = match (version, newest) {
        (Some(version), Some(newest)) if behind => format!("{version} → {newest}"),
        (Some(version), Some(_)) => format!("{version} · newest"),
        (Some(version), None) => version.into(),
        (None, _) => "unknown version".into(),
    };
    let way = match agent.commands.is_empty() {
        true if agent.how.starts_with("a way") => format!("installed in {}", agent.how),
        true => format!("installed by {}", agent.how),
        false => "updated with your command".into(),
    };
    let (detail, warns) = match &agent.failed {
        _ if agent.updating => ("Updating…".into(), false),
        Some(why) => (format!("Not updated: {}", end(why)), true),
        None if behind && !agent.can => (
            "Ottiri cannot update it. Set a command that does.".into(),
            true,
        ),
        None if behind && agent.waits => {
            let who = match agent.commands.is_empty() {
                true => agent.how.as_str(),
                false => "your command",
            };
            (format!("There is nothing newer from {who} yet."), false)
        }
        None if behind && agent.held => (
            "You went back from the newest version. Ottiri waits for the next one.".into(),
            false,
        ),
        None => Default::default(),
    };
    AgentRow {
        id: agent.agent.as_str().into(),
        name: name(&agent.agent).into(),
        line: label(&format!("{versions} · {way}")).into(),
        detail: label(&detail).into(),
        warns,
        offer: behind && agent.can && !agent.updating,
        back: label(agent.back.as_deref().unwrap_or_default()).into(),
        commands: agent.commands.join("\n").into(),
    }
}

impl App {
    /// Ask a Host about its agents, or let it do something with them, and show its answer.
    pub(super) fn agents_ask(&self, host: &str, what: &'static str, with: serde_json::Value) {
        let host = self.hosts.current(host).unwrap_or_else(|| host.into());
        {
            let mut agents = self.agents.borrow_mut();
            if agents.shown != host {
                agents.shown = host.clone();
                agents.refused.clear();
            }
        }
        // Never those of the computer before.
        self.show_agents();
        if what == "info" && !self.agents.borrow_mut().asking.insert(host.clone()) {
            return;
        }
        self.ask_agents(host, what, with);
    }

    fn ask_agents(&self, host: String, what: &'static str, with: serde_json::Value) {
        let reader = self.hosts.reader(&host);
        std::thread::spawn(move || {
            let method = format!("agent_updates_{what}");
            let said = reader.and_then(|reader| reader.ask::<AgentUpdates>(&method, with));
            post(move |app| {
                {
                    let mut agents = app.agents.borrow_mut();
                    if what == "info" {
                        agents.asking.remove(&host);
                    }
                    let shown = agents.shown == host;
                    match said {
                        Ok(said) => {
                            // A refusal stays until something else was done.
                            if shown && (what != "info" || agents.passing) {
                                agents.refused.clear();
                            }
                            agents.said.insert(host, said);
                        }
                        Err(why) if shown => {
                            agents.refused = why;
                            agents.passing = what == "info";
                        }
                        Err(_) => {}
                    }
                }
                app.show_agents();
                app.show_builds(&app.hosts.snapshot());
            });
        });
    }

    /// Settings opens: its list says where an agent was not updated.
    pub(super) fn look_at_agents(&self) {
        for host in self.hosts.snapshot() {
            let mut can = host.status.daemon_capabilities.iter();
            let id = host.status.host.clone();
            if host.status.usable()
                && can.any(|it| it == AGENT_UPDATES)
                && self.agents.borrow_mut().asking.insert(id.clone())
            {
                self.ask_agents(id, "info", json!({}));
            }
        }
    }

    pub(super) fn flip_agents(&self, host: &str) {
        let on = self.ui.global::<AgentsState>().get_on();
        self.agents_ask(host, "set", json!({ "on": !on }));
    }

    /// Which agents of a Host were not updated, in words.
    pub(super) fn agents_failed(&self, host: &str) -> Option<String> {
        let agents = self.agents.borrow();
        let failed = agents.said.get(host)?.agents.iter();
        let failed = failed.filter(|it| it.failed.is_some());
        let failed: Vec<_> = failed.map(|it| name(&it.agent)).collect();
        (!failed.is_empty()).then(|| format!("{} not updated", failed.join(", ")))
    }

    fn show_agents(&self) {
        let agents = self.agents.borrow();
        let said = agents.said.get(&agents.shown);
        let ui = self.ui.global::<AgentsState>();
        ui.set_known(said.is_some());
        ui.set_on(said.is_some_and(|it| it.on));
        ui.set_looking(said.is_some_and(|it| it.looking));
        let problem = said
            .and_then(|it| it.problem.as_deref())
            .unwrap_or_default();
        let message = if agents.refused.is_empty() {
            problem
        } else {
            &agents.refused
        };
        ui.set_message(label(message).into());
        let rows = said.iter().flat_map(|it| &it.agents).map(row);
        sync(&self.agent_rows, rows.collect());
    }
}
