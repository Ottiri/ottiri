//! Every configured Host. The frontend pushes the whole list (`configure`); the manager
//! keeps, restarts or stops each Host by id.

use crate::cancel::CancelToken;
use crate::config::{validate, HostConfig};
use crate::handle::HostHandle;
use crate::link::LinkLimits;
use crate::ring::dial::RelayDialer;
use crate::ring::hosts::{AvailableHost, Reachability, RingHosts, RouteKind, VerifiedRingHost};
use crate::status::{HostSnapshot, HostStatus};
use crate::transport::Routes;
use ottiri_protocol::msg::{ProtocolRange, TerminalInfo};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Receives every status change and every `terminals` list. Called under a Host's lock, in
/// order; must not call back into the manager.
pub trait Observer: Send + Sync {
    fn status(&self, s: &HostStatus);
    fn terminals(&self, host: &str, list: &[TerminalInfo]);
    /// `configure` changed a Host's display settings (its name, say) without touching its
    /// connection. Called outside any Host's lock; must not block or call back into the
    /// manager either.
    fn renamed(&self, _host: &str) {}
    /// Effective availability changed. Called outside Host/Connector locks.
    fn available(&self, _hosts: &[AvailableHost]) {}
    /// The current link of `host` asks this Desktop to open `url` for a program in
    /// `terminal` (`term.open-url`): the Daemon sends it only to the Desktop attending
    /// that Terminal. Unchecked: the implementation checks it before it opens anything.
    /// Called on the link's reader thread, outside every Host lock; must not block.
    fn open_url(&self, _host: &str, _terminal: uuid::Uuid, _url: &str) {}
    /// This machine's own Daemon (the Local Host link only) asks this Desktop to carry out
    /// an agent's Ring operation, with the nonce this link issued for it. The
    /// implementation verifies `call.auth` against this computer's Daemon key in the
    /// verified Roster before it acts, and answers once. Called on the link's reader
    /// thread, outside every Host lock; must not block. Without an implementation the
    /// answer is `unavailable`.
    fn ring_admin(&self, call: RingAdminCall) {
        call.answer(ottiri_protocol::ring_admin::RingAdminOutcome::Refused {
            code: "unavailable".into(),
            detail: None,
        });
    }
}

/// One agent's Ring operation from this machine's own Daemon.
pub struct RingAdminCall {
    link: std::sync::Weak<crate::link::Link>,
    pub op: uuid::Uuid,
    pub request: ottiri_protocol::ring_admin::RingAdminRequest,
    pub auth: ottiri_protocol::ring_admin::RingAdminAuth,
}

impl std::fmt::Debug for RingAdminCall {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RingAdminCall")
            .field("op", &self.op)
            .field("kind", &self.request.kind())
            .finish_non_exhaustive()
    }
}

impl RingAdminCall {
    pub(crate) fn new(
        link: std::sync::Weak<crate::link::Link>,
        op: uuid::Uuid,
        request: ottiri_protocol::ring_admin::RingAdminRequest,
        auth: ottiri_protocol::ring_admin::RingAdminAuth,
    ) -> Self {
        RingAdminCall {
            link,
            op,
            request,
            auth,
        }
    }

    pub(crate) fn send_result(
        link: std::sync::Weak<crate::link::Link>,
        op: uuid::Uuid,
        outcome: ottiri_protocol::ring_admin::RingAdminOutcome,
    ) {
        let Some(link) = link.upgrade() else { return };
        let _ = link.request(
            ottiri_protocol::msg::ClientMsg::DesktopRingAdminResult { op, outcome },
            Duration::from_secs(30),
            Box::new(|r| {
                if let Err(e) = r {
                    ottiri_protocol::diag!(
                        "ottiri: the Daemon refused a Ring operation result: {}",
                        e.message
                    );
                }
            }),
        );
    }

    /// Answer the Daemon (consumes the call: once).
    pub fn answer(self, outcome: ottiri_protocol::ring_admin::RingAdminOutcome) {
        Self::send_result(self.link.clone(), self.op, outcome);
    }

    /// The last moment this call may change anything: the Daemon's signed
    /// expiry, which lies within the Daemon's own wait. Past it the Daemon has told the agent
    /// `uncertain` or given up, and nothing may be published.
    pub fn deadline(&self) -> Instant {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(u64::MAX);
        // `now` is rounded down, so up to one millisecond of it has passed already.
        let left = self
            .auth
            .expires_at_ms
            .saturating_sub(now.saturating_add(1));
        Instant::now() + Duration::from_millis(left)
    }

