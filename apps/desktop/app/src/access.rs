//! Agent access: which sessions an agent may use, and what it asks for. Links, Control and
//! their rules are the Host's (docs/adr/0012); this module reads what the Hosts list, words it,
//! and turns a person's decision into one change. It sends nothing and decides nothing.
//!
//! Whatever gives more needs a confirmation. It is worked out again when the person confirms,
//! and nothing is sent when it is no longer what they read.
use crate::workspace::{Key, SessionKey, kind, title};
use ottiri_hostlink::{
    HostSnapshot, LOCAL_HOST_ID, RightsError,
    cross_host::{ControlStatus, CrossView, LinkChange, LinkDone, LinkEnds, RemovalState},
    ring::hosts::AvailableHost,
};
use ottiri_protocol::{
    agent_control::{
        Grantor, RequestedRight, RightRequest, RightsChange, TerminalRef, TerminalRights,
    },
    cap,
    msg::{AgentStatus, TerminalInfo},
    projects::{Answer, manager_key, started_by},
};
use ottiri_terminal::place;
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

const CHANGED: &str = "Agent access changed meanwhile. Read it again before you decide.";
const GONE: &str = "One of the sessions is no longer there.";
const ANSWERED: &str = "This request is no longer waiting.";

/// What all Hosts list now.
pub struct World<'a> {
    pub hosts: &'a [HostSnapshot],
    pub known: &'a [AvailableHost],
    pub titles: &'a HashMap<SessionKey, String>,
    pub work: &'a crate::projects::World,
    /// Hosts reached only over SSH: their own people say who works together there (ADR-0019).
    pub apart: &'a HashSet<String>,
}

/// Words of an agent, a session or another Host, for a sentence that quotes them: they cannot
/// end the quotation.
fn text(s: &str) -> String {
    crate::label(s).replace(['“', '”', '„', '"'], "'")
}

impl World<'_> {
    fn row(&self, host: &str) -> Option<&AvailableHost> {
        let named = |row: &&AvailableHost| row.id == host || row.aliases.iter().any(|a| a == host);
        self.known.iter().find(named)
    }

    fn snapshot(&self, host: &str) -> Option<&HostSnapshot> {
        self.hosts.iter().find(|it| it.status.host == host)
    }

    /// The sessions of a Host that is connected.
    fn listed(&self, host: &str) -> Option<&[TerminalInfo]> {
        let host = self.snapshot(host).filter(|host| host.status.usable())?;
        host.terminals.as_deref()
    }

    pub fn info(&self, (host, id): &Key) -> Option<&TerminalInfo> {
        let list = self.snapshot(host)?.terminals.as_ref()?;
        list.iter().find(|info| info.terminal == *id)
    }

    fn rights(&self, key: &Key) -> Option<&TerminalRights> {
        self.info(key)?.rights.as_ref()
    }

    fn can(&self, host: &str, capabilities: &[&str]) -> bool {
        self.snapshot(host).is_some_and(|host| {
            let has = |wanted: &&str| host.status.daemon_capabilities.iter().any(|c| c == *wanted);
            capabilities.iter().all(has)
        })
    }

    /// Whether a Host takes rights that reach over two Hosts.
    fn reaches(&self, host: &str) -> bool {
        let needed = [
            cap::AGENT_PEER,
            cap::TERM_RIGHTS_READ,
            cap::TERM_CONTROL_DEBT,
        ];
        self.can(host, &needed)
    }

    fn host_name(&self, host: &str) -> String {
        match self.row(host) {
            _ if host == LOCAL_HOST_ID => "this computer".into(),
            Some(row) => text(&row.name),
            None => text(host),
        }
    }

    /// How the Ring names a Host in a [`TerminalRef`].
    fn ring_key(&self, host: &str) -> Option<String> {
        let key = self.row(host)?.daemon_key.as_ref()?;
        serde_json::to_value(key).ok()?.as_str().map(str::to_owned)
    }

    /// The session `to` names for the Host `base`. `None`: on a Host nobody here knows.
    fn place(&self, base: &str, to: &TerminalRef) -> Option<Key> {
        let Some(key) = &to.host else {
            return Some((base.into(), to.terminal));
        };
        let hosts = self.hosts.iter().map(|host| host.status.host.as_str());
        let mut hosts = std::iter::once(base).chain(hosts);
        let host = hosts.find(|host| self.ring_key(host).as_ref() == Some(key))?;
        Some((host.into(), to.terminal))
    }

    /// How another Host names this session.
    fn abroad(&self, key: &Key) -> Option<TerminalRef> {
        Some(TerminalRef {
            host: Some(self.ring_key(&key.0)?),
            terminal: key.1,
        })
    }

    pub fn title(&self, key: &Key) -> String {
        match self.info(key) {
            Some(info) => text(&title(&key.0, info, self.titles)),
            None => format!("Session {}", &key.1.to_string()[..8]),
        }
    }

    /// A session for a sentence that a person decides on: its name alone does not say which
    /// one it is.
    fn named(&self, key: &Key) -> String {
        let host = self.host_name(&key.0);
        let title = self.title(key);
        let Some(info) = self.info(key) else {
            return format!("“{title}” on {host}");
        };
        let project = text(place::name(&info.spec.cwd));
        format!(
            "“{title}” ({} in {project}{}) on {host}",
            text(kind(info)),
            self.mark(key)
        )
    }

    /// Part of the ID, when another session of that Host looks the same.
    fn mark(&self, key: &Key) -> String {
        let looks = |info: &TerminalInfo| {
            let title = self.title(&(key.0.clone(), info.terminal));
            (title, info.spec.cwd.clone(), kind(info).to_owned())
        };
        let list = self
            .snapshot(&key.0)
            .and_then(|host| host.terminals.as_ref());
        let me = self.info(key).map(looks);
        let twin = list
            .into_iter()
            .flatten()
            .any(|info| info.terminal != key.1 && Some(looks(info)) == me);
        match twin {
            true => format!(", ID {}", &key.1.to_string()[..8]),
            false => String::new(),
        }
    }

    fn detail(&self, key: &Key) -> String {
        let host = self.host_name(&key.0);
        match self.info(key) {
            Some(info) => {
                let project = text(place::name(&info.spec.cwd));
                format!(
                    "{} · {project}{} · on {host}",
                    text(kind(info)),
                    self.mark(key)
                )
            }
            None => format!("On {host}"),
        }
    }

    /// The Link from `holder` to `target`, and whether it may answer prompts. The Host of the
    /// target decides; the holder's copy counts only while that Host's list is unknown.
    fn link(&self, holder: &Key, target: &Key) -> Option<bool> {
        let copy = || {
            let links = &self.rights(holder)?.links;
            let is = |to: &TerminalRef| self.place(&holder.0, to).as_ref() == Some(target);
            let link = links.iter().find(|link| is(&link.target))?;
            Some(link.answer_prompts)
        };
        if holder.0 == target.0 {
            return copy();
        }
        if self
            .snapshot(&target.0)
            .is_none_or(|host| host.terminals.is_none())
        {
            return copy();
        }
        let me = self.abroad(holder)?;
        Some(self.rights(target)?.inbound_from(&me)?.answer_prompts)
    }

    /// The state of the holder's slot on the target's Host, as shown now. A change names it,
    /// and is refused when somebody changed the slot since.
    fn revision(&self, holder: &Key, target: &Key) -> Option<u64> {
        if holder.0 == target.0 {
            return None;
        }
        let me = self.abroad(holder)?;
        self.info(target)?;
        let Some(rights) = self.rights(target) else {
            return Some(0);
        };
        let link = rights.inbound_from(&me).map(|link| link.rev);
        let removed = || rights.removed.iter().find(|it| it.holder == me);
        Some(link.or_else(|| Some(removed()?.rev)).unwrap_or(0))
    }

    /// Why this session has no agent access now.
    pub fn unavailable(&self, key: &Key) -> Option<&'static str> {
        let Some(info) = self.info(key) else {
            return Some("This session is no longer there.");
        };
        if info.spec.direct_agent().is_none() {
            Some("Only sessions that run an agent have agent access.")
        } else if self.listed(&key.0).is_none() {
            Some("The Host is offline.")
        } else if !self.can(&key.0, &[cap::AGENT_CONTROL]) {
            Some("Update this session's Host first.")
        } else {
            None
        }
    }

    /// Why `holder` cannot get a Link to `target`.
    fn blocked(&self, holder: &Key, target: &Key) -> Option<&'static str> {
        let info = self.info(target)?;
        let across = holder.0 != target.0;
        if info.spec.direct_agent().is_none() {
            Some("Not an agent")
        } else if self.listed(&target.0).is_none() {
            Some("Host is offline")
        } else if !self.can(&target.0, &[cap::AGENT_CONTROL]) {
            Some("Update its Host first")
        } else if across && (self.abroad(holder).is_none() || self.abroad(target).is_none()) {
            Some("Both Hosts must be in your Ring")
        } else if across && !(self.reaches(&holder.0) && self.reaches(&target.0)) {
            Some("Update both Hosts first")
        } else {
            None
        }
    }

    /// Control reaches the other Hosts of the Ring when there are any.
    fn control_across(&self, host: &str) -> bool {
        let other = |row: &AvailableHost| row.daemon_key.is_some() && row.id != host;
        self.ring_key(host).is_some() && self.known.iter().any(other)
    }

    fn by(&self, base: &str, by: &Grantor) -> String {
        match by {
            Grantor::Desktop => "given on a computer".into(),
            Grantor::Mobile => "given on a phone".into(),
            Grantor::User => "given on the command line".into(),
            Grantor::Terminal { terminal } => match self.place(base, terminal) {
                Some(key) => format!("given by “{}”", self.title(&key)),
                None => "given by an unknown session".into(),
            },
            Grantor::OtherAgent => "given by another agent".into(),
        }
    }
}

