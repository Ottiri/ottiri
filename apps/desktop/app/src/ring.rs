//! This profile's Ring membership, through the shared connection layer.
//!
//! No Ring code runs before the user asked for a Ring here. Everything that reads the store,
//! waits for the Relay or asks the Host runs on threads of this module, never on the window's.
use crate::{
    hosts::{Wake, refused_admin},
    label,
    updates::day,
};
use ottiri_hostlink::{
    LOCAL_HOST_ID, Manager, RingAdminCall,
    ring::{
        DesktopRing, DesktopRingConfig, MembershipState, PairingEvent, PairingObserver,
        PresenceView, RingObserver, RingView,
        adoption::{AdoptionOutcome, CreateDecision, JoinStatus},
        agent_admin::RingAdmin,
        companion_ipc::CompanionClient,
        hosts::{RouteKind, relay_host_id},
        recognize,
    },
};
use ottiri_pair::ask::{Refusal, Server};
use ottiri_profile::ProfilePaths;
use ottiri_protocol::ring::{
    Role, RosterChain, SignKey,
    access::{AccessCode, AccessOp, Grant, GrantState, Granted, Grants},
    device_code::DeviceCode,
    entitlement::decode_entitlement,
    member_name,
    relay::transport::{LOCAL_RELAY_ENV, is_refused, restrict_to_local_relay},
    url::{HOSTED_RELAY_URL, RelayUrl},
};
use std::{
    collections::HashMap,
    path::Path,
    sync::{
        Arc, Condvar, Mutex, MutexGuard, Weak,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// How often a window looks whether another one asked for a Ring.
const LOOK: Duration = Duration::from_secs(1);
/// How long closing the window waits for the goodbye to the Relay.
const GOODBYE: Duration = Duration::from_secs(2);
const POLL: Duration = Duration::from_millis(100);
const DAY: u64 = 24 * 60 * 60;
/// A pass lasts seven days. A new one is fetched when less than this is left.
const RENEW: u64 = 4 * DAY;
/// How often the access server is asked again: when nothing is wrong, and after a failure.
const ASK_AGAIN: Duration = Duration::from_secs(DAY / 2);
const ASK_SOON: Duration = Duration::from_secs(5 * 60);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Standing {
    #[default]
    Outside,
    Member,
    /// An interrupted Create or Join is being finished.
    Finishing,
    /// Another device removed this computer.
    Removed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Doing {
    Creating,
    /// The words are not valid yet.
    Preparing,
    /// The words are shown.
    Waiting,
    /// Another device approved.
    Completing,
    Approving,
    Removing,
    /// A code for a phone is made, or shown (then `words` holds it).
    Phone,
    /// The access server is asked for something the user wants.
    Asking,
}

/// One line of the owner's list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Given {
    pub id: String,
    pub name: String,
    pub state: String,
    /// Only while nobody used it.
    pub code: String,
    pub active: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub key: String,
    pub name: String,
    /// What it is, when it is no computer that sessions can run on.
    pub kind: &'static str,
    /// The ID of its Host as the Ring names it.
    pub host: Option<String>,
    pub phone: bool,
    pub state: &'static str,
    pub online: bool,
    pub this: bool,
}

/// What the window shows. It never holds a key that gives access, except for `words`.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct View {
    pub standing: Standing,
    pub relay: String,
    pub connection: String,
    pub connected: bool,
    /// The Relay passes on no sessions, because this Ring has no access to it.
    pub limited: bool,
    /// Ottiri's own Relay: a code gives access.
    pub ours: bool,
    /// How long this Ring has access.
    pub access: String,
    /// This Ring hands out access, and these are the grants.
    pub owner: bool,
    pub given: Vec<Given>,
    /// Another window runs the connection. Changes work only there.
    pub follower: bool,
    pub devices: Vec<Device>,
    pub doing: Option<Doing>,
    /// The Device Code or the phone's code, while it can be used, and when it ends (Unix
    /// seconds).
    pub words: String,
    pub expires_at: u64,
    pub message: String,
    pub failed: bool,
}

#[derive(Default)]
struct State {
    view: View,
    /// Cancels the operation in `view.doing`.
    cancel: Arc<AtomicBool>,
    /// The Ring state may have changed.
    look: bool,
    /// When to ask for the pass next, whether that is running, and for which state it was.
    ask_at: Option<Instant>,
    asking: bool,
    asked_for: Option<(String, u64, bool)>,
    stopping: bool,
}

struct Shared {
    paths: Option<ProfilePaths>,
    wake: Wake,
    state: Mutex<State>,
    changed: Condvar,
    ring: Mutex<Option<Arc<DesktopRing>>>,
    /// Does what agents of this computer ask about the Ring.
    admin: Mutex<Option<Arc<RingAdmin>>>,
    hosts: Arc<Manager>,
    /// For each saved Host: the connection it was last asked on whether it is in the Ring, and
    /// the Ring Hosts it could have been then.
    asked: Mutex<HashMap<String, (u64, Vec<String>)>>,
}

pub struct Ring(Arc<Shared>);

struct Observer(Weak<Shared>);

impl RingObserver for Observer {
    fn changed(&self, _: &RingView) {
        if let Some(shared) = self.0.upgrade() {
            shared.look();
        }
    }
}

struct Pairing(mpsc::Sender<PairingEvent>);

impl PairingObserver for Pairing {
    fn pairing(&self, event: &PairingEvent) {
        let _ = self.0.send(event.clone());
    }
}

pub fn now() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.unwrap_or_default().as_secs()
}