    /// Right before publishing a removal, ask the Daemon whether it still stands. `Ok`:
    /// the end of the lease the Daemon gave (counted from before the question), within which
    /// the publication may be enqueued. `Err` with the Daemon's `<code>: <message>`,
    /// or when the link is gone or silent.
    pub fn check(&self) -> Result<Instant, String> {
        let asked = Instant::now();
        let Some(link) = self.link.upgrade() else {
            return Err("expired: the link to this computer's Daemon closed".into());
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let wait = self
            .deadline()
            .saturating_duration_since(asked)
            .min(Duration::from_secs(5));
        if wait.is_zero() {
            return Err("expired: the removal's deadline passed".into());
        }
        link.request(
            ottiri_protocol::msg::ClientMsg::DesktopRingAdminCheck { op: self.op },
            wait,
            Box::new(move |r| {
                let _ = tx.send(r.map_err(|e| e.message));
            }),
        )
        .map_err(|e| format!("expired: {}", e.message))?;
        let v = rx
            .recv_timeout(wait + Duration::from_secs(1))
            .unwrap_or_else(|_| Err("expired: the Daemon did not confirm the removal".into()))?;
        lease_end(asked, &v, self.deadline())
    }

    /// A call for tests, answering into `link`.
    #[cfg(test)]
    pub(crate) fn for_test(
        op: uuid::Uuid,
        request: ottiri_protocol::ring_admin::RingAdminRequest,
        auth: ottiri_protocol::ring_admin::RingAdminAuth,
    ) -> Self {
        Self::new(std::sync::Weak::new(), op, request, auth)
    }
}

/// The end of the lease in a `desktop.ring-admin-check` answer (`{"leaseMs": n}`), counted
/// from `asked`, never past `deadline`.
pub(crate) fn lease_end(
    asked: Instant,
    v: &serde_json::Value,
    deadline: Instant,
) -> Result<Instant, String> {
    let ms = v
        .get("leaseMs")
        .and_then(serde_json::Value::as_u64)
        .ok_or("expired: the Daemon's answer carries no lease")?;
    Ok((asked + Duration::from_millis(ms)).min(deadline))
}

#[derive(Clone)]
pub struct ManagerConfig {
    pub desktop_version: String,
    pub ours: ProtocolRange,
    pub routes: Arc<dyn Routes>,
    pub observer: Arc<dyn Observer>,
    /// 1 s in production; the backoff schedule is in these units.
    pub backoff_unit: Duration,
    /// A connection up this long resets the backoff.
    pub stable_after: Duration,
    pub hello_timeout: Duration,
    pub call_timeout: Duration,
    /// `upload_commit` and `file_stat`, which may hash a large file on the Host.
    pub long_call_timeout: Duration,
    /// `term.open`, `term.attach`, `term.close`, `term.update` and `daemon.upgrade`.
    pub term_timeout: Duration,
    pub link_limits: LinkLimits,
    pub(crate) replay_budget: crate::attachments::ReplayBudget,
    pub(crate) action_targets: crate::action_targets::ActionTargets,
    pub(crate) user_observer: Arc<dyn Observer>,
    pub(crate) output_bytes: Arc<std::sync::atomic::AtomicUsize>,
}

impl ManagerConfig {
    pub fn new(
        desktop_version: impl Into<String>,
        routes: Arc<dyn Routes>,
        observer: Arc<dyn Observer>,
    ) -> Self {
        Self {
            desktop_version: desktop_version.into(),
            ours: ottiri_protocol::PROTOCOL,
            routes,
            user_observer: observer.clone(),
            observer,
            action_targets: Default::default(),
            backoff_unit: Duration::from_secs(1),
            stable_after: Duration::from_secs(10),
            hello_timeout: Duration::from_secs(30),
            call_timeout: Duration::from_secs(60),
            long_call_timeout: Duration::from_secs(300),
            term_timeout: Duration::from_secs(30),
            link_limits: LinkLimits::default(),
            replay_budget: Default::default(),
            output_bytes: Default::default(),
        }
    }
}

/// Stopping is bounded: whatever has not finished by then is abandoned (its children are
/// already killed by the cancel).
const STOP_DEADLINE: Duration = Duration::from_secs(3);

#[derive(Clone)]
struct HostAlias {
    host: String,
    daemon_key: Option<ottiri_protocol::ring::SignKey>,
}

// Relay status/output is exposed through the broker facade even in the owner process.
// Raw owner generations must not race facade generations on the UI Observer. A link to open
// (`term.open-url`) is no status: the owner opens it, on this computer, for every window of
// the profile (the Daemon chose this connection because one of them attends the Terminal).
struct OwnerRelayObserver(Arc<dyn Observer>);
impl Observer for OwnerRelayObserver {
    fn status(&self, _: &HostStatus) {}
    fn terminals(&self, _: &str, _: &[TerminalInfo]) {}
    fn open_url(&self, host: &str, terminal: uuid::Uuid, url: &str) {
        self.0.open_url(host, terminal, url);
    }
}

pub struct Manager {
    mc: Arc<ManagerConfig>,
    broker: Mutex<Option<Arc<crate::ring::broker::BrokerClient>>>,
    broker_follower: AtomicBool,
    action_refresh: Mutex<()>,
    hosts: Mutex<Vec<Arc<HostHandle>>>,
    /// The Local Host when its Terminals run in a Daemon ([`Manager::set_local`]). Outside
    /// `configure`: the frontend's Host list never names it.
    local: Mutex<Option<Arc<HostHandle>>>,
    ring: Mutex<Option<RingHosts>>,
    ring_generation: AtomicU64,
    relay: Mutex<Vec<Arc<HostHandle>>>,
    /// The Relay Hosts whose presence was Online in the last committed projection: a
    /// retained Relay HostHandle is kicked only on its own Host's transition to Online.
    relay_online: Mutex<HashSet<ottiri_protocol::ring::SignKey>>,
    available: Mutex<Vec<AvailableHost>>,
    aliases: Mutex<HashMap<String, HostAlias>>,
    configure_lock: Mutex<()>,
    config_gen: AtomicU64,
    shut: AtomicBool,
    /// Manager-wide work outside any Host (connection tests); cancelled by `shutdown`.
    cancel: CancelToken,
}

fn join_all(joins: Vec<JoinHandle<()>>, deadline: Instant) {
    for j in joins {
        while !j.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        if j.is_finished() {
            let _ = j.join();
        }
    }
}

/// The members that are online now and were not before (`was`, which becomes `online`).
fn came_online(
    was: &mut HashSet<ottiri_protocol::ring::SignKey>,
    online: HashSet<ottiri_protocol::ring::SignKey>,
) -> HashSet<ottiri_protocol::ring::SignKey> {
    let came = online.difference(was).copied().collect();
    *was = online;
    came
}

/// A retained association is corroboration only for the exact saved target. Names and
/// paths are never identity, and changing the command invalidates the association too.
fn saved_alias_matches(
    association: &crate::ring::HostMember,
    key: &ottiri_protocol::ring::SignKey,
    cfg: &HostConfig,
) -> bool {
    association.sign_key == *key && association.target == cfg.ssh_target
}

impl Manager {
    pub fn new(mut cfg: ManagerConfig) -> Self {
        // A cloned configuration must not share another Manager's public action tokens, nor
        // its latest release.
        cfg.action_targets = Default::default();
        cfg.user_observer = cfg.observer.clone();
        cfg.observer = Arc::new(crate::action_targets::PublicObserver {
            targets: cfg.action_targets.clone(),
            inner: cfg.user_observer.clone(),
        });
        Self {
            mc: Arc::new(cfg),
            broker: Mutex::new(None),
            broker_follower: AtomicBool::new(false),
            action_refresh: Mutex::new(()),
            hosts: Mutex::new(Vec::new()),
            local: Mutex::new(None),
            ring: Mutex::new(None),
            ring_generation: AtomicU64::new(0),
            relay: Mutex::new(Vec::new()),
            relay_online: Mutex::new(HashSet::new()),
            available: Mutex::new(Vec::new()),
            aliases: Mutex::new(HashMap::new()),
            configure_lock: Mutex::new(()),
            config_gen: AtomicU64::new(0),
            shut: AtomicBool::new(false),
            cancel: CancelToken::new(),
        }
    }

    pub(crate) fn replay_budget(&self) -> crate::attachments::ReplayBudget {
        self.mc.replay_budget.clone()
    }