/// One line of the dialog. `id` stays with what the line is about while the list changes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Row {
    pub id: String,
    pub heading: String,
    pub title: String,
    pub detail: String,
    pub warning: String,
    /// A setting that is on or off, and its label.
    pub check: String,
    pub on: bool,
    pub first: &'static str,
    pub second: &'static str,
}

fn heading(heading: &str, detail: &str) -> Row {
    Row {
        heading: heading.into(),
        detail: detail.into(),
        ..Default::default()
    }
}

/// A Link the dialog shows, seen from one of its ends.
#[derive(Clone, Debug, PartialEq)]
struct Shown {
    /// The other end, as the Host of this session names it.
    other: TerminalRef,
    place: Option<Key>,
    answers: bool,
    by: Grantor,
    /// The two Hosts do not list the same.
    warning: Option<&'static str>,
}

fn row_id(kind: &str, other: &TerminalRef) -> String {
    let host = other.host.as_deref().unwrap_or_default();
    format!("{kind} {host} {}", other.terminal)
}

/// The Links this session holds. For a session elsewhere its own Host has the say.
fn outbound(world: &World, holder: &Key) -> Vec<Shown> {
    let mut found: Vec<Shown> = Vec::new();
    for link in world
        .rights(holder)
        .into_iter()
        .flat_map(|rights| &rights.links)
    {
        let place = world.place(&holder.0, &link.target);
        let across = place.as_ref().filter(|place| place.0 != holder.0);
        let there = across.and_then(|place| world.link(holder, place));
        let missing = there.is_none() && across.is_some_and(|p| world.listed(&p.0).is_some());
        found.push(Shown {
            other: link.target.clone(),
            answers: there.unwrap_or(link.answer_prompts),
            by: link.by.clone(),
            warning: missing.then_some("Its Host does not confirm this Link."),
            place,
        });
    }
    let Some(me) = world.abroad(holder) else {
        return found;
    };
    for host in world
        .hosts
        .iter()
        .filter(|host| host.status.host != holder.0)
    {
        for info in host.terminals.iter().flatten() {
            let key = (host.status.host.clone(), info.terminal);
            let link = info
                .rights
                .as_ref()
                .and_then(|rights| rights.inbound_from(&me));
            let (Some(link), Some(other)) = (link, world.abroad(&key)) else {
                continue;
            };
            if found.iter().any(|shown| shown.place.as_ref() == Some(&key)) {
                continue;
            }
            found.push(Shown {
                other,
                place: Some(key),
                answers: link.answer_prompts,
                by: link.by.clone(),
                warning: Some("The Link works, but this session's Host does not list it."),
            });
        }
    }
    found
}

/// The Links other sessions hold to this one. This session's Host has the say.
fn inbound(world: &World, target: &Key) -> Vec<Shown> {
    let rights = world.rights(target).into_iter();
    let links = rights.flat_map(|rights| &rights.inbound).map(|link| Shown {
        other: link.holder.clone(),
        place: world.place(&target.0, &link.holder),
        answers: link.answer_prompts,
        by: link.by.clone(),
        warning: None,
    });
    links.collect()
}