/// What the user can do about an error of the Ring code, which starts with a code.
fn explain(error: &str) -> String {
    let code = error.split(':').next().unwrap_or_default();
    let text = match code {
        "offline" | "remove_offline" => {
            "Cannot reach the Relay. Check the connection, then try again."
        }
        "rate_limited" => "Too many attempts. Wait a minute, then try again.",
        "not_found" | "expired" => {
            "These words are wrong or have expired. Get new words from the other computer."
        }
        "already_used" => {
            "Another device already used these words. Check the devices below before you get new ones."
        }
        "closed" | "cancelled" => {
            "The other computer stopped showing its words. Get new ones there."
        }
        "used" => "Another phone already used this code. Check the devices, then show a new code.",
        "role" => "This code can only add a phone.",
        "full" => "Your Ring has the maximum number of devices. Remove one first.",
        "busy" => "Another change to the Ring is still running. Try again in a moment.",
        "finishing" => "An earlier change is still being finished. Try again in a moment.",
        "other_window" => "Another Ottiri window manages the Ring. Do this there.",
        "already_member" => "This computer is already in a Ring.",
        "not_approver" => "This computer cannot add devices to the Ring.",
        "remove_conflict" => {
            "The Ring changed at the same time. Check the devices, then try again."
        }
        "remove_uncertain" | "uncertain" => {
            "The Relay did not confirm this change. Check the devices before you try again."
        }
        _ if error.ends_with("timed out") => return explain("offline"),
        _ if error == "another adoption operation is active" => return explain("busy"),
        _ if error.starts_with("another process owns") => return explain("other_window"),
        _ => return label(error),
    };
    text.into()
}

/// What the user can do about a refusal of the access server.
fn refused(refusal: Refusal) -> String {
    let text = match refusal.code.as_str() {
        "offline" | "storage_busy" | "internal" | "not_configured" => {
            "The access server does not answer. Try again in a moment."
        }
        "code_unknown" => {
            "This code does not exist or was withdrawn. Check it, or ask for a new one."
        }
        "code_used" => "Another Ring already used this code. Ask for a new one.",
        "already_lifetime" => "Your Ring already has access for life. The code is still unused.",
        "no_access" => "This Ring has no valid subscription.",
        "not_owner" => "This Ring can no longer hand out access.",
        "grant_unknown" | "grant_conflict" => {
            "This changed at the same time. Look at the list again."
        }
        "rate_limited" => "Too many attempts. Wait a minute, then try again.",
        "owner_changed" => {
            "Another Ring entered the owner code a moment ago. Enter it again to move it here."
        }
        "too_many_grants" => "The list is full. Remove old lines first.",
        "request_expired" => "The clock of this computer is wrong. Set it, then try again.",
        "roster_conflict" => {
            "The access server knows another state of this Ring. Create a new Ring and enter your code there."
        }
        "roster_stale" | "not_a_member" => {
            "The Ring changed at the same time. Try again in a moment."
        }
        _ => return format!("The access server refused: {}", label(&refusal.text)),
    };
    text.into()
}

/// How long a grant lasts, in words.
fn length(seconds: Option<u64>) -> String {
    match seconds.map(|seconds| seconds.div_ceil(DAY)) {
        None => "for life".into(),
        Some(1) => "for 1 day".into(),
        Some(365) => "for a year".into(),
        Some(days) => format!("for {days} days"),
    }
}

fn given(grant: Grant) -> Given {
    let until =
        |end: Option<u64>| end.map_or("For life".into(), |end| format!("Until {}", day(end)));
    Given {
        name: label(&grant.label),
        state: match grant.state {
            GrantState::Unused => format!("Not used yet, {}", length(grant.length)),
            GrantState::Active => until(grant.ends_at),
            GrantState::Ended => "Ended".into(),
            GrantState::Revoked => "Access taken back".into(),
        },
        active: grant.state == GrantState::Active,
        code: match grant.state {
            GrantState::Unused => {
                let code = grant.code.as_deref().and_then(AccessCode::parse);
                code.map_or(String::new(), |code| code.shown())
            }
            _ => String::new(),
        },
        id: grant.id,
    }
}

/// The address to offer: the hosted Relay, unless only a local one may be used.
pub fn suggested_relay() -> &'static str {
    let hosted = RelayUrl::parse(HOSTED_RELAY_URL).is_ok_and(|url| !is_refused(&url));
    if hosted { HOSTED_RELAY_URL } else { "" }
}