    fn next_gen(&self) -> u64 {
        self.config_gen.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Idempotent. Unchanged Hosts keep running; a changed SSH target or daemon command
    /// restarts the Host but keeps its attachments (re-attached on the new link); removed
    /// Hosts are stopped.
    pub fn configure(&self, hosts: Vec<HostConfig>) -> Result<(), String> {
        validate(&hosts)?;
        let _one = self.configure_lock.lock().unwrap();
        if self.shut.load(Ordering::SeqCst) {
            return Ok(());
        }
        let current: HashMap<String, Arc<HostHandle>> = self
            .hosts
            .lock()
            .unwrap()
            .iter()
            .map(|h| (h.id().to_string(), h.clone()))
            .collect();
        // Retargeting invalidates a retained Ring association before any successor run
        // starts. A delayed r_ lookup must not reach the new, unverified SSH target.
        let unchanged: std::collections::HashSet<_> = current
            .iter()
            .filter_map(|(id, h)| {
                hosts
                    .iter()
                    .find(|cfg| cfg.id == *id)
                    .filter(|cfg| {
                        !cfg.connection_differs(&h.saved_config().expect("configured route"))
                    })
                    .map(|_| id.clone())
            })
            .collect();
        // A Host callback may hold its State indefinitely. Never read it while holding
        // aliases: shutdown must remain independent of blocked deliveries/configure.
        self.aliases.lock().unwrap().retain(|_, representative| {
            unchanged.contains(&representative.host) || representative.host == crate::LOCAL_HOST_ID
        });
        let mut joins = Vec::new();
        let mut replaced = Vec::new();
        let mut next = Vec::new();
        for cfg in &hosts {
            match current.get(&cfg.id) {
                Some(h) => {
                    if cfg.connection_differs(&h.saved_config().expect("configured route")) {
                        joins.extend(h.stop_begin());
                        replaced.push((h.clone(), cfg.clone()));
                    } else {
                        let before = h.saved_config().expect("configured route").name;
                        h.set_display(cfg.clone());
                        if before != cfg.name {
                            self.mc.observer.renamed(&cfg.id);
                        }
                    }
                    next.push(h.clone());
                }
                None => {
                    let h = Arc::new(HostHandle::new(
                        cfg.clone(),
                        self.mc.clone(),
                        self.next_gen(),
                    ));
                    next.push(h);
                }
            }
        }
        for (id, h) in &current {
            if !hosts.iter().any(|c| &c.id == id) {
                joins.extend(h.stop_begin());
            }
        }
        join_all(joins, Instant::now() + STOP_DEADLINE);
        for (h, cfg) in &replaced {
            h.reset(cfg.clone(), self.next_gen());
        }
        // Serialized with `shutdown` by the hosts lock: either it already took the list
        // (and `shut` is set, so nothing starts) or it will take the new one.
        let mut hs = self.hosts.lock().unwrap();
        if self.shut.load(Ordering::SeqCst) {
            return Ok(());
        }
        *hs = next;
        drop(hs);
        self.reconcile_available();
        Ok(())
    }

    /// Run the Local Host's Terminals in a Daemon, reached through `cfg` (its id is
    /// [`crate::LOCAL_HOST_ID`]; the transport factory's `direct` dialer reaches it). Once; a
    /// second call is ignored, as is any after `shutdown`.
    pub fn set_local(&self, cfg: HostConfig) {
        let mut local = self.local.lock().unwrap();
        if local.is_some() || self.shut.load(Ordering::SeqCst) {
            return;
        }
        let h = Arc::new(HostHandle::new(cfg, self.mc.clone(), self.next_gen()));
        h.sh.local_host.store(true, Ordering::SeqCst);
        h.start();
        *local = Some(h);
        drop(local);
        let _one = self.configure_lock.lock().unwrap();
        self.reconcile_available();
    }

    fn local(&self) -> Option<Arc<HostHandle>> {
        self.local.lock().unwrap().clone()
    }

    /// The local Host's handle, when this Desktop has one.
    pub(crate) fn local_handle(&self) -> Option<Arc<HostHandle>> {
        self.local()
    }

    pub fn host(&self, id: &str) -> Option<Arc<HostHandle>> {
        let resolved = self.aliases.lock().unwrap().get(id).cloned();
        let target = resolved
            .as_ref()
            .map(|alias| alias.host.as_str())
            .unwrap_or(id);
        let handle = self
            .local()
            .filter(|local| local.id() == target)
            .or_else(|| {
                self.hosts
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|h| h.id() == target)
                    .cloned()
            })
            .or_else(|| {
                self.relay
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|h| h.id() == target)
                    .cloned()
            })?;
        if id != target {
            if let Some(key) = resolved.and_then(|alias| alias.daemon_key) {
                if !handle.allows_ring_identity(&key) {
                    return None;
                }
                return Some(HostHandle::for_identity(handle, key));
            }
        }
        Some(handle)
    }

    /// UI/transfer lookup. Independent configured routes remain explicit direct access;
    /// Relay and identity aliases never expose the owner's private handle.
    pub fn access(&self, id: &str) -> Option<crate::HostAccess> {
        let broker = self.broker.lock().unwrap().clone();
        let explicit_saved = self.hosts.lock().unwrap().iter().any(|h| h.id() == id)
            || (id == crate::LOCAL_HOST_ID && self.local().is_some());
        if !explicit_saved {
            if let Some(client) = broker {
                let proxy = client.proxy(id)?;
                let authorized = self.ring.lock().unwrap().as_ref().is_some_and(|ring| {
                    VerifiedRingHost::project(&ring.state.chain)
                        .iter()
                        .any(|host| host.sign_key == proxy.canonical())
                });
                if !authorized {
                    return None;
                }
                return Some(crate::HostAccess::Broker(proxy));
            }
        }
        self.host(id).map(crate::HostAccess::Direct)
    }

    pub(crate) fn set_broker(
        &self,
        client: Arc<crate::ring::broker::BrokerClient>,
        follower: bool,
    ) {
        self.broker_follower.store(follower, Ordering::Release);
        *self.broker.lock().unwrap() = Some(client);
    }