/// `agent`: what the target of the Link runs.
fn link_row(world: &World, base: &str, kind: &str, link: &Shown, agent: Option<&str>) -> Row {
    let by = world.by(base, &link.by);
    let known = link.place.is_some();
    Row {
        id: row_id(kind, &link.other),
        title: match &link.place {
            Some(place) => world.title(place),
            None => format!("Session {}", &link.other.terminal.to_string()[..8]),
        },
        detail: match &link.place {
            Some(place) => format!("{} · {by}", world.detail(place)),
            None => format!("On a Host this window does not know · {by}"),
        },
        warning: link.warning.unwrap_or_default().into(),
        // Pi asks no permission.
        check: if known && agent != Some("pi") {
            "May answer permission prompts".into()
        } else {
            String::new()
        },
        on: link.answers,
        // The Host of an unknown holder cannot be told.
        second: if known || kind == "to" { "Remove" } else { "" },
        ..Default::default()
    }
}

/// What a session asks for, on one line. The words in quotes are the agent's.
pub fn asked(world: &World, holder: &Key, request: &RightRequest) -> String {
    match &request.right {
        RequestedRight::Control => "Asks for Control".into(),
        RequestedRight::Link {
            target: Some(target),
            ..
        } => match world.place(&holder.0, target) {
            Some(key) if world.info(&key).is_some() => {
                format!("Asks for a Link to {}", world.named(&key))
            }
            _ => "Asks for a Link to a session that is not listed".into(),
        },
        RequestedRight::Link { target_hint, .. } => {
            let hint = text(target_hint.as_deref().unwrap_or_default());
            format!("Asks for a Link to “{hint}”")
        }
        RequestedRight::RingRemove { member, .. } => {
            format!("Asks to remove “{}” from the Ring", text(&member.name))
        }
        RequestedRight::Other { .. } => "Asks for something this Ottiri does not know".into(),
    }
}

fn reason(request: &RightRequest) -> String {
    match request.reason.as_deref().map(text) {
        Some(reason) if !reason.trim().is_empty() => format!("Reason: “{reason}”"),
        _ => "No reason given".into(),
    }
}

/// The latest request of a session, for the overviews: what is asked, and why.
pub fn latest(world: &World, key: &Key) -> Option<(String, String)> {
    let request = world.rights(key)?.requests.last()?;
    Some((asked(world, key, request), reason(request)))
}

/// Whether an agent waits for an answer to a request.
pub fn waiting(info: &TerminalInfo) -> Option<&RightRequest> {
    info.rights.as_ref()?.requests.last()
}

pub fn has_control(info: &TerminalInfo) -> bool {
    info.rights.as_ref().is_some_and(|rights| rights.control)
}

/// Whether the agent can reach another session.
pub fn holds(info: &TerminalInfo) -> bool {
    let rights = info.rights.as_ref();
    rights.is_some_and(|rights| rights.control || !rights.links.is_empty())
}

fn request_row(world: &World, holder: &Key, request: &RightRequest) -> Row {
    let (first, warning) = match &request.right {
        RequestedRight::Control => ("Give Control…", String::new()),
        RequestedRight::Link {
            target,
            answer_prompts,
            ..
        } => {
            let named = target
                .as_ref()
                .and_then(|target| world.place(&holder.0, target));
            let warning = match answer_prompts {
                true => "Also asks to answer permission prompts.",
                false => "",
            };
            match named.filter(|key| world.info(key).is_some()) {
                Some(_) => ("Give Link…", warning.into()),
                None => ("Choose session…", warning.into()),
            }
        }
        RequestedRight::RingRemove { .. } => (
            "",
            "Agents cannot remove devices through Ottiri. If you agree, remove it yourself \
             in Settings, Computers."
                .into(),
        ),
        RequestedRight::Other { .. } => ("", "Update Ottiri to give this.".into()),
    };
    Row {
        id: format!("request {}", request.id),
        title: asked(world, holder, request),
        detail: reason(request),
        warning,
        first,
        second: "Decline",
        ..Default::default()
    }
}

/// Where Control, or its removal, has not arrived yet.
fn control_waits(report: &ControlStatus) -> Vec<String> {
    let mut lines = Vec::new();
    let held = report.held.as_ref();
    for host in held.iter().flat_map(|held| &held.owed) {
        let host = text(&host.name);
        lines.push(format!(
            "The agent keeps Control on {host} until that Host is reached."
        ));
    }
    for host in &report.hosts {
        let name = text(&host.name);
        match held {
            Some(held) if held.on && host.generation != Some(Some(held.generation)) => {
                lines.push(match host.blocked {
                    true => format!("{name} has a newer change and does not take this Control."),
                    false => format!("Control has not reached {name} yet."),
                });
            }
            Some(held) if !held.on && matches!(host.generation, Some(Some(_))) => {
                let line = format!("The agent keeps Control on {name} until that Host is reached.");
                if !lines.contains(&line) {
                    lines.push(line);
                }
            }
            _ => {}
        }
    }
    lines
}

/// What comes from the Project of a session while its agents communicate (docs/adr/0019).
fn team(world: &World, key: &Key) -> Vec<Row> {
    let of = |key: &Key, info: &TerminalInfo| world.work.of(&key.0, info);
    let Some(id) = world.info(key).and_then(|info| of(key, info)) else {
        return Vec::new();
    };
    if !world.work.list.talks(&id) {
        return Vec::new();
    }
    let name = text(&world.work.name(&id));
    let mut rows = vec![heading(
        "THROUGH THE PROJECT",
        &format!(
            "The agents in “{name}” may message each other and read each other's conversations. \
             The menu of the project turns this off."
        ),
    )];
    let knows = |key: &Key| world.can(&key.0, &[cap::ROLES]);
    if world.apart.contains(&key.0) {
        rows[0].warning = "Not this one: its Host is not in your Ring.".into();
        return rows;
    }
    if !knows(key) {
        rows[0].warning = "Not this one: update its Host first.".into();
        return rows;
    }
    for host in world.hosts {
        for info in host.terminals.iter().flatten() {
            let other = (host.status.host.clone(), info.terminal);
            let ended = info.exit_code.is_some() || info.agent_status == Some(AgentStatus::Ended);
            let agent = info.spec.direct_agent();
            if other == *key || ended || agent.is_none() || of(&other, info).as_ref() != Some(&id) {
                continue;
            }
            let old = match world.apart.contains(&other.0) {
                true => Some("Its Host is not in your Ring"),
                false => (!knows(&other)).then_some("Update its Host first"),
            };
            let pi = agent == Some("pi") && !world.can(&other.0, &[cap::AGENT_PI]);
            let pi = pi.then_some("Update its Host first");
            let role = world.work.role(&other.0, info);
            let role = role.map(|it| format!("{} · ", text(&it.name)));
            rows.push(Row {
                id: format!("team {} {}", other.0, other.1),
                title: world.title(&other),
                detail: format!("{}{}", role.unwrap_or_default(), world.detail(&other)),
                warning: world
                    .blocked(key, &other)
                    .or(old)
                    .or(pi)
                    .unwrap_or_default()
                    .into(),
                ..Default::default()
            });
        }
    }
    rows
}