fn grant_id() -> String {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(uuid::Uuid::new_v4())
}

fn parse_relay(url: &str) -> Result<String, String> {
    let url = url.trim();
    let parsed = RelayUrl::parse(url).map_err(|error| format!("Relay address: {error}"))?;
    if is_refused(&parsed) {
        return Err("This window uses only a Relay on this computer".into());
    }
    Ok(url.into())
}

/// The stored registration names the Host this Desktop belongs to. It must be this profile's.
fn check_registration(paths: &ProfilePaths) -> Result<(), String> {
    let file = paths.desktop_ring().join("ring.json");
    let text = match std::fs::read(&file) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("Ring state not readable: {error}")),
    };
    // The store moves a damaged file aside and reports it.
    let Ok(stored) = serde_json::from_slice::<serde_json::Value>(&text) else {
        return Ok(());
    };
    let companion = &stored["companion"];
    let store = paths.host_ring();
    let inside = |field: &str, expected: &Path| {
        companion[field]
            .as_str()
            .is_some_and(|path| Path::new(path) == expected)
    };
    if companion.is_null()
        || inside("daemonStore", &store) && inside("endpoint", &store.join("companion.sock"))
    {
        return Ok(());
    }
    Err("This Ring state belongs to another profile. It was not opened.".into())
}

fn presence(presence: &PresenceView) -> &'static str {
    match presence.kind {
        "online" => "Online",
        "closed" | "unreachable" => "Offline",
        "never" => "Not connected yet",
        _ => "",
    }
}

fn devices(view: &RingView) -> Vec<Device> {
    let device = |member: &ottiri_hostlink::ring::MemberView| Device {
        key: member.sign_key.to_string(),
        name: label(&member.name),
        host: member
            .daemon_key
            .as_ref()
            .or((member.role == Role::Daemon).then_some(&member.sign_key))
            .map(relay_host_id),
        phone: member.role == Role::Mobile,
        kind: match member.role {
            Role::Desktop => "Computer",
            Role::Daemon => "Host without a window",
            Role::Mobile => "Phone",
        },
        state: presence(&member.presence),
        online: member.presence.kind == "online",
        this: member.this_app || member.this_computer,
    };
    let mut devices: Vec<_> = view.members.iter().map(device).collect();
    devices.sort_by_key(|device| !device.this);
    devices
}