    fn refresh_action_targets(
        &self,
        client: &crate::ring::broker::BrokerClient,
    ) -> (Vec<AvailableHost>, crate::ring::broker::BrokerPublication) {
        let _refresh = self.action_refresh.lock().unwrap();
        let publication = client.publication();
        let rows = self.available_hosts();
        let roots = self
            .hosts
            .lock()
            .unwrap()
            .iter()
            .map(|h| h.snapshot())
            .chain(self.local().iter().map(|h| h.snapshot()))
            .chain(self.relay.lock().unwrap().iter().map(|h| h.snapshot()))
            .collect::<Vec<_>>();
        self.mc.action_targets.reconcile(&rows, &roots);
        let keys: std::collections::HashSet<_> =
            rows.iter().filter_map(|row| row.daemon_key).collect();
        let broker_rows: Vec<_> = publication
            .hosts
            .iter()
            .filter(|row| row.daemon_key.is_some_and(|key| keys.contains(&key)))
            .cloned()
            .collect();
        self.mc
            .action_targets
            .broker(publication.epoch, &broker_rows, &publication.snapshots);
        (rows, publication)
    }
    pub(crate) fn broker_changed(&self) {
        let client = self.broker.lock().unwrap().clone();
        if let Some(client) = client {
            let (rows, publication) = self.refresh_action_targets(&client);
            for snapshot in publication.snapshots {
                if let Some(row) = rows.iter().find(|row| row.id == snapshot.status.host) {
                    if row.active_route != RouteKind::Relay {
                        if let Some(direct) = self.host(&row.id) {
                            self.mc.observer.status(&direct.status());
                            continue;
                        }
                    }
                    let key = publication
                        .hosts
                        .iter()
                        .find(|h| h.id == snapshot.status.host)
                        .and_then(|h| h.daemon_key);
                    if let Some(status) = key.and_then(|key| {
                        self.mc.action_targets.broker_status(
                            &snapshot.status,
                            publication.epoch,
                            key,
                        )
                    }) {
                        self.mc.user_observer.status(&status);
                        if let Some(terminals) = snapshot.terminals {
                            self.mc
                                .user_observer
                                .terminals(&snapshot.status.host, &terminals);
                        }
                    }
                }
            }
            self.mc.user_observer.available(&rows);
        }
    }
    pub(crate) fn action_targets(&self) -> crate::action_targets::ActionTargets {
        self.mc.action_targets.clone()
    }

    /// The Local Host first, then the configured Hosts in their order.
    pub fn snapshot(&self) -> Vec<HostSnapshot> {
        let client = self.broker.lock().unwrap().clone();
        if let Some(client) = &client {
            self.refresh_action_targets(client);
        }
        let mut snapshots: Vec<_> = self.all().iter().map(|h| h.access_snapshot()).collect();
        if let Some(client) = client {
            let hosts = self.available_hosts();
            let broker_snapshots = client.snapshots();
            for row in hosts.iter().filter(|h| {
                h.active_route == RouteKind::Relay
                    || (self.broker_follower.load(Ordering::Acquire) && self.host(&h.id).is_none())
            }) {
                snapshots.retain(|s| s.status.host != row.id);
                snapshots.push(
                    broker_snapshots
                        .iter()
                        .find(|s| s.status.host == row.id)
                        .cloned()
                        .unwrap_or_else(|| HostSnapshot {
                            status: HostStatus::initial(&row.id, &self.mc.desktop_version, 0),
                            terminals: None,
                        }),
                );
            }
        }
        snapshots
    }

    fn all(&self) -> Vec<Arc<HostHandle>> {
        let mut all: Vec<_> = self.local().into_iter().collect();
        let aliases = self.aliases.lock().unwrap().clone();
        all.extend(
            self.hosts
                .lock()
                .unwrap()
                .iter()
                .filter(|h| aliases.get(h.id()).is_none_or(|alias| alias.host == h.id()))
                .cloned(),
        );
        all.extend(self.relay.lock().unwrap().iter().cloned());
        all
    }

    /// Trusted Desktop projection only: callers cannot authorize a Host with a display row.
    pub(crate) fn set_ring_hosts(&self, hosts: Option<RingHosts>) {
        let _one = self.configure_lock.lock().unwrap();
        {
            let mut ring = self.ring.lock().unwrap();
            *ring = hosts;
            self.ring_generation.fetch_add(1, Ordering::SeqCst);
        }
        self.reconcile_available();
    }

    /// The owner generation was already fenced. Do not wait on configure: a saved SSH
    /// delivery may hold its State while another thread reconfigures it. Retire just the
    /// Relay handles, independently of those callbacks, before releasing the election.
    pub(crate) fn retire_ring_hosts(&self) {
        let mut relay = self.relay.lock().unwrap();
        {
            let mut ring = self.ring.lock().unwrap();
            *ring = None;
            self.ring_generation.fetch_add(1, Ordering::SeqCst);
        }
        let retired = std::mem::take(&mut *relay);
        let rows = {
            let mut available = self.available.lock().unwrap();
            available.retain(|row| row.active_route != RouteKind::Relay);
            for row in available.iter_mut() {
                row.routes.retain(|route| *route != RouteKind::Relay);
            }
            available.clone()
        };
        self.aliases
            .lock()
            .unwrap()
            .retain(|_, id| rows.iter().any(|row| row.id == id.host));
        drop(relay);
        let mut joins = Vec::new();
        for host in retired {
            host.retire();
            joins.extend(host.stop_begin());
        }
        join_all(joins, Instant::now() + STOP_DEADLINE);
        self.mc.observer.available(&rows);
    }

    /// Synthetic public projection for source-local broker ordering negatives only;
    /// no membership/Noise authority or running Host is manufactured by this fixture.
    #[cfg(test)]
    // Used only by broker.rs's Unix-only ordering tests.
    pub(crate) fn test_publish_broker_target(
        &self,
        cfg: HostConfig,
        key: ottiri_protocol::ring::SignKey,
    ) -> Arc<HostHandle> {
        let host = Arc::new(HostHandle::new(cfg.clone(), self.mc.clone(), 1));
        self.hosts.lock().unwrap().push(host.clone());
        self.available.lock().unwrap().push(AvailableHost {
            id: cfg.id.clone(),
            aliases: vec![cfg.id],
            name: cfg.name,
            color: None,
            daemon_key: Some(key),
            routes: vec![RouteKind::Ssh],
            active_route: RouteKind::Ssh,
            reachability: Reachability::Unknown,
        });
        host
    }

    /// Test hook: `h` as this Desktop's local Host handle.
    #[cfg(test)]
    pub(crate) fn test_set_local_handle(&self, h: Arc<HostHandle>) {
        *self.local.lock().unwrap() = Some(h);
    }

    pub fn available_hosts(&self) -> Vec<AvailableHost> {
        let mut rows = self.available.lock().unwrap().clone();
        if self.broker_follower.load(Ordering::Acquire) {
            if let Some(client) = self.broker.lock().unwrap().clone() {
                let keys: std::collections::HashSet<_> = self
                    .ring
                    .lock()
                    .unwrap()
                    .as_ref()
                    .map(|ring| {
                        VerifiedRingHost::project(&ring.state.chain)
                            .into_iter()
                            .map(|h| h.sign_key)
                            .collect()
                    })
                    .unwrap_or_default();
                for row in client.hosts() {
                    if row.daemon_key.is_some_and(|key| keys.contains(&key)) {
                        rows.retain(|existing| {
                            existing.daemon_key != row.daemon_key
                                && !row.aliases.contains(&existing.id)
                        });
                        rows.push(row);
                    }
                }
            }
        }
        rows
    }