/// Which agent started a session, and what that one answered there (docs/adr/0020).
fn started(world: &World, key: &Key) -> Vec<Row> {
    let Some((info, by)) = world
        .info(key)
        .and_then(|info| Some((info, started_by(&info.meta)?)))
    else {
        return Vec::new();
    };
    let mut all = world.hosts.iter().flat_map(|host| {
        let list = host.terminals.iter().flatten();
        list.map(move |info| (host.status.host.clone(), info))
    });
    let starter = all.find(|(_, it)| manager_key(&it.meta, &it.terminal.to_string()) == by);
    let title = match &starter {
        Some((host, it)) => world.title(&(host.clone(), it.terminal)),
        None => "An agent that is not there any more".into(),
    };
    let list = &world.work.list;
    let id = world.work.of(&key.0, info);
    let manages = id.as_deref().filter(|id| {
        let manager = list.acting(&world.work.roles, id);
        list.talks(id) && manager.is_some_and(|it| it.key == by)
    });
    let may = match manages.map(|id| list.answers(id)) {
        None => "",
        Some(false) => {
            "As the project manager it may close this session. It is told when this session \
             finishes, and you are not."
        }
        Some(true) => {
            "As the project manager it may close this session and answer its permission prompts. \
             It is told when this session finishes, and you are not."
        }
    };
    let mut rows = vec![
        heading("STARTED BY", may),
        Row {
            title,
            detail: starter
                .map(|(host, it)| world.detail(&(host, it.terminal)))
                .unwrap_or_default(),
            ..Default::default()
        },
    ];
    let answers = Answer::all(&info.meta);
    if !answers.is_empty() {
        rows.push(heading("ANSWERED BY THE PROJECT MANAGER", ""));
        rows.extend(answers.iter().rev().map(|it| Row {
            title: text(&it.answer),
            detail: text(&it.question),
            ..Default::default()
        }));
    }
    rows
}

/// Everything about one session.
pub fn rows(
    world: &World,
    key: &Key,
    report: Option<&ControlStatus>,
    owed: &CrossView,
) -> Vec<Row> {
    let none = TerminalRights::default();
    let rights = world.rights(key).unwrap_or(&none);
    let mut rows = Vec::new();
    if !rights.requests.is_empty() {
        rows.push(heading("REQUESTS", ""));
        let requests = rights.requests.iter();
        rows.extend(requests.map(|request| request_row(world, key, request)));
    }
    rows.push(Row {
        id: "control".into(),
        check: "Control".into(),
        detail: "The agent acts as you in Ottiri, on every Host. It cannot answer permission \
                 prompts."
            .into(),
        warning: report.map(control_waits).unwrap_or_default().join("\n"),
        on: rights.control,
        ..Default::default()
    });
    rows.push(heading(
        "LINKS FROM THIS SESSION",
        "Its agent may message these agents, read their conversations, compact them and start \
         their new sessions.",
    ));
    let links = outbound(world, key);
    rows.extend(links.iter().map(|link| {
        let target = link.place.as_ref().and_then(|key| world.info(key));
        let agent = target.and_then(|info| info.spec.direct_agent());
        link_row(world, &key.0, "to", link, agent)
    }));
    rows.push(Row {
        id: "add".into(),
        first: "Add Link…",
        ..Default::default()
    });
    rows.extend(started(world, key));
    rows.extend(team(world, key));
    let links = inbound(world, key);
    if !links.is_empty() {
        rows.push(heading(
            "LINKS TO THIS SESSION",
            "These agents may message this one, read its conversation, compact it and start its \
             new session. So may agents with Control.",
        ));
        let agent = world.info(key).and_then(|info| info.spec.direct_agent());
        rows.extend(
            links
                .iter()
                .map(|link| link_row(world, &key.0, "from", link, agent)),
        );
    }
    let me = world.abroad(key);
    let mine = owed.removals.iter().filter(|it| {
        me.as_ref()
            .is_some_and(|me| [&it.holder, &it.target].contains(&me))
    });
    let mut mine = mine.peekable();
    if mine.peek().is_some() || owed.error.is_some() {
        rows.push(heading("REMOVALS NOT CONFIRMED", ""));
    }
    rows.extend(mine.map(|removal| {
        Row {
            title: match world.place(&key.0, &removal.target) {
                Some(target) if target == *key => match world.place(&key.0, &removal.holder) {
                    Some(holder) => format!("Link from {}", world.named(&holder)),
                    None => "Link from a session on another Host".into(),
                },
                Some(target) => format!("Link to {}", world.named(&target)),
                None => format!("Link to a session on {}", text(&removal.target_name)),
            },
            warning: match removal.state {
                RemovalState::Pending => "The Link works until its Host is reached.".into(),
                RemovalState::Conflict => {
                    "Not removed: the Link changed meanwhile. Remove it again \
                                       if it should go."
                        .into()
                }
                RemovalState::Failed => format!(
                    "The Link still works. Its Host could not remove it; Ottiri keeps trying. {}",
                    text(removal.error.as_deref().unwrap_or_default())
                ),
            },
            ..Default::default()
        }
    }));
    rows.extend(owed.error.iter().map(|error| Row {
        warning: format!("The list of open removals cannot be saved: {}", text(error)),
        ..Default::default()
    }));
    rows
}

/// The sessions a Link can go to. `request`: also those that already have one, because the
/// answer can add the right to answer prompts.
pub fn candidates(world: &World, holder: &Key, request: bool) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut hosts: Vec<_> = world.hosts.iter().collect();
    hosts.sort_by_key(|host| {
        let id = &host.status.host;
        (id != LOCAL_HOST_ID, world.host_name(id))
    });
    for host in hosts {
        for info in host.terminals.iter().flatten() {
            let key = (host.status.host.clone(), info.terminal);
            let ended = info.exit_code.is_some() || info.agent_status == Some(AgentStatus::Ended);
            if key == *holder || ended || info.spec.direct_agent().is_none() {
                continue;
            }
            let linked = world.link(holder, &key).is_some();
            let why = world.blocked(holder, &key);
            let why = why.or((linked && !request).then_some("Has a Link already"));
            rows.push(Row {
                id: format!("pick {} {}", key.0, key.1),
                title: world.title(&key),
                detail: world.detail(&key),
                warning: why.unwrap_or_default().into(),
                first: if why.is_none() { "Choose" } else { "" },
                ..Default::default()
            });
        }
    }
    rows
}