/// Whether a pass to `new` is worth storing over the one to `old`.
fn worth(old: u64, new: u64, now: u64) -> bool {
    old + DAY < new || old < new && old < now + DAY
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn look(&self) {
        self.state().look = true;
        self.changed.notify_all();
    }

    fn update(&self, change: impl FnOnce(&mut View)) {
        let changed = {
            let mut state = self.state();
            let before = state.view.clone();
            change(&mut state.view);
            before != state.view
        };
        if changed {
            (self.wake)();
        }
    }

    fn paths(&self) -> Result<&ProfilePaths, String> {
        self.paths.as_ref().ok_or("Profile not readable".into())
    }

    /// Whether a window of this profile asked for a Ring before.
    fn wanted(&self) -> bool {
        self.paths.as_ref().is_some_and(|paths| {
            paths.desktop_ring().join("ring.json").exists()
                && ottiri_profile::enrollment_permitted(paths).unwrap_or(false)
        })
    }

    fn open(self: &Arc<Self>) -> Result<Arc<DesktopRing>, String> {
        let paths = self.paths()?;
        let mut ring = self.ring.lock().unwrap_or_else(|e| e.into_inner());
        if self.state().stopping {
            return Err("This window is closing".into());
        }
        if let Some(ring) = &*ring {
            return Ok(ring.clone());
        }
        check_registration(paths)?;
        let name = member_name(&ottiri_profile::machine_name(), "Ottiri");
        let mut config = DesktopRingConfig::new(paths.desktop_ring(), name);
        // Every operation names its Relay. None is contacted by default.
        config.default_relay_url = ottiri_profile::LOOPBACK_RELAY_URL.into();
        config.hosted_relay_url = HOSTED_RELAY_URL.into();
        let opened = DesktopRing::open(config, Arc::new(Observer(Arc::downgrade(self))));
        opened.start_reconciler();
        // A device that a saved Host stands for is removed there first.
        let hosts = Arc::downgrade(&self.hosts);
        opened.set_configured_hosts(Arc::new(move |id| {
            let host = hosts.upgrade().and_then(|hosts| hosts.host(id));
            host.is_some_and(|host| host.saved_config().is_some())
        }));
        if let Err(error) = opened.attach_manager(&self.hosts) {
            opened.quit();
            return Err(format!("Ring Hosts not available: {error}"));
        }
        let changed = Arc::downgrade(self);
        let admin = RingAdmin::new(
            opened.clone(),
            Arc::downgrade(&self.hosts),
            env!("CARGO_PKG_VERSION").into(),
            Box::new(move || {
                if let Some(shared) = changed.upgrade() {
                    shared.look();
                }
            }),
        );
        *self.admin.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(admin));
        *ring = Some(opened.clone());
        Ok(opened)
    }

    /// Bring the view up to date with the Ring.
    fn observe(&self, ring: &DesktopRing) {
        let standing = ring.membership_state();
        let now = ring.view();
        self.update(|view| {
            let before = view.standing;
            view.standing = match standing {
                Ok(MembershipState::Member) => Standing::Member,
                Ok(MembershipState::Finishing) => Standing::Finishing,
                Ok(MembershipState::Removed) => Standing::Removed,
                Ok(MembershipState::None) | Err(_) => Standing::Outside,
            };
            if before != view.standing && view.doing.is_none() {
                // It described the state before.
                view.message.clear();
            }
            view.follower = now.connection == "other-window";
            view.connected = now.connection == "connected";
            view.limited = now.limited && view.connected;
            view.connection = match now.connection {
                _ if now.quota_reset_at.is_some() => "Daily limit of the Relay reached",
                "connected" => "Connected",
                "connecting" => "Connecting…",
                "waiting" => "Relay not reachable. Trying again.",
                "stopped" => "Not connected",
                "other-window" => "Another Ottiri window manages the Ring",
                _ => "",
            }
            .into();
            view.devices = devices(&now);
            let relay = now.relay_url.unwrap_or_default();
            if relay != view.relay || view.standing != Standing::Member {
                (view.owner, view.access) = (false, String::new());
                view.given.clear();
            }
            view.ours = matches!(Server::of(&relay), Ok(Some(_)));
            view.relay = relay;
            if let Err(error) = &standing {
                view.message = label(error);
                view.failed = true;
            } else if let Some(problem) = &now.problem_detail {
                view.message = label(problem);
                view.failed = true;
            }
        });
    }

    /// A Host that is saved here and also in the Ring must show once. Ask the saved ones who
    /// they are, on every new connection: their address can lead to another computer by then.
    fn recognize(&self, ring: &Arc<DesktopRing>) {
        let rows = self.hosts.available_hosts();
        let mut others: Vec<_> = rows
            .iter()
            .filter(|row| row.active_route == RouteKind::Relay)
            .map(|row| row.id.clone())
            .collect();
        others.sort();
        // Not the rows: a Host can stand behind the row of another window.
        for known in self.hosts.snapshot() {
            let id = known.status.host;
            let Some(host) = self.hosts.host(&id).filter(|_| id != LOCAL_HOST_ID) else {
                continue;
            };
            if host.saved_config().is_none() {
                continue;
            }
            let status = host.status();
            let member = |c: &String| c == ottiri_protocol::cap::RING;
            if !status.usable() || !status.daemon_capabilities.iter().any(member) {
                continue;
            }
            let question = (status.link_generation, others.clone());
            let mut asked = self.asked.lock().unwrap_or_else(|e| e.into_inner());
            if asked.get(&id) == Some(&question) {
                continue;
            }
            asked.insert(id, question);
            drop(asked);
            let ring = ring.clone();
            // Without an answer it shows twice until the next connection.
            std::thread::spawn(move || drop(recognize(&ring, &host)));
        }
    }

    /// Ask the access server something as this Ring.
    fn ask<T: serde::de::DeserializeOwned>(
        &self,
        ring: &DesktopRing,
        op: &AccessOp,
    ) -> Result<T, Refusal> {
        let failed = |text: String| Refusal {
            code: "local".into(),
            text,
        };
        let relay = ring.view().relay_url.unwrap_or_default();
        let server = Server::of(&relay)
            .map_err(failed)?
            .ok_or_else(|| failed("this Relay belongs to somebody else".into()))?;
        server.ask(&ring.sign_access(op).map_err(failed)?)
    }

    /// Bring a pass to the Relay and show what it means.
    fn granted(&self, ring: &DesktopRing, granted: Granted) -> Result<(), String> {
        // Every put is stored there, so not for a few hours more, unless they are the last.
        let known = ring
            .relay_pass()
            .and_then(|pass| decode_entitlement(&pass).ok());
        if known.is_none_or(|known| worth(known.expires_at, granted.pass.expires_at, now())) {
            ring.put_relay_pass(&granted.pass.token)?;
        }
        self.update(|view| {
            view.owner = granted.access.owner;
            view.access = match granted.access.ends_at {
                None => "Access for life".into(),
                Some(end) => format!("Access until {}", day(end)),
            };
        });
        Ok(())
    }

    /// Keep the pass on the Relay fresh. A phone does the same for a Ring whose computers are
    /// off.
    fn keep_pass(self: &Arc<Self>, ring: &Arc<DesktopRing>) {
        let version = ring.view().version.unwrap_or_default();
        {
            let mut state = self.state();
            let view = &state.view;
            if !view.connected || !view.ours || view.follower || view.standing != Standing::Member {
                return;
            }
            let left = ring
                .relay_pass()
                .and_then(|pass| decode_entitlement(&pass).ok());
            let fresh = left.is_some_and(|pass| pass.expires_at > now() + RENEW);
            let now_for = (view.relay.clone(), version, view.limited);
            // Another computer may have entered a code: then the limit is gone. And the server
            // learns from the next request that a device was removed.
            let changed = state.asked_for.as_ref() != Some(&now_for);
            let due = state.ask_at.is_none_or(|at| at <= Instant::now());
            if state.asking || state.stopping || !changed && !due {
                return;
            }
            state.asking = true;
            state.asked_for = Some(now_for);
            state.ask_at = Some(Instant::now() + if fresh { ASK_AGAIN } else { ASK_SOON });
        }
        let (shared, ring) = (self.clone(), ring.clone());
        std::thread::spawn(move || {
            match shared.ask::<Granted>(&ring, &AccessOp::Pass) {
                Ok(answer) => {
                    if shared.granted(&ring, answer).is_ok() {
                        shared.state().ask_at = Some(Instant::now() + ASK_AGAIN);
                    }
                }
                Err(refusal) if refusal.code == "no_access" => {
                    // The pass it still has works to its end.
                    let left = ring
                        .relay_pass()
                        .and_then(|pass| decode_entitlement(&pass).ok())
                        .filter(|pass| pass.expires_at > now());
                    shared.update(|view| {
                        view.owner = false;
                        view.access = left.map_or_else(String::new, |pass| {
                            format!("Access ended, works until {}", day(pass.expires_at))
                        });
                        view.given.clear();
                    });
                }
                // What was known stays. Asked again soon, also with a fresh pass: a removed
                // computer keeps its rights at the server until a request shows the new Ring.
                Err(_) => shared.state().ask_at = Some(Instant::now() + ASK_SOON),
            }
            shared.state().asking = false;
        });
    }

    fn redeem(&self, code: &str) -> Result<String, String> {
        let code = AccessCode::parse(code)
            .ok_or("This is not an access code. It looks like OTT-1234-ABCD-5678-EFGH.")?;
        let ring = self.open_ring()?;
        let op = AccessOp::Redeem {
            code: code.canonical(),
        };
        let answer = self.ask::<Granted>(&ring, &op).map_err(refused)?;
        self.granted(&ring, answer)?;
        Ok("Your Ring has access.".into())
    }

    /// An operation of the owner. All of them answer with the whole list.
    fn manage(&self, op: &AccessOp) -> Result<(), String> {
        let ring = self.open_ring()?;
        let answer = self.ask::<Grants>(&ring, op).map_err(refused)?;
        let given: Vec<_> = answer.grants.into_iter().map(given).collect();
        self.update(|view| view.given = given);
        Ok(())
    }

    fn open_ring(&self) -> Result<Arc<DesktopRing>, String> {
        let ring = self.ring.lock().unwrap_or_else(|e| e.into_inner());
        ring.clone().ok_or("offline".into())
    }

    fn watch(self: Arc<Self>) {
        let mut refused = false;
        loop {
            {
                let state = self.state();
                let wait = |state: &mut State| !state.look && !state.stopping;
                let mut state = self
                    .changed
                    .wait_timeout_while(state, LOOK, wait)
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
                if state.stopping {
                    return;
                }
                let look = std::mem::take(&mut state.look);
                drop(state);
                let open = self.ring.lock().unwrap_or_else(|e| e.into_inner()).clone();
                match open {
                    Some(ring) => {
                        if look {
                            self.observe(&ring);
                        }
                        self.recognize(&ring);
                        self.keep_pass(&ring);
                    }
                    None if !refused && self.wanted() => match self.open() {
                        Ok(ring) => self.observe(&ring),
                        Err(error) => {
                            refused = true;
                            self.update(|view| (view.message, view.failed) = (error, true));
                        }
                    },
                    _ => {}
                }
            }
        }
    }

    /// The permission, the Ring and this profile's Host, for an operation that enrolls. The
    /// lock keeps the Host's build from changing until the operation ends.
    fn enroll<T>(
        self: &Arc<Self>,
        relay: &str,
        run: impl FnOnce(&Arc<DesktopRing>, &CompanionClient, &str) -> Result<T, String>,
    ) -> Result<T, String> {
        let relay = parse_relay(relay)?;
        let paths = self.paths()?;
        let _lock = ottiri_profile::lock_ring(paths).map_err(|error| error.to_string())?;
        ottiri_profile::permit_enrollment(paths, &relay).map_err(|error| error.to_string())?;
        let ring = self.open()?;
        let client = CompanionClient::for_store(&paths.host_ring())?;
        run(&ring, &client, &relay)
    }

    fn create(self: &Arc<Self>, relay: &str) -> Result<String, String> {
        let made = self.enroll(relay, |ring, client, relay| {
            ring.create_computer_on(client, relay, |proposal, lease| {
                // The click on Create is the consent.
                let confirmed = lease.confirm(&proposal.proposal_hash)?;
                Ok(CreateDecision::Confirm(confirmed))
            })
        })?;
        match made {
            AdoptionOutcome::Installed { .. } => Ok("Your Ring is ready.".into()),
            AdoptionOutcome::Declined { .. } => Err("The Ring was not created".into()),
        }
    }

    fn join(self: &Arc<Self>, relay: &str, cancel: &Arc<AtomicBool>) -> Result<String, String> {
        self.enroll(relay, |ring, client, relay| {
            let offer = ring.begin_join_cancellable(client, cancel.clone(), Some(relay))?;
            self.update(|view| {
                view.doing = Some(Doing::Waiting);
                view.words = offer.code.format().replace('-', " ");
                view.expires_at = offer.expires_at;
            });
            loop {
                match offer.join_status() {
                    JoinStatus::Waiting => {}
                    JoinStatus::Completing => self.update(|view| {
                        view.doing = Some(Doing::Completing);
                        view.words.clear();
                    }),
                    JoinStatus::Installed { .. } => {
                        return Ok("This computer is now in your Ring.".into());
                    }
                    JoinStatus::Finishing { .. } => return Ok(String::new()),
                    JoinStatus::Failed { .. } if now() >= offer.expires_at => {
                        return Err("These words have expired. Get new ones.".into());
                    }
                    JoinStatus::Failed { error } => return Err(error),
                }
                if cancel.load(Ordering::Acquire) {
                    offer.cancel_join();
                }
                std::thread::sleep(POLL);
            }
        })
    }

    fn approve(self: &Arc<Self>, words: &str) -> Result<String, String> {
        let code = DeviceCode::parse(words)
            .map_err(|_| "Enter the eight words exactly as the other computer shows them")?;
        let ring = self.open()?;
        let before = ring.chain();
        let after = ring.approve_device_code(&code)?.chain;
        Ok(format!(
            "Added {} to your Ring.",
            added(before.as_ref(), &after)
        ))
    }

    fn pair_phone(self: &Arc<Self>, cancel: &AtomicBool) -> Result<String, String> {
        let ring = self.open()?;
        let (events, told) = mpsc::channel();
        let offer = ring.pair_phone(Arc::new(Pairing(events)))?;
        self.update(|view| {
            view.words = offer.payload;
            view.expires_at = offer.expires_at;
        });
        let mut withdrawn = false;
        loop {
            match told.recv_timeout(POLL) {
                Ok(PairingEvent::Paired { name, .. }) => {
                    return Ok(format!("{} is in your Ring.", label(&name)));
                }
                Ok(PairingEvent::Expired) => {
                    return Err("This code has expired. Show a new one.".into());
                }
                // Its codes also describe words of a computer. A phone has none.
                Ok(PairingEvent::Failed { code }) => {
                    return Err(match code.as_str() {
                        "used" | "role" | "full" | "busy" => code,
                        _ => "The phone was not added. Check the devices, then show a new code."
                            .into(),
                    });
                }
                Ok(PairingEvent::Waiting) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Err("uncertain".into()),
            }
            if cancel.load(Ordering::Acquire) && !withdrawn {
                withdrawn = true;
                ring.cancel_pairing();
            }
        }
    }

    fn remove(self: &Arc<Self>, key: &str) -> Result<String, String> {
        let key = SignKey::parse(key).map_err(|error| error.to_string())?;
        let ring = self.open()?;
        let view = ring.view();
        let member = view.members.iter().find(|member| member.sign_key == key);
        let member = member.ok_or("This device is no longer in the Ring")?;
        ring.remove_member(&key)?;
        Ok(if member.this_app || member.this_computer {
            "This computer has left the Ring. Its sessions keep running.".into()
        } else {
            format!("Removed {} from your Ring.", label(&member.name))
        })
    }
}