    // Called on the routing worker/configure thread, never a Connector callback.
    fn reconcile_available(&self) {
        if self.shut.load(Ordering::SeqCst) {
            return;
        }
        let saved = self.hosts.lock().unwrap().clone();
        let local = self.local();
        let (ring, ring_generation) = {
            let ring = self.ring.lock().unwrap();
            (ring.clone(), self.ring_generation.load(Ordering::SeqCst))
        };
        let mut rows: Vec<AvailableHost> = local
            .iter()
            .chain(saved.iter())
            .map(|h| {
                let cfg = h.saved_config().expect("configured route");
                let kind = if h.id() == crate::LOCAL_HOST_ID {
                    RouteKind::Local
                } else {
                    RouteKind::Ssh
                };
                AvailableHost {
                    id: h.id().into(),
                    aliases: vec![h.id().into()],
                    name: cfg.name,
                    color: cfg.color,
                    daemon_key: None,
                    routes: vec![kind],
                    active_route: kind,
                    reachability: Reachability::Unknown,
                }
            })
            .collect();
        let mut desired = Vec::new();
        let mut online = HashSet::new();
        if let Some(ring) = ring {
            for descriptor in VerifiedRingHost::project(&ring.state.chain) {
                if ring
                    .owner
                    .as_ref()
                    .is_some_and(|owner| !owner.authorized(&descriptor))
                {
                    continue;
                }
                let relay_id = descriptor.id();
                let mut equivalent = Vec::new();
                if local
                    .as_ref()
                    .is_some_and(|host| host.allows_ring_identity(&descriptor.sign_key))
                    && ring.state.local_member == Some(descriptor.sign_key)
                {
                    equivalent.push(crate::LOCAL_HOST_ID.to_string());
                }
                for h in &saved {
                    let cfg = h.saved_config().expect("configured route");
                    if ring
                        .state
                        .host_members
                        .get(h.id())
                        .is_some_and(|m| saved_alias_matches(m, &descriptor.sign_key, &cfg))
                        && h.allows_ring_identity(&descriptor.sign_key)
                    {
                        equivalent.push(h.id().to_string());
                    }
                }
                let representative = equivalent
                    .first()
                    .cloned()
                    .unwrap_or_else(|| relay_id.clone());
                let presence = ring
                    .owner
                    .as_ref()
                    .map(|o| o.reachability(&descriptor))
                    .unwrap_or(Reachability::Unknown);
                if equivalent.is_empty() {
                    let is_online = presence == Reachability::Online;
                    rows.push(AvailableHost {
                        id: relay_id.clone(),
                        aliases: vec![relay_id.clone()],
                        name: descriptor.name.clone(),
                        color: None,
                        daemon_key: Some(descriptor.sign_key),
                        routes: vec![RouteKind::Relay],
                        active_route: RouteKind::Relay,
                        reachability: presence,
                    });
                    if let Some(owner) = &ring.owner {
                        if owner.authorized(&descriptor) {
                            if is_online {
                                online.insert(descriptor.sign_key);
                            }
                            desired.push(RelayDialer {
                                host: descriptor,
                                owner: owner.clone(),
                            });
                        }
                    }
                } else {
                    let mut aliases = equivalent.clone();
                    aliases.push(relay_id);
                    rows.retain(|row| row.id == representative || !equivalent.contains(&row.id));
                    if let Some(row) = rows.iter_mut().find(|row| row.id == representative) {
                        row.aliases = aliases;
                        row.daemon_key = Some(descriptor.sign_key);
                        row.routes.push(RouteKind::Relay);
                        row.reachability = presence;
                    }
                }
            }
        }
        let aliases: HashMap<_, _> = rows
            .iter()
            .flat_map(|row| {
                row.aliases.iter().map(|alias| {
                    (
                        alias.clone(),
                        HostAlias {
                            host: row.id.clone(),
                            daemon_key: row.daemon_key,
                        },
                    )
                })
            })
            .collect();
        let current = std::mem::take(&mut *self.relay.lock().unwrap());
        let mut next = Vec::new();
        let mut retained = Vec::new();
        let mut joins = Vec::new();
        for dialer in desired {
            if let Some(h) = current
                .iter()
                .find(|h| h.relay_route().is_some_and(|old| old.same_route(&dialer)))
            {
                next.push(h.clone());
                retained.push((dialer.host.sign_key, h.clone()));
            } else {
                let mut mc = (*self.mc).clone();
                mc.observer = Arc::new(OwnerRelayObserver(self.mc.observer.clone()));
                next.push(Arc::new(HostHandle::new_relay(
                    dialer,
                    Arc::new(mc),
                    self.next_gen(),
                )));
            }
        }
        for old in &current {
            if !next.iter().any(|h| Arc::ptr_eq(old, h)) {
                old.retire();
                joins.extend(old.stop_begin());
            }
        }
        // Keep only the representative's saved route running for a verified alias group.
        for h in &saved {
            if aliases
                .get(h.id())
                .is_some_and(|alias| alias.host != h.id())
            {
                joins.extend(h.stop_begin());
            } else {
                h.start();
            }
        }
        join_all(joins, Instant::now() + STOP_DEADLINE);
        let mut relay = self.relay.lock().unwrap();
        if self.shut.load(Ordering::SeqCst)
            || self.ring_generation.load(Ordering::SeqCst) != ring_generation
        {
            for host in next {
                host.retire();
                let _ = host.stop_begin();
            }
            return;
        }
        let roots = saved
            .iter()
            .chain(local.iter())
            .chain(next.iter())
            .map(|h| h.snapshot())
            .collect::<Vec<_>>();
        for h in &next {
            h.start();
        }
        // A retained handle whose Host just came Online retries now instead of waiting out
        // its backoff (its dials failed locally while the Host was offline). Only its own
        // transition counts: another Host's presence churn never bypasses its backoff.
        {
            let mut was_online = self.relay_online.lock().unwrap();
            let came = came_online(&mut was_online, online);
            for (key, h) in &retained {
                if came.contains(key) && !h.status().usable() {
                    h.kick();
                }
            }
        }
        *relay = next;
        *self.aliases.lock().unwrap() = aliases;
        let changed = {
            let mut available = self.available.lock().unwrap();
            let changed = *available != rows;
            *available = rows.clone();
            changed
        };
        drop(relay);
        let client = self.broker.lock().unwrap().clone();
        if let Some(client) = client {
            self.refresh_action_targets(&client);
        } else {
            let _refresh = self.action_refresh.lock().unwrap();
            self.mc
                .action_targets
                .reconcile(&self.available_hosts(), &roots);
        }
        if changed {
            self.mc.observer.available(&rows);
        }
    }

    pub fn kick_all(&self) {
        for row in self.available_hosts() {
            if let Some(access) = self.access(&row.id) {
                access.kick();
            }
        }
    }