/// What a press on a line means.
#[derive(Clone, Debug, PartialEq)]
pub enum Press {
    Confirm(Wish),
    /// Choose the other session, for a request or a new Link.
    Choose(Option<Uuid>),
    Send(Change),
}

/// Something that gives an agent more. A person confirms it.
#[derive(Clone, Debug, PartialEq)]
pub enum Wish {
    Control { request: Option<Uuid> },
    Link { target: Key, request: Option<Uuid> },
    Answers { holder: Key, target: Key },
}

/// One change to send.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    /// To the one Host that keeps it.
    Here(Key, RightsChange),
    Across(LinkEnds, LinkChange),
    /// On every Host of the Ring.
    Control {
        of: Key,
        on: bool,
        request: Option<Uuid>,
    },
}

fn ends(holder: &Key, target: &Key) -> LinkEnds {
    LinkEnds {
        holder_host: holder.0.clone(),
        holder: holder.1,
        target_host: target.0.clone(),
        target: target.1,
    }
}

/// `what`: the setting (0), the first (1) or the second button (2) of the line `id`.
pub fn press(world: &World, key: &Key, id: &str, what: i32) -> Result<Press, String> {
    let mut parts = id.split(' ');
    let kind = parts.next().unwrap_or_default();
    match (kind, what) {
        ("control", 0) => {
            let on = !world.rights(key).is_some_and(|rights| rights.control);
            Ok(match on {
                true => Press::Confirm(Wish::Control { request: None }),
                false => Press::Send(control(world, key, false, None)),
            })
        }
        ("add", 1) => Ok(Press::Choose(None)),
        ("request", 1 | 2) => {
            let request = find(world, key, parts.next())?;
            if what == 2 {
                let change = RightsChange::Decline {
                    request: request.id,
                };
                return Ok(Press::Send(Change::Here(key.clone(), change)));
            }
            let request_id = Some(request.id);
            match &request.right {
                RequestedRight::Control => Ok(Press::Confirm(Wish::Control {
                    request: request_id,
                })),
                RequestedRight::Link { target, .. } => {
                    let target = target.as_ref().and_then(|to| world.place(&key.0, to));
                    let target = target.filter(|target| world.info(target).is_some());
                    Ok(target.map_or(Press::Choose(request_id), |target| {
                        Press::Confirm(Wish::Link {
                            target,
                            request: request_id,
                        })
                    }))
                }
                _ => Err("This cannot be given here.".into()),
            }
        }
        ("to" | "from", 0 | 2) => {
            let links = match kind {
                "to" => outbound(world, key),
                _ => inbound(world, key),
            };
            let link = links
                .into_iter()
                .find(|link| row_id(kind, &link.other) == id);
            let link = link.ok_or(CHANGED)?;
            let Some(other) = link.place else {
                // Only this session's own list can be put right.
                let change = RightsChange::LinkRemove { target: link.other };
                return match (kind, what) {
                    ("to", 2) => Ok(Press::Send(Change::Here(key.clone(), change))),
                    _ => Err(GONE.into()),
                };
            };
            let (holder, target) = match kind {
                "to" => (key.clone(), other),
                _ => (other, key.clone()),
            };
            if what == 0 && !link.answers {
                return Ok(Press::Confirm(Wish::Answers { holder, target }));
            }
            let across = holder.0 != target.0;
            let rev = world.revision(&holder, &target);
            let to = TerminalRef::local(target.1);
            Ok(Press::Send(match (what, across) {
                (0, false) => {
                    let change = RightsChange::LinkSetAnswer {
                        target: to,
                        answer_prompts: false,
                    };
                    Change::Here(holder, change)
                }
                (0, true) => {
                    let change = LinkChange::SetAnswer {
                        answer_prompts: false,
                        rev,
                    };
                    Change::Across(ends(&holder, &target), change)
                }
                (_, false) => Change::Here(holder, RightsChange::LinkRemove { target: to }),
                (_, true) => Change::Across(ends(&holder, &target), LinkChange::Remove { rev }),
            }))
        }
        _ => Err(CHANGED.into()),
    }
}

/// The session a line of the choice stands for.
pub fn picked(id: &str) -> Option<Key> {
    let (host, id) = id.strip_prefix("pick ")?.rsplit_once(' ')?;
    Some((host.into(), Uuid::parse_str(id).ok()?))
}

fn find<'a>(world: &'a World, key: &Key, id: Option<&str>) -> Result<&'a RightRequest, String> {
    let requests = world
        .rights(key)
        .into_iter()
        .flat_map(|rights| &rights.requests);
    let mut requests = requests.filter(|request| Some(request.id.to_string().as_str()) == id);
    requests.next().ok_or_else(|| ANSWERED.into())
}

fn control(world: &World, of: &Key, on: bool, request: Option<Uuid>) -> Change {
    if world.control_across(&of.0) {
        return Change::Control {
            of: of.clone(),
            on,
            request,
        };
    }
    let change = match request {
        Some(request) => RightsChange::Grant {
            request,
            target: None,
            answer_prompts: false,
        },
        None => RightsChange::Control { on },
    };
    Change::Here(of.clone(), change)
}

/// What a person reads before they give something.
#[derive(Clone, Debug, PartialEq)]
pub struct Question {
    pub wish: Wish,
    /// What it was worked out from. Names may change; this must not.
    basis: (Option<bool>, Option<u64>),
    pub title: &'static str,
    pub body: String,
    pub ok: &'static str,
    /// The request also asks to answer permission prompts. The person decides on it.
    pub offers_answers: bool,
}

impl Question {
    /// The request that it answers.
    pub fn request(&self) -> Option<Uuid> {
        match &self.wish {
            Wish::Control { request } | Wish::Link { request, .. } => *request,
            Wish::Answers { .. } => None,
        }
    }
}