/// The names of the devices that are new in `after`. A Computer has one for each half.
fn added(before: Option<&RosterChain>, after: &RosterChain) -> String {
    let known = before.map(|chain| chain.head().roster());
    let mut names: Vec<_> = after
        .head()
        .roster()
        .members
        .iter()
        .filter(|member| known.is_none_or(|known| known.member(&member.sign_key).is_none()))
        .map(|member| label(&member.name))
        .collect();
    names.dedup();
    names.join(", ")
}

impl Ring {
    /// Ring Hosts are added to `hosts`.
    pub fn open(root: &Path, wake: Wake, hosts: &Arc<Manager>) -> Self {
        if let Some(value) = std::env::var_os(LOCAL_RELAY_ENV)
            && let Err(error) = restrict_to_local_relay(&value)
        {
            eprintln!("ottiri: {error}");
        }
        let shared = Arc::new(Shared {
            paths: ottiri_profile::inspect(root).ok(),
            wake,
            state: Mutex::default(),
            changed: Condvar::new(),
            ring: Mutex::default(),
            admin: Mutex::default(),
            hosts: hosts.clone(),
            asked: Mutex::default(),
        });
        let watcher = shared.clone();
        std::thread::spawn(move || watcher.watch());
        Self(shared)
    }

    pub fn view(&self) -> View {
        self.0.state().view.clone()
    }