    /// Stop every Host in parallel: kill each ssh, join, and return within 3 s of entry
    /// whatever else is going on (a configure in progress, a sink blocked in a delivery).
    /// No new configuration starts anything afterwards. Daemons and their Terminals keep
    /// running. Idempotent.
    pub fn shutdown(&self) {
        let deadline = Instant::now() + STOP_DEADLINE;
        self.shut.store(true, Ordering::SeqCst);
        self.cancel.cancel();
        let client = self.broker.lock().unwrap().take();
        if let Some(client) = client {
            client.stop();
        }
        let mut hosts: Vec<Arc<HostHandle>> = std::mem::take(&mut *self.hosts.lock().unwrap());
        hosts.extend(self.local.lock().unwrap().take());
        hosts.extend(std::mem::take(&mut *self.relay.lock().unwrap()));
        self.available.lock().unwrap().clear();
        self.mc.action_targets.reconcile(&[], &[]);
        self.aliases.lock().unwrap().clear();
        let mut joins = Vec::new();
        for h in &hosts {
            h.retire();
            joins.extend(h.stop_begin());
        }
        join_all(joins, deadline);
    }
}

impl Drop for Manager {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
#[path = "manager_properties.rs"]
mod properties;

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::config::test_host;
    use crate::dial::{CommandDialer, Dialer, LocalDialer};
    use crate::status::StatusKind;
    use crate::transport::{CommandSpec, LocalShellTransport, Transport};
    use std::sync::Condvar;

    pub struct NullObserver;
    impl Observer for NullObserver {
        fn status(&self, _: &HostStatus) {}
        fn terminals(&self, _: &str, _: &[TerminalInfo]) {}
    }

    #[test]
    fn owner_relay_and_public_observers_pass_links_on() {
        let rec = Recorder::new();
        let t = uuid::Uuid::new_v4();
        let public = crate::action_targets::PublicObserver {
            targets: Default::default(),
            inner: rec.clone(),
        };
        let owner = super::OwnerRelayObserver(Arc::new(public));
        owner.open_url("r_x", t, "https://example.com/x");
        assert_eq!(
            *rec.urls.lock().unwrap(),
            vec![("r_x".to_string(), t, "https://example.com/x".to_string())]
        );
    }

    #[derive(Default)]
    pub struct Recorder {
        pub st: Mutex<Vec<HostStatus>>,
        pub lists: Mutex<Vec<(String, Vec<TerminalInfo>)>>,
        pub urls: Mutex<Vec<(String, uuid::Uuid, String)>>,
        cv: Condvar,
    }

    impl Recorder {
        pub fn new() -> Arc<Recorder> {
            Arc::new(Recorder::default())
        }
        pub fn statuses(&self) -> Vec<HostStatus> {
            self.st.lock().unwrap().clone()
        }
        pub fn wait_status(&self, pred: impl Fn(&HostStatus) -> bool) -> HostStatus {
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut g = self.st.lock().unwrap();
            loop {
                if let Some(s) = g.iter().find(|s| pred(s)) {
                    return s.clone();
                }
                let left = deadline.saturating_duration_since(Instant::now());
                assert!(!left.is_zero(), "no matching status in {:#?}", *g);
                g = self.cv.wait_timeout(g, left).unwrap().0;
            }
        }
    }

    impl Observer for Recorder {
        fn open_url(&self, host: &str, terminal: uuid::Uuid, url: &str) {
            self.urls
                .lock()
                .unwrap()
                .push((host.into(), terminal, url.into()));
            self.cv.notify_all();
        }
        fn status(&self, s: &HostStatus) {
            self.st.lock().unwrap().push(s.clone());
            self.cv.notify_all();
        }
        fn terminals(&self, host: &str, list: &[TerminalInfo]) {
            self.lists
                .lock()
                .unwrap()
                .push((host.into(), list.to_vec()));
            self.cv.notify_all();
        }
    }

    struct Script(String);
    impl Transport for Script {
        fn command(&self, _: &str) -> CommandSpec {
            LocalShellTransport::default().command(&self.0)
        }
        fn describe(&self) -> String {
            "script".into()
        }
    }

    impl Routes for Script {
        fn dialer(&self, _: &HostConfig) -> Box<dyn Dialer> {
            Box::new(CommandDialer {
                transport: Arc::new(Script(self.0.clone())),
                remote_cmd: "ottirid connect".into(),
            })
        }
    }

    /// Every Host is reached by running this local script.
    pub fn script(s: &str) -> Arc<dyn Routes> {
        Arc::new(Script(s.into()))
    }

    pub fn test_config(observer: Arc<dyn Observer>) -> ManagerConfig {
        let mut c = ManagerConfig::new("1.5.0", script("exit 1"), observer);
        c.backoff_unit = Duration::from_millis(10);
        c.stable_after = Duration::from_millis(500);
        c.hello_timeout = Duration::from_secs(5);
        c
    }

    #[test]
    fn saved_alias_matches_rejects_retarget_and_key_changes() {
        let key = ottiri_protocol::ring::DeviceKeys::generate()
            .unwrap()
            .sign_key();
        let mut cfg = test_host("h_aaaaaaaa", "old-target");
        let association = crate::ring::HostMember {
            sign_key: key,
            target: "old-target".into(),
        };
        assert!(saved_alias_matches(&association, &key, &cfg));
        cfg.name = "same display name".into();
        cfg.ssh_target = "new-target".into();
        assert!(!saved_alias_matches(&association, &key, &cfg));
        cfg.ssh_target = "old-target".into();
        let replaced_key = ottiri_protocol::ring::DeviceKeys::generate()
            .unwrap()
            .sign_key();
        assert!(!saved_alias_matches(&association, &replaced_key, &cfg));
    }

    #[test]
    fn configure_validates_and_diffs() {
        let rec = Recorder::new();
        let m = Manager::new(test_config(rec.clone()));
        assert!(m.configure(vec![test_host("local", "x")]).is_err());
        let a = test_host("h_aaaaaaaa", "a");
        let b = test_host("h_bbbbbbbb", "b");
        m.configure(vec![a.clone(), b.clone()]).unwrap();
        let ha = m.host("h_aaaaaaaa").unwrap();
        let gen_a = ha.status().config_generation;
        let gen_b = m.host("h_bbbbbbbb").unwrap().status().config_generation;
        assert_ne!(gen_a, gen_b);
        // Renaming keeps the running Host; retargeting replaces its configuration.
        let mut a2 = a.clone();
        a2.name = "renamed".into();
        let mut b2 = b.clone();
        b2.ssh_target = "b2".into();
        m.configure(vec![b2.clone(), a2.clone()]).unwrap();
        assert!(Arc::ptr_eq(&ha, &m.host("h_aaaaaaaa").unwrap()));
        assert_eq!(ha.saved_config().expect("configured route").name, "renamed");
        assert_eq!(ha.status().config_generation, gen_a);
        let hb = m.host("h_bbbbbbbb").unwrap();
        assert!(hb.status().config_generation > gen_b);
        assert_eq!(
            hb.saved_config().expect("configured route").ssh_target,
            "b2"
        );
        let order: Vec<String> = m.snapshot().iter().map(|s| s.status.host.clone()).collect();
        assert_eq!(order, ["h_bbbbbbbb", "h_aaaaaaaa"]);
        // Removing stops it.
        m.configure(vec![a2]).unwrap();
        assert!(m.host("h_bbbbbbbb").is_none());
        assert_eq!(m.snapshot().len(), 1);
        assert!(m.snapshot()[0].terminals.is_none());
        m.shutdown();
        m.configure(vec![b]).unwrap();
        assert!(m.snapshot().is_empty());
        let _ = StatusKind::Connected;
    }