/// The question for `wish` as things are now, for the session `key`.
pub fn question(world: &World, key: &Key, wish: Wish) -> Result<Question, String> {
    if let Some(why) = world.unavailable(key) {
        return Err(why.into());
    }
    let request = match &wish {
        Wish::Control { request } | Wish::Link { request, .. } => *request,
        Wish::Answers { .. } => None,
    };
    let request = match request {
        Some(id) => Some(find(world, key, Some(&id.to_string()))?),
        None => None,
    };
    let me = world.named(key);
    let (basis, title, body, ok, offers_answers) = match &wish {
        Wish::Control { .. } => {
            let held = world.rights(key).is_some_and(|rights| rights.control);
            let body = format!(
                "{me} can then see, open, rename, restart and end sessions on every Host. It can \
                 message every agent, read its conversation, compact it and start its new \
                 session, give and remove Links, and let devices into your Ring. It cannot answer permission prompts.\n\nControl stays on \
                 until you turn it off or the session ends."
            );
            (
                (Some(held), None),
                "Give this agent Control?",
                body,
                "Give Control",
                false,
            )
        }
        Wish::Link { target, .. } => {
            if target == key {
                return Err("A session cannot have a Link to itself.".into());
            }
            if world.info(target).is_none() {
                return Err(GONE.into());
            }
            if let Some(why) = world.blocked(key, target) {
                return Err(format!("{}: {why}.", world.title(target)));
            }
            let existing = world.link(key, target);
            if existing.is_some() && request.is_none() {
                return Err("This session already has that Link.".into());
            }
            let to = world.named(target);
            let body = match existing {
                Some(_) => format!("{me} already has a Link to {to}. That Link stays as it is."),
                None => format!(
                    "{me} can then message {to}, read its conversation, compact it and start its new session."
                ),
            };
            let asks = request.is_some_and(|request| {
                matches!(
                    request.right,
                    RequestedRight::Link {
                        answer_prompts: true,
                        ..
                    }
                )
            });
            let basis = (existing, world.revision(key, target));
            (
                basis,
                "Give this Link?",
                body,
                "Give Link",
                asks && existing != Some(true),
            )
        }
        Wish::Answers { holder, target } => {
            let existing = world.link(holder, target).ok_or(CHANGED)?;
            let body = format!(
                "{} can then approve what {} asks for, including running commands, without \
                 showing you the prompt.",
                world.named(holder),
                world.named(target)
            );
            let basis = (Some(existing), world.revision(holder, target));
            (
                basis,
                "Let this agent answer permission prompts?",
                body,
                "Allow answers",
                false,
            )
        }
    };
    Ok(Question {
        wish,
        basis,
        title,
        body,
        ok,
        offers_answers,
    })
}

/// The change for a confirmed question. `answers`: also the right to answer prompts, where
/// the question offered it.
pub fn confirm(world: &World, key: &Key, read: &Question, answers: bool) -> Result<Change, String> {
    let now = question(world, key, read.wish.clone())?;
    if (now.basis, now.offers_answers) != (read.basis, read.offers_answers) {
        return Err(CHANGED.into());
    }
    let answer_prompts = answers && read.offers_answers;
    let rev = read.basis.1;
    Ok(match &read.wish {
        Wish::Control { request } => control(world, key, true, *request),
        Wish::Link { target, request } if target.0 != key.0 => {
            let request = *request;
            Change::Across(
                ends(key, target),
                LinkChange::Add {
                    answer_prompts,
                    request,
                    rev,
                },
            )
        }
        Wish::Link { target, request } => {
            let target = TerminalRef::local(target.1);
            let change = match *request {
                Some(request) => RightsChange::Grant {
                    request,
                    target: Some(target),
                    answer_prompts,
                },
                None => RightsChange::LinkAdd {
                    target,
                    answer_prompts,
                },
            };
            Change::Here(key.clone(), change)
        }
        Wish::Answers { holder, target } if target.0 != holder.0 => {
            let change = LinkChange::SetAnswer {
                answer_prompts: true,
                rev,
            };
            Change::Across(ends(holder, target), change)
        }
        Wish::Answers { holder, target } => {
            let target = TerminalRef::local(target.1);
            let change = RightsChange::LinkSetAnswer {
                target,
                answer_prompts: true,
            };
            Change::Here(holder.clone(), change)
        }
    })
}

/// What a person should know about a change that went through. The Host of the target has it.
pub fn note(change: &Change, done: &LinkDone) -> Option<&'static str> {
    let request = matches!(
        change,
        Change::Across(
            _,
            LinkChange::Add {
                request: Some(_),
                ..
            }
        )
    );
    if let (Change::Control { on, .. }, true) = (change, done.pending) {
        return Some(match on {
            true => "Not every Host has this Control yet. Ottiri keeps trying.",
            false => {
                "Not every Host was reached. The agent keeps Control there until it is; Ottiri \
                 keeps trying."
            }
        });
    }
    if done.pending {
        Some("The other Host was not reached. The Link works until it is; Ottiri keeps trying.")
    } else if done.holder_error.is_none() {
        None
    } else if request {
        Some("The Link is given, but the request could not be marked as answered.")
    } else {
        Some("The change is in effect, but the agent's own Host could not note it yet.")
    }
}

/// Why a change failed. `None`: what should be removed was already gone.
pub fn failure(change: &Change, error: &RightsError) -> Option<String> {
    let answers = |change: &RightsChange| {
        matches!(
            change,
            RightsChange::Grant { .. } | RightsChange::Decline { .. }
        )
    };
    let removes = |change: &RightsChange| matches!(change, RightsChange::LinkRemove { .. });
    let reason = match (error.code.as_str(), change) {
        ("not_found", Change::Here(_, change)) if removes(change) => return None,
        ("not_found", Change::Here(_, change)) if answers(change) => ANSWERED,
        (
            "not_found",
            Change::Control {
                request: Some(_), ..
            },
        ) => ANSWERED,
        ("already_held", _) => "The agent already has this.",
        ("limit_reached", _) => "This session cannot hold more Links. Remove one first.",
        ("not_agent", _) => "Only sessions that run an agent have agent access.",
        ("unknown_terminal", _) => GONE,
        ("exited", _) => "The agent has ended.",
        ("person_only", _) => {
            "The Host does not accept this from a window that was started inside one of its \
             sessions. Start Ottiri outside of it."
        }
        ("update-needed" | "host_needs_update", _) => "Update the Host first.",
        ("offline" | "host_offline", _) => "Not changed: a Host is offline.",
        ("timeout" | "indeterminate", _) => {
            "It is not known whether the change arrived. Look here again before you repeat it."
        }
        ("conflict", _) => CHANGED,
        ("half-linked", _) => {
            "The change may be in effect on the other Host. Look at the Link there before you \
             repeat it."
        }
        ("unknown_host" | "unknown-host", _) => "A Host is not in your Ring.",
        _ => return Some(format!("Not changed: {}", text(&error.message))),
    };
    Some(reason.into())
}