    /// Answer an agent's request about the Ring, on a thread of its own.
    pub fn admin(&self) -> impl Fn(RingAdminCall) + Send + Sync + use<> {
        let shared = Arc::downgrade(&self.0);
        move |call| {
            let admin = shared.upgrade().and_then(|shared| {
                let admin = shared.admin.lock().unwrap_or_else(|e| e.into_inner());
                admin.clone()
            });
            std::thread::spawn(move || match admin {
                Some(admin) => admin.handle(call),
                None => call.answer(refused_admin()),
            });
        }
    }

    /// Run one operation. Ignored while another one runs.
    fn run(
        &self,
        doing: Doing,
        run: impl FnOnce(&Arc<Shared>, &Arc<AtomicBool>) -> Result<String, String> + Send + 'static,
    ) {
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let mut state = self.0.state();
            if state.view.doing.is_some() || state.stopping {
                return;
            }
            state.cancel = cancel.clone();
            state.view.doing = Some(doing);
            state.view.message.clear();
        }
        (self.0.wake)();
        let shared = self.0.clone();
        std::thread::spawn(move || {
            let result = run(&shared, &cancel);
            // The new state before the result, so that both appear together.
            let ring = shared
                .ring
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(ring) = ring {
                shared.observe(&ring);
            }
            shared.update(|view| {
                view.doing = None;
                view.words.clear();
                view.failed = result.is_err();
                view.message = match result {
                    Ok(message) => message,
                    // The person who cancelled knows.
                    Err(_) if cancel.load(Ordering::Acquire) => String::new(),
                    Err(error) => explain(&error),
                };
            });
        });
    }

    pub fn create(&self, relay: &str) {
        let relay = relay.to_owned();
        self.run(Doing::Creating, move |ring, _| ring.create(&relay));
    }

    pub fn join(&self, relay: &str) {
        let relay = relay.to_owned();
        self.run(Doing::Preparing, move |ring, cancel| {
            ring.join(&relay, cancel)
        });
    }

    pub fn approve(&self, words: &str) {
        let words = words.to_owned();
        self.run(Doing::Approving, move |ring, _| ring.approve(&words));
    }

    /// Show a code for one phone, until it is used, withdrawn or expired.
    pub fn pair_phone(&self) {
        self.run(Doing::Phone, |ring, cancel| ring.pair_phone(cancel));
    }

    /// Use an access code for this Ring.
    pub fn redeem(&self, code: &str) {
        let code = code.to_owned();
        self.run(Doing::Asking, move |ring, _| ring.redeem(&code));
    }

    /// Read the owner's list again.
    pub fn look_given(&self) {
        self.run(Doing::Asking, |ring, _| {
            ring.manage(&AccessOp::List).map(|()| String::new())
        });
    }

    /// Make a code that gives a Ring access for `days`, or for life.
    pub fn give(&self, name: &str, days: Option<u32>) {
        let name: String = label(name.trim()).chars().take(60).collect();
        self.run(Doing::Asking, move |ring, _| {
            if name.is_empty() {
                return Err("Enter a name, so that you know later who has this.".into());
            }
            let random = |error| format!("No random numbers: {error}");
            let id = grant_id();
            let made = ring.manage(&AccessOp::Create {
                id: id.clone(),
                label: name.clone(),
                length: days.map(|days| u64::from(days) * DAY),
                code: AccessCode::random().map_err(random)?.canonical(),
            });
            // Only the answer may be lost. Then the list has it, and a second try would make two.
            if made.is_err() {
                let listed = ring.manage(&AccessOp::List).is_ok();
                if !listed || !ring.state().view.given.iter().any(|line| line.id == id) {
                    return made.map(|()| String::new());
                }
            }
            Ok(format!(
                "The code for {name} is ready. Copy it and send it."
            ))
        });
    }

    /// Let an active grant end `days` from now, or never.
    pub fn prolong(&self, id: &str, days: Option<u32>) {
        let op = AccessOp::Set {
            id: id.into(),
            ends_at: days.map(|days| now() + u64::from(days) * DAY),
        };
        self.run(Doing::Asking, move |ring, _| {
            ring.manage(&op).map(|()| "Changed.".into())
        });
    }

    /// Take access back. A Ring that uses it can go on for up to a week.
    pub fn take_back(&self, id: &str) {
        let op = AccessOp::Revoke { id: id.into() };
        self.run(Doing::Asking, move |ring, _| {
            ring.manage(&op).map(|()| "Access taken back.".into())
        });
    }

    /// Remove a line that gives nobody access.
    pub fn forget(&self, id: &str) {
        let op = AccessOp::Delete { id: id.into() };
        self.run(Doing::Asking, move |ring, _| {
            ring.manage(&op).map(|()| String::new())
        });
    }

    /// Remove a device. For this computer: leave.
    pub fn remove(&self, key: &str) {
        let key = key.to_owned();
        self.run(Doing::Removing, move |ring, _| ring.remove(&key));
    }

    /// Withdraw the shown words or code. An approval that already happened still counts.
    pub fn cancel(&self) {
        let state = self.0.state();
        if matches!(
            state.view.doing,
            Some(Doing::Preparing | Doing::Waiting | Doing::Phone)
        ) {
            state.cancel.store(true, Ordering::Release);
        }
    }

    pub fn dismiss(&self) {
        self.0.update(|view| view.message.clear());
    }

    /// Withdraw shown words and hand the connection to another window, within a time limit.
    pub fn shutdown(&self) {
        {
            let mut state = self.0.state();
            state.stopping = true;
            state.cancel.store(true, Ordering::Release);
        }
        self.0.changed.notify_all();
        let shared = self.0.clone();
        let (done, left) = mpsc::channel();
        std::thread::spawn(move || {
            let ring = shared.ring.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(ring) = ring {
                ring.quit();
            }
            let _ = done.send(());
        });
        let _ = left.recv_timeout(GOODBYE);
    }
}