    /// A Daemon that completes the handshake and hangs up at once, every time.
    #[test]
    fn flapping_connection_goes_offline() {
        use crate::link::testpeer::{hello_frame, terminals_frame};
        let dir = tempfile::tempdir().unwrap();
        let frames = dir.path().join("frames");
        let mut b = hello_frame(1, 1, "1.5.0");
        b.extend(terminals_frame(vec![]));
        std::fs::write(&frames, b).unwrap();
        let rec = Recorder::new();
        let mut mc = test_config(rec.clone());
        mc.routes = script(&format!("cat '{}'; sleep 0.05", frames.display()));
        mc.stable_after = Duration::from_secs(10);
        let m = Manager::new(mc);
        m.configure(vec![test_host("h_dddddddd", "d")]).unwrap();
        let s = rec.wait_status(|s| s.status == StatusKind::Offline);
        assert!(s.next_retry_at.is_some());
        let connected = rec
            .statuses()
            .iter()
            .filter(|s| s.status == StatusKind::Connected)
            .count();
        assert!(connected >= 3, "it did connect each time ({connected})");
        m.shutdown();
    }

    /// A scripted Daemon on a local socket: every connection gets `greeting`, then either
    /// stays open until the Desktop hangs up or is hung up on shortly.
    struct SocketPeer {
        path: std::path::PathBuf,
        accepts: Arc<std::sync::atomic::AtomicUsize>,
        _dir: tempfile::TempDir,
    }

    /// Greets its first connection with the first of `greetings`, and so on; the last one goes
    /// to all that follow.
    fn socket_peer(greetings: Vec<Vec<u8>>, hang_up: bool) -> SocketPeer {
        use std::io::{Read, Write};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.sock");
        let l = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let accepts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let n = accepts.clone();
        std::thread::spawn(move || {
            for s in l.incoming() {
                let Ok(mut s) = s else { return };
                let nth = n.fetch_add(1, Ordering::SeqCst).min(greetings.len() - 1);
                let _ = s.write_all(&greetings[nth]);
                std::thread::spawn(move || {
                    if hang_up {
                        std::thread::sleep(Duration::from_millis(50));
                        return;
                    }
                    let mut buf = [0u8; 4096];
                    while matches!(s.read(&mut buf), Ok(n) if n > 0) {}
                });
            }
        });
        SocketPeer {
            path,
            accepts,
            _dir: dir,
        }
    }

    fn greeting(min: u32, max: u32) -> Vec<u8> {
        use crate::link::testpeer::{hello_frame, terminals_frame};
        let mut b = hello_frame(min, max, "1.5.0");
        b.extend(terminals_frame(vec![]));
        b
    }

    struct Socket(std::path::PathBuf);
    impl Routes for Socket {
        fn dialer(&self, _: &HostConfig) -> Box<dyn Dialer> {
            Box::new(LocalDialer {
                path: self.0.clone(),
            })
        }
    }

    fn socket_manager(peer: &SocketPeer, rec: Arc<Recorder>) -> Manager {
        let mut mc = test_config(rec);
        mc.routes = Arc::new(Socket(peer.path.clone()));
        Manager::new(mc)
    }

    /// A Host that goes silent without hanging up: while a person looks at it, it is first shown
    /// as interrupted, takes nothing that is typed, and is dialed again a little later. Nobody
    /// asks a Host that is not looked at.
    #[test]
    fn a_silent_host_is_shown_and_dialed_again_while_a_person_looks() {
        let peer = socket_peer(vec![greeting(1, 1)], false);
        let rec = Recorder::new();
        let m = socket_manager(&peer, rec.clone());
        m.configure(vec![test_host("h_aaaaaaaa", "sock")]).unwrap();
        rec.wait_status(|s| s.usable());
        let host = m.host("h_aaaaaaaa").unwrap();
        std::thread::sleep(Duration::from_millis(3500));
        assert!(!host.status().interrupted, "nobody looks at it");

        host.watch(Duration::from_secs(60));
        let from = Instant::now();
        rec.wait_status(|s| s.usable() && s.interrupted);
        assert!(from.elapsed() < Duration::from_secs(4));
        let typed = host.term_input(uuid::Uuid::new_v4(), "x".into(), None, None, None);
        assert_eq!(typed.unwrap_err().code, crate::HostErrorCode::Offline);
        assert_eq!(peer.accepts.load(Ordering::SeqCst), 1);
        let deadline = Instant::now() + Duration::from_secs(8);
        while peer.accepts.load(Ordering::SeqCst) < 2 {
            assert!(Instant::now() < deadline, "it is dialed again");
            std::thread::sleep(Duration::from_millis(20));
        }
        m.shutdown();
    }

    struct Shared {
        way: LocalDialer,
        full: Arc<AtomicBool>,
    }
    impl Dialer for Shared {
        fn dial(
            &self,
            cancel: &crate::CancelToken,
        ) -> Result<crate::dial::Dialed, crate::dial::DialError> {
            self.way.dial(cancel)
        }
        fn describe(&self) -> String {
            "shared".into()
        }
        fn far(&self) -> bool {
            true
        }
        fn full(&self) -> bool {
            self.full.load(Ordering::SeqCst)
        }
    }
    struct Sharing(std::path::PathBuf, Arc<AtomicBool>);
    impl Routes for Sharing {
        fn dialer(&self, _: &HostConfig) -> Box<dyn Dialer> {
            let way = LocalDialer {
                path: self.0.clone(),
            };
            let full = self.1.clone();
            Box::new(Shared { way, full })
        }
    }