#[cfg(test)]
#[path = "access_properties.rs"]
mod properties;

#[cfg(test)]
mod tests {
    use super::*;
    use ottiri_hostlink::{HostStatus, StatusKind};
    use serde_json::{Value, json};

    const HERE: &str = LOCAL_HOST_ID;
    const THERE: &str = "r_there";

    fn id(host: &str, n: u128) -> Key {
        (host.into(), Uuid::from_u128(n))
    }

    /// Two public keys from RFC 8032, as the Ring writes them.
    fn ring_key(host: &str) -> &'static str {
        match host {
            HERE => "11qYAYKxCrfVS_7TyWQHOg7hcvPapiMlrwIaaPcHURo",
            _ => "PUAXw-hDiVqStwqnTRt-vJyYLM8uxJaMwM1V8Sr0Zgw",
        }
    }

    fn known() -> Vec<AvailableHost> {
        let row = |id: &str, name: &str| AvailableHost {
            id: id.into(),
            aliases: vec![id.into()],
            name: name.into(),
            color: None,
            daemon_key: serde_json::from_value(ring_key(id).into()).unwrap(),
            routes: Vec::new(),
            active_route: ottiri_hostlink::ring::hosts::RouteKind::Relay,
            reachability: ottiri_hostlink::ring::hosts::Reachability::Online,
        };
        vec![row(HERE, "This computer"), row(THERE, "Tulip")]
    }

    fn host(host: &str, sessions: &[(u128, Value)]) -> HostSnapshot {
        let mut status = HostStatus::initial(host, "1", 0);
        status.status = StatusKind::Connected;
        let all = [
            cap::AGENT_CONTROL,
            cap::AGENT_PEER,
            cap::TERM_RIGHTS_READ,
            cap::TERM_CONTROL_DEBT,
        ];
        status.daemon_capabilities = all.map(str::to_owned).into();
        let sessions = sessions.iter().map(|(n, rights)| {
            serde_json::from_value(json!({
                "terminal": Uuid::from_u128(*n), "createdAtMs": 1, "pid": 1, "exitCode": null,
                "meta": {"customTitle": format!("session {n}")}, "rights": rights,
                "spec": {"agent": "claude", "cwd": "/work", "shellMode": "claude"},
            }))
            .unwrap()
        });
        HostSnapshot {
            status,
            terminals: Some(sessions.collect()),
        }
    }

    fn with<T>(hosts: &[HostSnapshot], run: impl FnOnce(&World) -> T) -> T {
        run(&World {
            hosts,
            known: &known(),
            titles: &HashMap::new(),
            work: &Default::default(),
            apart: &HashSet::new(),
        })
    }

    fn link(end: &str, host: Option<&str>, n: u128, answers: bool, rev: u64) -> Value {
        let mut at = json!({"terminal": Uuid::from_u128(n)});
        if let Some(host) = host {
            at["host"] = ring_key(host).into();
        }
        json!({end: at, "answerPrompts": answers, "by": {"kind": "desktop"}, "rev": rev})
    }

    /// The agents of a Project whose switch is on are listed, here and on other Hosts, and nobody
    /// else. Nothing there can be pressed: the switch is the Project's.
    #[test]
    fn what_comes_from_the_project_is_listed() {
        let (mine, theirs) = (json!({}), json!({}));
        let mut hosts = vec![
            host(
                LOCAL_HOST_ID,
                &[(1, mine.clone()), (3, mine.clone()), (4, mine)],
            ),
            host("r_there", &[(2, theirs)]),
        ];
        let meta = |hosts: &mut Vec<HostSnapshot>, at: usize, n: usize, key: &str, id: &str| {
            let info = &mut hosts[at].terminals.as_mut().unwrap()[n];
            info.meta.insert(key.into(), id.into());
        };
        for (at, n, id) in [(0, 0, "one"), (0, 1, "one"), (0, 2, "two"), (1, 0, "one")] {
            meta(&mut hosts, at, n, "project", id);
        }
        meta(&mut hosts, 0, 1, "role", "reviewer");
        for host in &mut hosts {
            let can = &mut host.status.daemon_capabilities;
            can.extend([cap::PROJECTS, cap::ROLES].map(str::to_owned));
        }
        let knows = hosts.iter().map(|it| it.status.host.clone()).collect();
        let mut list = ottiri_protocol::projects::Projects::default();
        list.create("one", "River", 1).unwrap();
        list.create("two", "Lake", 1).unwrap();
        let listed = |hosts: &[HostSnapshot], list: &ottiri_protocol::projects::Projects| {
            let both = (list.clone(), Default::default());
            let work = crate::projects::World::new(both, hosts, &knows);
            let world = World {
                hosts,
                known: &known(),
                titles: &HashMap::new(),
                work: &work,
                apart: &HashSet::new(),
            };
            let rows = team(&world, &(LOCAL_HOST_ID.into(), Uuid::from_u128(1)));
            assert!(
                rows.iter()
                    .all(|row| (row.first, row.second) == ("", "") && row.check.is_empty())
            );
            rows
        };
        assert_eq!(listed(&hosts, &list), []);
        list.set_talk("one", true, 2).unwrap();
        let rows = listed(&hosts, &list);
        assert!(rows[0].detail.contains("River"));
        let titles: Vec<_> = rows[1..].iter().map(|it| it.title.as_str()).collect();
        assert_eq!(titles, ["session 3", "session 2"]);
        assert!(rows[1].detail.starts_with("Reviewer · "));
        assert!(rows.iter().all(|row| row.warning.is_empty()), "{rows:?}");
        // An older Host takes no part.
        hosts[1]
            .status
            .daemon_capabilities
            .retain(|it| it != cap::ROLES);
        assert!(!listed(&hosts, &list)[2].warning.is_empty());
    }

    fn wish(press: Result<Press, String>) -> Wish {
        match press {
            Ok(Press::Confirm(wish)) => wish,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_request_is_given_only_as_it_was_read() {
        let me = id(HERE, 1);
        let request = Uuid::from_u128(9);
        let asks = |answers: bool| {
            json!({"requests": [{"id": request, "reason": "to\u{202e} help", "right": {
                "kind": "link", "target": {"terminal": Uuid::from_u128(2)}, "answerPrompts": answers}}]})
        };
        let row = format!("request {request}");
        let before = [host(HERE, &[(1, asks(true)), (2, json!({}))])];
        let read = with(&before, |world| {
            let rows = rows(world, &me, None, &CrossView::default());
            assert_eq!(
                rows[1].title,
                "Asks for a Link to “session 2” (Claude in work) on this computer"
            );
            assert_eq!(rows[1].detail, "Reason: “to help”");
            question(world, &me, wish(press(world, &me, &row, 1))).unwrap()
        });
        assert!(read.offers_answers);
        for answers in [false, true] {
            let sent = with(&before, |world| confirm(world, &me, &read, answers));
            let target = Some(TerminalRef::local(Uuid::from_u128(2)));
            let grant = RightsChange::Grant {
                request,
                target,
                answer_prompts: answers,
            };
            assert_eq!(sent, Ok(Change::Here(me.clone(), grant)));
        }
        // Somebody else gave the Link meanwhile, answered the request, or ended the session.
        let mut linked = asks(true);
        linked["links"] = json!([link("target", None, 2, false, 0)]);
        for (rights, why) in [
            (linked, CHANGED),
            (asks(false), CHANGED),
            (json!({}), ANSWERED),
        ] {
            let now = [host(HERE, &[(1, rights), (2, json!({}))])];
            let sent = with(&now, |world| confirm(world, &me, &read, true));
            assert_eq!(sent, Err(why.into()));
        }
        let now = [host(HERE, &[(1, asks(true))])];
        assert_eq!(
            with(&now, |world| confirm(world, &me, &read, true)),
            Err(GONE.into())
        );
    }

    #[test]
    fn answers_are_never_given_when_the_question_did_not_offer_them() {
        let me = id(HERE, 1);
        let hosts = [host(HERE, &[(1, json!({})), (2, json!({}))])];
        with(&hosts, |world| {
            let picked = picked(&candidates(world, &me, false)[0].id).unwrap();
            assert_eq!(picked, id(HERE, 2));
            let wish = Wish::Link {
                target: picked,
                request: None,
            };
            let read = question(world, &me, wish).unwrap();
            let target = TerminalRef::local(Uuid::from_u128(2));
            let add = RightsChange::LinkAdd {
                target,
                answer_prompts: false,
            };
            assert_eq!(
                confirm(world, &me, &read, true),
                Ok(Change::Here(me.clone(), add))
            );
            let itself = Wish::Link {
                target: me.clone(),
                request: None,
            };
            assert!(question(world, &me, itself).is_err());
        });
    }

    #[test]
    fn a_link_to_another_host_follows_that_host() {
        let (me, other) = (id(HERE, 1), id(THERE, 2));
        let mine = json!({"links": [link("target", Some(THERE), 2, false, 0)]});
        let theirs =
            |answers, rev| json!({"inbound": [link("holder", Some(HERE), 1, answers, rev)]});
        let at = |rights: Value| {
            [
                host(HERE, &[(1, mine.clone())]),
                host(THERE, &[(2, rights)]),
            ]
        };
        let row = row_id(
            "to",
            &with(&at(json!({})), |world| world.abroad(&other).unwrap()),
        );
        let read = with(&at(theirs(false, 4)), |world| {
            question(world, &me, wish(press(world, &me, &row, 0))).unwrap()
        });
        let sent = with(&at(theirs(false, 4)), |world| {
            confirm(world, &me, &read, false)
        });
        let change = LinkChange::SetAnswer {
            answer_prompts: true,
            rev: Some(4),
        };
        assert_eq!(sent, Ok(Change::Across(ends(&me, &other), change)));
        // The Link was taken away and given again.
        let sent = with(&at(theirs(false, 6)), |world| {
            confirm(world, &me, &read, false)
        });
        assert_eq!(sent, Err(CHANGED.into()));
        // Seen from the other end, taking rights away needs no question.
        with(&at(theirs(true, 4)), |world| {
            let shown = rows(world, &other, None, &CrossView::default());
            let row = shown.iter().find(|row| row.id.starts_with("from")).unwrap();
            assert!(row.on && row.title == "session 1", "{row:?}");
            let sent = |what| press(world, &other, &row.id, what).unwrap();
            let less = LinkChange::SetAnswer {
                answer_prompts: false,
                rev: Some(4),
            };
            assert_eq!(
                sent(0),
                Press::Send(Change::Across(ends(&me, &other), less))
            );
            let gone = LinkChange::Remove { rev: Some(4) };
            assert_eq!(
                sent(2),
                Press::Send(Change::Across(ends(&me, &other), gone))
            );
        });
        // The deciding Host does not have it.
        with(&at(json!({})), |world| {
            let shown = rows(world, &me, None, &CrossView::default());
            let row = shown.iter().find(|row| row.id.starts_with("to")).unwrap();
            assert_eq!(row.warning, "Its Host does not confirm this Link.");
        });
    }

    #[test]
    fn control_goes_to_every_host_and_is_taken_at_once() {
        let me = id(HERE, 1);
        let hosts = [host(HERE, &[(1, json!({}))]), host(THERE, &[])];
        let read = with(&hosts, |world| {
            question(world, &me, wish(press(world, &me, "control", 0))).unwrap()
        });
        let change = |on| Change::Control {
            of: me.clone(),
            on,
            request: None,
        };
        let sent = with(&hosts, |world| confirm(world, &me, &read, false));
        assert_eq!(sent, Ok(change(true)));
        let hosts = [
            host(HERE, &[(1, json!({"control": true}))]),
            host(THERE, &[]),
        ];
        let sent = with(&hosts, |world| press(world, &me, "control", 0));
        assert_eq!(sent, Ok(Press::Send(change(false))));
        let mut away = hosts;
        away[0].status.status = StatusKind::Offline;
        assert!(with(&away, |world| world.unavailable(&me)).is_some());
    }

    #[test]
    fn only_a_person_can_remove_a_device() {
        let me = id(HERE, 1);
        let request = Uuid::from_u128(9);
        let rights = json!({"requests": [{"id": request, "right": {"kind": "new-thing"}}]});
        with(&[host(HERE, &[(1, rights)])], |world| {
            let row = format!("request {request}");
            assert_eq!(rows(world, &me, None, &CrossView::default())[1].first, "");
            assert!(press(world, &me, &row, 1).is_err());
            let decline = Change::Here(me.clone(), RightsChange::Decline { request });
            assert_eq!(press(world, &me, &row, 2), Ok(Press::Send(decline)));
        });
    }
}