#[cfg(test)]
#[path = "ring_properties.rs"]
mod properties;

#[cfg(test)]
mod tests {
    use super::*;

    // One test: the restriction holds for the whole process.
    #[test]
    fn a_relay_elsewhere_needs_tls_and_can_be_refused() {
        for good in [
            " ws://127.0.0.1:8787 ",
            "wss://relay.example",
            suggested_relay(),
        ] {
            assert_eq!(parse_relay(good).as_deref(), Ok(good.trim()));
        }
        for bad in ["", "ws://192.0.2.1:1", "http://127.0.0.1:1"] {
            assert!(parse_relay(bad).is_err(), "{bad}");
        }
        let missing = std::env::temp_dir().join("no/such/file");
        assert!(restrict_to_local_relay(missing.as_ref()).is_err());
        assert!(parse_relay("wss://127.0.0.1:8787").is_ok());
        assert!(parse_relay("wss://relay.example").is_err());
        assert_eq!(suggested_relay(), "");
    }

    #[test]
    fn errors_say_what_to_do() {
        assert!(explain("not_found: no such slot").contains("expired"));
        assert_eq!(
            explain("another adoption operation is active"),
            explain("busy: x")
        );
        assert_eq!(explain("timed out"), explain("offline"));
        assert_eq!(explain("something else"), "something else");
    }