    /// While other Hosts fill the connection that a Host shares with them, its answer may only be
    /// late: it is not called interrupted. Once the connection is free again, it is.
    #[test]
    fn a_host_is_not_blamed_for_what_others_send_over_its_connection() {
        let peer = socket_peer(vec![greeting(1, 1)], false);
        let rec = Recorder::new();
        let full = Arc::new(AtomicBool::new(true));
        let mut mc = test_config(rec.clone());
        mc.routes = Arc::new(Sharing(peer.path.clone(), full.clone()));
        let m = Manager::new(mc);
        m.configure(vec![test_host("h_aaaaaaaa", "sock")]).unwrap();
        rec.wait_status(|s| s.usable());
        let host = m.host("h_aaaaaaaa").unwrap();
        host.watch(Duration::from_secs(60));
        let typed = host.term_input(uuid::Uuid::new_v4(), "x".into(), None, None, None);
        assert_eq!(typed, Ok(()));
        let until = Instant::now() + crate::pulse::ASK_AFTER + crate::pulse::INTERRUPTED;
        while Instant::now() < until + Duration::from_secs(1) {
            assert!(host.status().usable() && !host.status().interrupted);
            std::thread::sleep(Duration::from_millis(20));
        }
        full.store(false, Ordering::SeqCst);
        rec.wait_status(|s| s.interrupted);
        m.shutdown();
    }

    /// A computer whose version does not fit is shown as such. It is tried again by itself: once
    /// it is updated it is connected, and while it restarts it is no longer called unfit.
    #[test]
    fn a_daemon_of_another_protocol_is_incompatible_until_it_is_updated() {
        let peer = socket_peer(vec![greeting(2, 3), vec![], greeting(1, 1)], true);
        let rec = Recorder::new();
        let m = socket_manager(&peer, rec.clone());
        m.configure(vec![test_host("h_aaaaaaaa", "sock")]).unwrap();
        let s = rec.wait_status(|s| s.status == StatusKind::Incompatible);
        assert!(!s.usable());
        let s =
            rec.wait_status(|s| s.status == StatusKind::Incompatible && s.next_retry_at.is_some());
        assert!(s.incompatible_reason.is_some());
        let connected = rec.wait_status(|s| s.status == StatusKind::Connected);
        assert_eq!(connected.incompatible_reason, None);
        let all = rec.statuses();
        let fits = all.iter().position(|s| s.status == StatusKind::Connected);
        let restarts = all[..fits.unwrap()]
            .iter()
            .rfind(|s| s.last_error.is_some())
            .unwrap();
        assert_eq!(restarts.status, StatusKind::Reconnecting);
        assert_eq!(restarts.incompatible_reason, None);
        m.shutdown();
    }

    #[test]
    fn direct_host_reconnects_after_peer_hangup() {
        let peer = socket_peer(vec![greeting(1, 1)], true);
        let rec = Recorder::new();
        let m = socket_manager(&peer, rec.clone());
        m.configure(vec![test_host("h_aaaaaaaa", "sock")]).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let kinds: Vec<StatusKind> = rec.statuses().iter().map(|s| s.status).collect();
            let first = kinds.iter().position(|k| *k == StatusKind::Connected);
            let again = first.and_then(|i| {
                let r = kinds[i..]
                    .iter()
                    .position(|k| *k == StatusKind::Reconnecting)?;
                kinds[i + r..]
                    .iter()
                    .position(|k| *k == StatusKind::Connected)
            });
            if again.is_some() {
                break;
            }
            assert!(Instant::now() < deadline, "{kinds:?}");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(peer.accepts.load(Ordering::SeqCst) >= 2);
        m.shutdown();
    }

    fn local_host() -> HostConfig {
        test_host(crate::LOCAL_HOST_ID, "sock")
    }

    /// The Local Host is outside the configured list: `configure` neither lists nor stops it.
    #[test]
    fn local_host_survives_configure() {
        let peer = socket_peer(vec![greeting(1, 1)], false);
        let rec = Recorder::new();
        let m = socket_manager(&peer, rec.clone());
        m.set_local(local_host());
        rec.wait_status(|s| s.host == "local" && s.status == StatusKind::Connected);
        let local = m.host("local").unwrap();
        m.configure(vec![test_host("h_aaaaaaaa", "sock")]).unwrap();
        m.configure(vec![]).unwrap();
        assert!(Arc::ptr_eq(&local, &m.host("local").unwrap()));
        assert_eq!(local.status().status, StatusKind::Connected);
        // The frontend can never configure it.
        assert!(m.configure(vec![local_host()]).is_err());
        // Set once.
        m.set_local(test_host(crate::LOCAL_HOST_ID, "elsewhere"));
        assert_eq!(
            m.host("local")
                .unwrap()
                .saved_config()
                .expect("configured route")
                .ssh_target,
            "sock"
        );
        m.shutdown();
    }

    #[test]
    fn local_host_in_snapshot_and_lookup() {
        let peer = socket_peer(vec![greeting(1, 1)], false);
        let rec = Recorder::new();
        let m = socket_manager(&peer, rec.clone());
        assert!(m.host("local").is_none());
        m.configure(vec![test_host("h_aaaaaaaa", "sock")]).unwrap();
        m.set_local(local_host());
        let order: Vec<String> = m.snapshot().iter().map(|s| s.status.host.clone()).collect();
        assert_eq!(order, ["local", "h_aaaaaaaa"]);
        assert_eq!(m.host("local").unwrap().id(), "local");
        assert!(m.host("h_aaaaaaaa").is_some());
        m.kick_all();
        m.shutdown();
    }

    #[test]
    fn shutdown_stops_local() {
        let peer = socket_peer(vec![greeting(1, 1)], false);
        let rec = Recorder::new();
        let m = socket_manager(&peer, rec.clone());
        m.set_local(local_host());
        rec.wait_status(|s| s.host == "local" && s.status == StatusKind::Connected);
        let t0 = Instant::now();
        m.shutdown();
        assert!(t0.elapsed() < STOP_DEADLINE + Duration::from_millis(500));
        assert!(m.host("local").is_none());
        assert!(m.snapshot().is_empty());
        // Nothing starts it again.
        m.set_local(local_host());
        assert!(m.host("local").is_none());
    }

    /// A removal's lease counts from before the question and never outlasts the
    /// Daemon's deadline; an answer without one admits nothing.
    #[test]
    fn ring_admin_lease_is_bounded_by_the_deadline() {
        let asked = Instant::now();
        let far = asked + Duration::from_secs(60);
        let v = serde_json::json!({ "leaseMs": 1500 });
        assert_eq!(
            super::lease_end(asked, &v, far).unwrap(),
            asked + Duration::from_millis(1500)
        );
        let near = asked + Duration::from_millis(200);
        assert_eq!(super::lease_end(asked, &v, near).unwrap(), near);
        let e = super::lease_end(asked, &serde_json::Value::Null, far).unwrap_err();
        assert!(e.starts_with("expired"), "{e}");
    }
}