    #[test]
    fn a_grant_says_how_long_it_lasts() {
        let show = |state, length, ends_at| {
            given(Grant {
                id: "1".into(),
                label: "Jo".into(),
                state,
                length,
                code: Some("OTT0123456789ABCDEF".into()),
                ends_at,
            })
        };
        let unused = show(GrantState::Unused, Some(30 * DAY), None);
        assert_eq!(unused.state, "Not used yet, for 30 days");
        assert_eq!(unused.code, "OTT-0123-4567-89AB-CDEF");
        assert_eq!(
            show(GrantState::Unused, None, None).state,
            "Not used yet, for life"
        );
        let active = show(GrantState::Active, Some(DAY), Some(1_709_164_800));
        assert_eq!(active.state, "Until 2024-02-29");
        assert!(active.active && active.code.is_empty());
        assert_eq!(show(GrantState::Active, None, None).state, "For life");
        assert!(!show(GrantState::Ended, None, Some(1)).active);
    }

    #[test]
    fn a_pass_is_stored_when_it_gains_time_that_counts() {
        let now = 100 * DAY;
        assert!(worth(now + 2 * DAY, now + 7 * DAY, now));
        assert!(!worth(now + 6 * DAY, now + 6 * DAY + 3600, now));
        // The last hours of a grant are not lost.
        assert!(worth(now + 3600, now + 7200, now));
        assert!(!worth(now + 3600, now + 3600, now));
    }

    #[test]
    fn a_registration_of_another_profile_is_refused() {
        let root = std::env::temp_dir().join(format!("or-{}", uuid::Uuid::new_v4()));
        let paths = ottiri_profile::prepare(&root).unwrap().paths().clone();
        let ring = paths.desktop_ring();
        std::fs::create_dir_all(&ring).unwrap();
        assert!(check_registration(&paths).is_ok(), "no state");
        let write = |store: &Path| {
            let companion = serde_json::json!({
                "daemonStore": store, "endpoint": store.join("companion.sock"),
            });
            let text = serde_json::json!({ "companion": companion }).to_string();
            std::fs::write(ring.join("ring.json"), text).unwrap();
        };
        write(&paths.host_ring());
        assert!(check_registration(&paths).is_ok(), "own Host");
        write(Path::new("/home/someone/.ottiri/daemon/ring"));
        assert!(check_registration(&paths).is_err(), "another Host");
        std::fs::remove_dir_all(&root).unwrap();
    }
}
