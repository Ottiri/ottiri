//! Cryptographic unit/normal-owner-path fixtures, NOT public-workerd setup evidence.
use super::*;
use crate::server::{Config, Server};
use ottiri_hostlink::ring::companion_ipc::CompanionClient;
use ottiri_protocol::ring::companion::*;
use ottiri_protocol::ring::membership::*;
use ottiri_protocol::ring::{b64, testing, DeviceKeys, Member, Role, Roster, Signature, Signer};

struct Fixture {
    handle: ServerHandle,
    chain: RosterChain,
    desktop: DeviceKeys,
    daemon: Arc<DeviceKeys>,
    other: DeviceKeys,
    client: CompanionClient,
    profile: ottiri_profile::ProfilePaths,
    _root: tempfile::TempDir,
}
fn desktop_store(profile: &ottiri_profile::ProfilePaths) -> std::path::PathBuf {
    let store = profile.desktop_ring();
    crate::paths::ensure_private_dir(&store).unwrap();
    store
}
fn identity(keys: &DeviceKeys, name: &str) -> PublicIdentity {
    PublicIdentity {
        name: name.into(),
        sign_key: keys.sign_key(),
        noise_key: keys.noise_key(),
    }
}
fn complete_proofs(proposal: &Roster, keys: &[&DeviceKeys], pairing: bool) -> Roster {
    let context = if pairing {
        pairing_consent_context(proposal, &[42; 32]).unwrap()
    } else {
        local_consent_context(proposal).unwrap()
    };
    let message = consent_message(proposal, 1600, &context).unwrap();
    let proofs = keys
        .iter()
        .map(|k| ConsentProof {
            key: k.sign_key(),
            expires_at: 1600,
            context: context.clone(),
            signature: Signature::from_bytes(k.sign(&message).unwrap()),
        })
        .collect();
    let mut roster = proposal.clone();
    let mut membership = roster.membership.clone();
    match &mut membership.change {
        RosterChange::Genesis { proofs: p } | RosterChange::Enroll { proofs: p, .. } => *p = proofs,
        _ => panic!("fixture change"),
    }
    roster.membership = membership.clone();
    roster
}
impl Fixture {
    fn new(standalone: bool) -> Self {
        Self::with_hook(standalone, None)
    }
    fn with_hook(standalone: bool, hook: Option<crate::server::TestHook>) -> Self {
        Self::build(standalone, hook, None)
    }
    /// An unpaired Daemon with an unfinished standalone obligation (no accepted chain, not
    /// installed) whose code expires at `expires_at`.
    fn pending(expires_at: u64, hook: Option<crate::server::TestHook>) -> Self {
        Self::build(true, hook, Some(expires_at))
    }
    fn build(
        standalone: bool,
        hook: Option<crate::server::TestHook>,
        pending: Option<u64>,
    ) -> Self {
        let root = tempfile::Builder::new()
            .prefix("reconcile-")
            .tempdir()
            .unwrap();
        // The Host of a profile that was asked to join a Ring.
        let profile = ottiri_profile::prepare(&root.path().join("profile"))
            .unwrap()
            .paths()
            .clone();
        ottiri_profile::permit_enrollment(&profile, "ws://127.0.0.1:9").unwrap();
        let paths = crate::paths::resolve(&profile.home, None, None);
        let mut cfg = Config::new(profile.home.clone(), paths.clone());
        cfg.ring_backoff_unit = Duration::from_millis(10);
        cfg.test_hook = hook;
        let handle = Server::start(cfg).unwrap();
        handle.d.ring.identity().unwrap();
        let store = Store::new(paths.ring_dir.clone());
        let daemon = Arc::new(store.load_keys().unwrap().unwrap());
        let desktop = DeviceKeys::generate().unwrap();
        let other = DeviceKeys::generate().unwrap();
        let other_daemon = DeviceKeys::generate().unwrap();
        let genesis_daemon = if standalone {
            &other_daemon
        } else {
            daemon.as_ref()
        };
        let genesis = testing::genesis(
            "ws://127.0.0.1:9",
            1000,
            &[&[
                ("desktop", Role::Desktop, &desktop),
                ("daemon", Role::Daemon, genesis_daemon),
            ]],
        );
        let predecessor = RosterChain::from_chain(vec![genesis]).unwrap();
        let target = if standalone {
            JoinTarget::StandaloneDaemon {
                daemon: identity(&daemon, "standalone"),
            }
        } else {
            JoinTarget::Computer {
                desktop: identity(&other, "other"),
                daemon: identity(&other_daemon, "other-daemon"),
            }
        };
        let intent = AdoptionIntent {
            operation: b64::encode(&[2; 32]),
            expires_at: pending.unwrap_or(1600),
            target,
        };
        let mut proposal = predecessor.head().roster().clone();
        proposal.version += 1;
        proposal.prev = Some(predecessor.head().hash());
        proposal.issued_at = 1001;
        for (i, role) in intent.target.identities() {
            proposal
                .members
                .push(Member::new(&i.name, role, i.sign_key, i.noise_key, 1001));
        }
        let mut m = proposal.membership.clone();
        m.enrollments.push(Enrollment {
            id: intent.operation.clone(),
            kind: if standalone {
                EnrollmentKind::Daemon
            } else {
                EnrollmentKind::Computer
            },
            members: intent
                .target
                .identities()
                .iter()
                .map(|(i, _)| i.sign_key)
                .collect(),
            enrolled_at: 1001,
        });
        m.change = RosterChange::Enroll {
            enrollment_id: intent.operation.clone(),
            proofs: vec![],
        };
        proposal.membership = m.clone();
        let signers = if standalone {
            vec![daemon.as_ref()]
        } else {
            vec![&other, &other_daemon]
        };
        let signed = complete_proofs(&proposal, &signers, true)
            .sign(&desktop)
            .unwrap();
        let chain = predecessor.extended(&[signed]).unwrap().0;
        let tokens: Vec<String> = chain.versions().iter().map(|r| r.token().into()).collect();
        if pending.is_none() {
            handle.d.ring.join_for_test(&tokens).unwrap();
        }
        let client =
            CompanionClient::for_store(handle.companion_endpoint().unwrap().parent().unwrap())
                .unwrap();
        if standalone {
            let journal = StandaloneJournal {
                intent,
                proposal: CompanionProposal {
                    operation: b64::encode(&[2; 32]),
                    predecessor: predecessor
                        .versions()
                        .iter()
                        .map(|r| r.token().into())
                        .collect(),
                    proposal,
                    transcript: ConsentTranscript::Pairing {
                        final_noise_hash: b64::encode(&[42; 32]),
                    },
                },
                consent_may_have_left: true,
                accepted: if pending.is_some() { vec![] } else { tokens },
                installed: pending.is_none(),
            };
            if pending.is_none() {
                accepted_record(&store, &journal).unwrap();
            }
            write_private(
                &store.dir.join("standalone-adoption.json"),
                &serde_json::to_vec(&journal).unwrap(),
            )
            .unwrap();
        } else {
            let desktop_dir = desktop_store(&profile);
            let registered = CompanionProfile::for_stores(
                ottiri_platform::files::canonical(&desktop_dir)
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .into(),
                ottiri_platform::files::canonical(&store.dir)
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .into(),
                identity(&desktop, "desktop"),
                identity(&daemon, "daemon"),
                client.endpoint().to_str().unwrap().into(),
            );
            let proof =
                Signature::from_bytes(desktop.sign(&registration_message(&registered)).unwrap());
            client
                .request(CompanionRequest::Register {
                    profile: registered,
                    proof,
                })
                .unwrap();
        }
        Self {
            handle,
            chain,
            desktop,
            daemon,
            other,
            client,
            profile,
            _root: root,
        }
    }
    /// The chain in which the device `key` belongs to is removed.
    fn without(&self, key: ottiri_protocol::ring::SignKey) -> RosterChain {
        let head = self.chain.head();
        let own = head.roster().membership.unit_for(&key);
        let own = own.unwrap().members.contains(&self.desktop.sign_key());
        let signer = if own { &self.other } else { &self.desktop };
        remove_fixture(&self.chain, signer, key)
    }
    /// The Connector learns that `key`'s device was removed; the cached chain does not know.
    fn learn_removal(&self, key: ottiri_protocol::ring::SignKey) -> RosterChain {
        let newer = self.without(key);
        let ring = &self.handle.d.ring;
        ring.push_link().unwrap().0.set_chain(newer.clone());
        assert!(ring.trusted_chain().unwrap().member(&key).is_some());
        newer
    }
}
#[test]
fn membership_snapshot_exports_the_connectors_newer_chain() {
    let f = Fixture::new(false);
    let newer = f.learn_removal(f.daemon.sign_key());
    let CompanionResponse::MembershipSnapshot { rosters } = f
        .client
        .request(CompanionRequest::MembershipSnapshot)
        .unwrap()
    else {
        panic!("a snapshot")
    };
    assert_eq!(rosters, tokens(&newer));
}
#[test]
fn standalone_status_follows_the_connectors_newer_chain() {
    let f = Fixture::new(true);
    f.learn_removal(f.daemon.sign_key());
    assert_eq!(
        f.handle
            .standalone_adoption_status()
            .unwrap()
            .unwrap()
            .state,
        StandaloneRecoveryState::Terminal
    );
    assert_eq!(
        f.handle.reconcile_standalone_adoption().unwrap().state,
        StandaloneRecoveryState::Terminal
    );
}
fn tokens(chain: &RosterChain) -> Vec<String> {
    chain.versions().iter().map(|r| r.token().into()).collect()
}
fn enroll_fixture(
    chain: &RosterChain,
    signer: &DeviceKeys,
    target: JoinTarget,
    signers: &[&DeviceKeys],
    id: u8,
) -> RosterChain {
    let mut proposal = chain.head().roster().clone();
    proposal.version += 1;
    proposal.prev = Some(chain.head().hash());
    proposal.issued_at += 1;
    proposal.signed_by = signer.sign_key();
    for (i, role) in target.identities() {
        proposal.members.push(Member::new(
            &i.name,
            role,
            i.sign_key,
            i.noise_key,
            proposal.issued_at,
        ));
    }
    let mut m = proposal.membership.clone();
    m.enrollments.push(Enrollment {
        id: b64::encode(&[id; 32]),
        kind: if matches!(target, JoinTarget::Computer { .. }) {
            EnrollmentKind::Computer
        } else {
            EnrollmentKind::Daemon
        },
        members: target
            .identities()
            .iter()
            .map(|(i, _)| i.sign_key)
            .collect(),
        enrolled_at: proposal.issued_at,
    });
    m.change = RosterChange::Enroll {
        enrollment_id: b64::encode(&[id; 32]),
        proofs: vec![],
    };
    proposal.membership = m.clone();
    let signed = complete_proofs(&proposal, signers, true)
        .sign(signer)
        .unwrap();
    chain.extended(&[signed]).unwrap().0
}
fn remove_fixture(
    chain: &RosterChain,
    signer: &DeviceKeys,
    key: ottiri_protocol::ring::SignKey,
) -> RosterChain {
    let mut proposal = chain.head().roster().clone();
    proposal.version += 1;
    proposal.prev = Some(chain.head().hash());
    proposal.issued_at += 1;
    proposal.signed_by = signer.sign_key();
    let mut m = proposal.membership.clone();
    let unit = m.unit_for(&key).unwrap().clone();
    m.enrollments.retain(|u| u.id != unit.id);
    m.retired.push(unit.id.clone());
    m.change = RosterChange::Remove {
        enrollment_id: unit.id,
    };
    proposal
        .members
        .retain(|i| !unit.members.contains(&i.sign_key));
    proposal.membership = m.clone();
    chain.extended(&[proposal.sign(signer).unwrap()]).unwrap().0
}
fn set_journal(f: &Fixture, accepted: &RosterChain, installed: bool) -> StandaloneJournal {
    let store = Store::new(f.handle.d.cfg.paths.ring_dir.clone());
    let mut record = load_journal(&store).unwrap().unwrap();
    record.accepted = tokens(accepted);
    record.installed = installed;
    accepted_record(&store, &record).unwrap();
    let _lock = store.lock().unwrap();
    write_private(
        &store.dir.join("standalone-adoption.json"),
        &serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
    record
}
fn budget() -> ottiri_core::local_ipc::RequestBudget {
    ottiri_core::local_ipc::RequestBudget::for_operation(
        Instant::now() + Duration::from_secs(5),
        Arc::new(AtomicBool::new(false)),
    )
}
fn register_standalone_profile(f: &Fixture) {
    let store = Store::new(f.handle.d.cfg.paths.ring_dir.clone());
    let desktop_dir = desktop_store(&f.profile);
    let profile = CompanionProfile::for_stores(
        ottiri_platform::files::canonical(&desktop_dir)
            .unwrap()
            .to_str()
            .unwrap()
            .into(),
        ottiri_platform::files::canonical(&store.dir)
            .unwrap()
            .to_str()
            .unwrap()
            .into(),
        identity(&f.desktop, "desktop"),
        identity(&f.daemon, "daemon"),
        f.client.endpoint().to_str().unwrap().into(),
    );
    let proof = Signature::from_bytes(f.desktop.sign(&registration_message(&profile)).unwrap());
    f.client
        .request(CompanionRequest::Register { profile, proof })
        .unwrap();
}
#[test]
fn standalone_install_actual_registration_remains_excluded() {
    let f = Fixture::new(true);
    register_standalone_profile(&f);
    let store = Store::new(f.handle.d.cfg.paths.ring_dir.clone());
    let record = load_journal(&store).unwrap().unwrap();
    let policy = std::fs::read(store.dir.join("companion.json")).unwrap();
    let error = f
        .handle
        .d
        .ring
        .join_accepted_standalone(&record.accepted, &record.intent.operation, &budget())
        .unwrap_err();
    assert!(error.contains("registered counterpart"), "{error}");
    assert_eq!(
        std::fs::read(store.dir.join("companion.json")).unwrap(),
        policy
    );
}

#[test]
fn standalone_install_rejects_a_fork_before_any_store_write() {
    let f = Fixture::new(true);
    let extra = DeviceKeys::generate().unwrap();
    let fork = enroll_fixture(
        &f.chain,
        &f.desktop,
        JoinTarget::StandaloneDaemon {
            daemon: identity(&extra, "extra"),
        },
        &[&extra],
        4,
    );
    f.learn_removal(f.daemon.sign_key());
    let record = set_journal(&f, &fork, false);
    let file = f.handle.d.cfg.paths.ring_dir.join("roster.json");
    let before = std::fs::read(&file).unwrap();
    assert!(f
        .handle
        .d
        .ring
        .join_accepted_standalone(&record.accepted, &record.intent.operation, &budget())
        .is_err());
    assert_eq!(std::fs::read(&file).unwrap(), before);
}
fn final_receipt_sees_a_removal(was_installed: bool) {
    use std::sync::{mpsc, Mutex};
    let (at, reached) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let released = Mutex::new(released);
    let f = Fixture::with_hook(
        true,
        Some(crate::server::TestHook(Arc::new(move |_, point| {
            if point == crate::server::TestPoint::StandaloneInstalledBeforeJournal {
                at.send(()).unwrap();
                released
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap();
            }
            false
        }))),
    );
    let mut record = set_journal(&f, &f.chain, was_installed);
    let store = Store::new(f.handle.d.cfg.paths.ring_dir.clone());
    let before = std::fs::read(store.dir.join("standalone-adoption.json")).unwrap();
    let original_budget = budget();
    std::thread::scope(|scope| {
        let finish = scope.spawn(|| {
            f.handle.finish_standalone_reconciliation(
                &store,
                &mut record,
                &f.chain,
                &original_budget,
            )
        });
        reached.recv_timeout(Duration::from_secs(5)).unwrap();
        f.learn_removal(f.daemon.sign_key()); // no journal change
        release.send(()).unwrap();
        let result = finish.join().unwrap().unwrap();
        assert_eq!(
            result.state,
            StandaloneRecoveryState::Terminal,
            "the final receipt must use the newest chain"
        );
    });
    assert_eq!(
        std::fs::read(store.dir.join("standalone-adoption.json")).unwrap(),
        before,
        "nothing was marked installed"
    );
}
#[test]
fn standalone_final_receipt_refuses_a_removal_learned_after_install() {
    final_receipt_sees_a_removal(false);
}
#[test]
fn standalone_already_installed_result_sees_a_fresh_removal() {
    final_receipt_sees_a_removal(true);
}

#[test]
fn accepted_install_connector_admission_is_bounded_and_releases_owner_locks() {
    let f = Fixture::new(true);
    let record = set_journal(&f, &f.chain, false);
    let owner = f.handle.d.ring.push_link().unwrap().0;
    let until = Instant::now() + Duration::from_secs(5);
    let held = loop {
        assert!(Instant::now() < until);
        if let Some(guard) = owner.try_accepted_install() {
            break guard;
        }
        std::thread::yield_now();
    };
    let short = ottiri_core::local_ipc::RequestBudget::for_operation(
        Instant::now() + Duration::from_millis(30),
        Arc::new(AtomicBool::new(false)),
    );
    let file = f.handle.d.cfg.paths.ring_dir.join("roster.json");
    let before = std::fs::read(&file).unwrap();
    let error = f
        .handle
        .d
        .ring
        .join_accepted_standalone(&record.accepted, &record.intent.operation, &short)
        .unwrap_err();
    assert!(error.contains("deadline"), "{error}");
    assert_eq!(std::fs::read(&file).unwrap(), before);
    let query_budget = ottiri_core::local_ipc::RequestBudget::for_operation(
        Instant::now() + Duration::from_millis(30),
        Arc::new(AtomicBool::new(false)),
    );
    let query_error = f
        .handle
        .d
        .ring
        .with_effective_chain_until(&query_budget, |_| -> Result<(), String> {
            panic!("held Connector must not admit query closure")
        })
        .unwrap_err();
    assert!(query_error.contains("deadline"));
    drop(held);
    f.handle
        .d
        .ring
        .join_accepted_standalone(&record.accepted, &record.intent.operation, &budget())
        .unwrap();
}

#[test]
fn final_receipt_file_wait_linearizes_before_a_later_removal() {
    use std::sync::mpsc;
    let f = Fixture::new(true);
    let mut record = set_journal(&f, &f.chain, false);
    let store = Store::new(f.handle.d.cfg.paths.ring_dir.clone());
    let (guarded, at_guard) = mpsc::channel();
    let once = AtomicBool::new(false);
    f.handle.d.ring.set_effective_query_hook(Box::new(move || {
        if !once.swap(true, Ordering::SeqCst) {
            guarded.send(()).unwrap();
        }
    }));
    let file = store.lock().unwrap();
    let owner = f.handle.d.ring.push_link().unwrap().0;
    let removed = f.without(f.daemon.sign_key());
    let original_budget = budget();
    std::thread::scope(|scope| {
        let finish = scope.spawn(|| {
            f.handle.finish_standalone_reconciliation(
                &store,
                &mut record,
                &f.chain,
                &original_budget,
            )
        });
        at_guard.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(
            owner.try_chain().is_none(),
            "receipt retains the effective owner guard across its file wait"
        );
        let (queued, requested) = mpsc::channel();
        let learn = scope.spawn(move || {
            queued.send(()).unwrap();
            owner.set_chain(removed);
        });
        requested.recv_timeout(Duration::from_secs(5)).unwrap();
        drop(file);
        let result = finish.join().unwrap().unwrap();
        assert_eq!(
            result.state,
            StandaloneRecoveryState::Installed,
            "the later removal was not yet known at the guarded receipt point"
        );
        learn.join().unwrap();
    });
    assert!(
        load_journal(&store).unwrap().unwrap().installed,
        "retain the historical durable receipt"
    );
    assert_eq!(
        f.handle
            .standalone_adoption_status()
            .unwrap()
            .unwrap()
            .state,
        StandaloneRecoveryState::Terminal,
        "the next status sees the removal"
    );
}

fn ordered_enroll_then_removal_fixture() -> (Fixture, RosterChain, RosterChain) {
    let mut f = Fixture::new(true);
    let c_daemon = DeviceKeys::generate().unwrap();
    f.chain = enroll_fixture(
        &f.chain,
        &f.desktop,
        JoinTarget::Computer {
            desktop: identity(&f.other, "C-desktop"),
            daemon: identity(&c_daemon, "C-daemon"),
        },
        &[&f.other, &c_daemon],
        3,
    );
    f.handle.d.ring.join_for_test(&tokens(&f.chain)).unwrap();
    let fresh = DeviceKeys::generate().unwrap();
    // B is authorized at H and legitimately signs this Enroll at H+1.
    let enrolled = enroll_fixture(
        &f.chain,
        &f.desktop,
        JoinTarget::StandaloneDaemon {
            daemon: identity(&fresh, "new-daemon"),
        },
        &[&fresh],
        4,
    );
    let accepted = remove_fixture(&enrolled, &f.other, f.desktop.sign_key());
    assert!(accepted.member(&f.desktop.sign_key()).is_none());
    assert!(f
        .handle
        .d
        .ring
        .push_link()
        .unwrap()
        .0
        .chain()
        .member(&f.desktop.sign_key())
        .is_some());
    (f, enrolled, accepted)
}
fn assert_removal_adopted(f: &Fixture, accepted: &RosterChain) {
    let cached = f.handle.d.ring.trusted_chain().unwrap();
    let owner = f.handle.d.ring.push_link().unwrap().0;
    assert_eq!(cached.head(), accepted.head());
    assert_eq!(owner.chain().head(), accepted.head());
    assert!(cached.member(&f.desktop.sign_key()).is_none());
    assert!(owner.chain().member(&f.desktop.sign_key()).is_none());
    assert_eq!(
        Store::new(f.handle.d.cfg.paths.ring_dir.clone())
            .read_chain()
            .unwrap()
            .unwrap()
            .head(),
        accepted.head()
    );
}
#[test]
fn candidate_enroll_then_removal_of_its_signer_is_adopted() {
    let (f, _, accepted) = ordered_enroll_then_removal_fixture();
    let result = f.handle.d.ring.join_for_test(&tokens(&accepted));
    assert!(
        result.is_ok(),
        "a valid ordered removal must apply: {result:?}"
    );
    assert_removal_adopted(&f, &accepted);
}
#[test]
fn durable_suffix_enroll_then_removal_of_its_signer_is_adopted() {
    let (f, enrolled, accepted) = ordered_enroll_then_removal_fixture();
    let store = Store::new(f.handle.d.cfg.paths.ring_dir.clone());
    {
        let _lock = store.lock().unwrap();
        store.write_chain(&accepted).unwrap();
    }
    let result = f.handle.d.ring.join_for_test(&tokens(&enrolled));
    assert!(
        result.is_ok(),
        "a valid ordered durable removal must apply: {result:?}"
    );
    assert_removal_adopted(&f, &accepted);
}
fn cancellation_during_roster_write_enforces_trusted_removal(write_error: bool) {
    let armed = Arc::new(AtomicBool::new(false));
    let cancel = Arc::new(AtomicBool::new(false));
    let hit = Arc::new(AtomicBool::new(false));
    let (a, c, h) = (armed.clone(), cancel.clone(), hit.clone());
    let mut f = Fixture::with_hook(
        true,
        Some(crate::server::TestHook(Arc::new(move |_, point| {
            if point == crate::server::TestPoint::RingRosterTempSynced && a.load(Ordering::Acquire)
            {
                h.store(true, Ordering::Release);
                c.store(true, Ordering::Release);
                return write_error;
            }
            false
        }))),
    );
    // A genuinely unregistered standalone member may follow same-Ring Host updates;
    // no registration or admission fence is removed for this unit control.
    let c_daemon = DeviceKeys::generate().unwrap();
    f.chain = enroll_fixture(
        &f.chain,
        &f.desktop,
        JoinTarget::Computer {
            desktop: identity(&f.other, "C-desktop"),
            daemon: identity(&c_daemon, "C-daemon"),
        },
        &[&f.other, &c_daemon],
        3,
    );
    f.handle.d.ring.join_for_test(&tokens(&f.chain)).unwrap();
    let store = Store::new(f.handle.d.cfg.paths.ring_dir.clone());
    let removal = remove_fixture(&f.chain, &f.desktop, f.other.sign_key());
    let original = std::fs::read(store.dir.join("roster.json")).unwrap();
    let journal_path = store.dir.join("standalone-adoption.json");
    let original_journal = std::fs::read(&journal_path).unwrap();
    armed.store(true, Ordering::Release);
    let b = ottiri_core::local_ipc::RequestBudget::for_operation(
        Instant::now() + Duration::from_secs(5),
        cancel,
    );
    let error = f
        .handle
        .d
        .ring
        .join_for_test_until(&tokens(&removal), &b)
        .unwrap_err();
    assert!(
        error.contains(if write_error {
            "could not be saved"
        } else {
            "counterpart endpoint is stopping"
        }),
        "{error}"
    );
    assert_eq!(
        std::fs::read(&journal_path).unwrap(),
        original_journal,
        "an error must not create or change the durable Installed receipt"
    );
    assert!(
        hit.load(Ordering::Acquire),
        "must cross actual temp write+sync"
    );
    assert_eq!(
        f.handle.d.ring.trusted_chain().unwrap().head(),
        removal.head(),
        "cancel after settlement cannot abandon effective enforcement"
    );
    let owner = f.handle.d.ring.push_link().unwrap().0;
    assert!(owner.chain().member(&f.other.sign_key()).is_none());
    if write_error {
        assert_eq!(
            std::fs::read(store.dir.join("roster.json")).unwrap(),
            original
        );
    } else {
        assert_eq!(store.read_chain().unwrap().unwrap().head(), removal.head());
    }
}
#[test]
fn cancelled_after_roster_sync_still_applies_durable_removal() {
    cancellation_during_roster_write_enforces_trusted_removal(false);
}
#[test]
fn cancelled_after_roster_sync_still_applies_unsaved_trusted_removal() {
    cancellation_during_roster_write_enforces_trusted_removal(true);
}

// Cryptographic units: only the verified snapshot read is substituted. The actual
// reconciliation budget, journal, accepted installation and final reporting run below.
fn standalone_recovery_replays_an_ordered_removal(was_installed: bool) {
    let (f, _, accepted) = ordered_enroll_then_removal_fixture();
    let store = Store::new(f.handle.d.cfg.paths.ring_dir.clone());
    let mut original = load_journal(&store).unwrap().unwrap();
    original.accepted = tokens(&f.chain);
    original.installed = was_installed;
    if was_installed {
        // Another process already settled the removal on disk, but the running owner
        // and historical Installed receipt still describe the older authority.
        let _lock = store.lock().unwrap();
        store.write_chain(&accepted).unwrap();
    }
    write_private(
        &store.dir.join("standalone-adoption.json"),
        &serde_json::to_vec(&original).unwrap(),
    )
    .unwrap();
    let result = f
        .handle
        .reconcile_standalone_adoption_with(|record, keys, pin| {
            assert_eq!(record.accepted, original.accepted);
            assert_eq!(keys.sign_key(), f.daemon.sign_key());
            assert_eq!(f.chain.get(pin.version).unwrap().hash(), pin.hash);
            assert_eq!(
                f.handle.d.ring.push_link().unwrap().0.chain().head(),
                f.chain.head()
            );
            let _lock = store.lock().unwrap(); // no file lock across the snapshot read
            Ok(accepted.clone())
        })
        .expect("a later removal must not forbid its earlier authorized signer");
    assert_eq!(result.state, StandaloneRecoveryState::Installed);
    assert_removal_adopted(&f, &accepted);
    let final_record = load_journal(&store).unwrap().unwrap();
    assert!(final_record.installed);
    assert_eq!(final_record.accepted, tokens(&accepted));
    assert_eq!(final_record.intent, original.intent);
}
#[test]
fn standalone_observed_recovery_replays_a_removal_after_the_authorized_enroll() {
    standalone_recovery_replays_an_ordered_removal(false);
}
#[test]
fn standalone_installed_recovery_still_adopts_a_newly_observed_removal() {
    standalone_recovery_replays_an_ordered_removal(true);
}
#[test]
fn standalone_final_receipt_replays_a_removal_before_checking_durable_installation() {
    let (f, _, accepted) = ordered_enroll_then_removal_fixture();
    let store = Store::new(f.handle.d.cfg.paths.ring_dir.clone());
    let mut record = load_journal(&store).unwrap().unwrap();
    record.accepted = tokens(&accepted);
    let bytes = serde_json::to_vec(&record).unwrap();
    write_private(&store.dir.join("standalone-adoption.json"), &bytes).unwrap();
    let budget = ottiri_core::local_ipc::RequestBudget::for_operation(
        Instant::now() + Duration::from_secs(5),
        Arc::new(AtomicBool::new(false)),
    );
    let error = f
        .handle
        .finish_standalone_reconciliation(&store, &mut record, &accepted, &budget)
        .unwrap_err();
    assert!(error.contains("not durably installed"), "{error}");
    assert_eq!(
        std::fs::read(store.dir.join("standalone-adoption.json")).unwrap(),
        bytes
    );
    assert_eq!(
        f.handle.d.ring.push_link().unwrap().0.chain().head(),
        f.chain.head()
    );
}

/// Actual production in-process driver install continuation; network/word/consent steps
/// are not exercised here. Signed effective evidence uses the existing observer seam.
#[test]
fn in_process_standalone_driver_finalization_refuses_terminal_after_install() {
    use std::sync::{mpsc, Mutex};
    let (at, reached) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let released = Mutex::new(released);
    let f = Fixture::with_hook(
        true,
        Some(crate::server::TestHook(Arc::new(move |_, point| {
            if point == crate::server::TestPoint::StandaloneInstalledBeforeJournal {
                at.send(()).unwrap();
                released
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap();
            }
            false
        }))),
    );
    let record = set_journal(&f, &f.chain, false);
    let store = Store::new(f.handle.d.cfg.paths.ring_dir.clone());
    let before = std::fs::read(store.dir.join("standalone-adoption.json")).unwrap();
    let roster = std::fs::read(store.dir.join("roster.json")).unwrap();
    let driver = StandaloneDriver {
        store,
        owner: StandaloneOwner::Runtime(&f.handle.d.ring),
        exiting: Some(&f.handle.d.exiting),
    };
    std::thread::scope(|scope| {
        let install =
            scope.spawn(|| driver.install(&record.accepted, &record.intent.operation, &budget()));
        reached.recv_timeout(Duration::from_secs(5)).unwrap();
        f.learn_removal(f.daemon.sign_key());
        release.send(()).unwrap();
        assert!(install.join().unwrap().unwrap_err().contains("terminal"));
    });
    assert_eq!(
        std::fs::read(driver.store.dir.join("standalone-adoption.json")).unwrap(),
        before
    );
    assert_eq!(
        std::fs::read(driver.store.dir.join("roster.json")).unwrap(),
        roster
    );
}

fn unix_now() -> u64 {
    super::now()
}
/// Defers the Fixture Daemon's own maintenance thread, so only the test's calls act.
fn defer_background_maintenance() -> Option<crate::server::TestHook> {
    Some(crate::server::TestHook(Arc::new(|_, point| {
        point == crate::server::TestPoint::StandaloneMaintenanceActs
            && std::thread::current().name() == Some("ring-maintenance")
    })))
}
fn journal_bytes(f: &Fixture) -> Vec<u8> {
    std::fs::read(
        f.handle
            .d
            .cfg
            .paths
            .ring_dir
            .join("standalone-adoption.json"),
    )
    .unwrap()
}
/// One maintenance step whose reconcile observes through `observe` (no Relay). A brief
/// probe of the deferred background thread can collide with the test's own; such a
/// `PENDING` is retried a few times, never counted as a result.
fn maintain(
    f: &Fixture,
    observe: impl Fn(&StandaloneJournal) -> Result<RosterChain, String>,
) -> Result<bool, String> {
    let handle = Standalone { d: &f.handle.d };
    for _ in 0..20 {
        let result = crate::server::ring::maintain_standalone_with(&handle, || {
            handle.reconcile_standalone_adoption_with(|record, _, _| observe(record))
        });
        match result {
            Err(e) if e == crate::server::ring::STANDALONE_PENDING => {
                std::thread::sleep(Duration::from_millis(20))
            }
            other => return other,
        }
    }
    Err(crate::server::ring::STANDALONE_PENDING.into())
}

#[test]
fn offer_probe_sees_holder_in_same_process_and_other_fd() {
    let f = Fixture::pending(unix_now() + 300, defer_background_maintenance());
    let store = Store::new(f.handle.d.cfg.paths.ring_dir.clone());
    // The command's reservation (it refuses while the journal is unresolved, so take the
    // raw lease the same way: another open file description in this process).
    let held = store.offer_lock_for_test().unwrap();
    assert!(
        store.try_offer_lock().unwrap().is_none(),
        "flock: a second open in the same process must conflict (the Runtime route)"
    );
    drop(held);
    let until = Instant::now() + Duration::from_secs(5);
    let free = loop {
        if let Some(guard) = store.try_offer_lock().unwrap() {
            break guard;
        }
        assert!(Instant::now() < until, "the released lock stays held");
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(store.try_offer_lock().unwrap().is_none());
    drop(free);
}

#[test]
fn maintain_pending_while_offer_held_then_acts_at_once() {
    use std::sync::atomic::AtomicUsize;
    let f = Fixture::pending(unix_now() + 300, defer_background_maintenance());
    let store = Store::new(f.handle.d.cfg.paths.ring_dir.clone());
    let calls = AtomicUsize::new(0);
    let before = journal_bytes(&f);
    let held = store.offer_lock_for_test().unwrap();
    let handle = Standalone { d: &f.handle.d };
    let result = crate::server::ring::maintain_standalone_with(&handle, || {
        handle.reconcile_standalone_adoption_with(|_, _, _| {
            calls.fetch_add(1, Ordering::SeqCst);
            Err("reconciliation_required: connection closed".into())
        })
    });
    assert_eq!(
        result.unwrap_err(),
        crate::server::ring::STANDALONE_PENDING,
        "a live command owns its unexpired obligation"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(journal_bytes(&f), before);
    drop(held);
    // The command exited: the very next step acts, long before the code expires.
    let result = maintain(&f, |_| {
        calls.fetch_add(1, Ordering::SeqCst);
        Err("reconciliation_required: connection closed".into())
    });
    assert!(result.is_err());
    assert_ne!(result.unwrap_err(), crate::server::ring::STANDALONE_PENDING);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(journal_bytes(&f), before);
}

#[test]
fn not_member_before_expiry_never_abandons() {
    let ring_dir = |f: &Fixture| f.handle.d.cfg.paths.ring_dir.clone();
    let abandoned = |f: &Fixture| {
        std::fs::read_dir(ring_dir(f))
            .unwrap()
            .filter_map(|e| e.ok())
            .any(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("standalone-adoption.json.abandoned-")
            })
    };
    for refusal in ["not_member", "no_roster"] {
        let f = Fixture::pending(unix_now() + 300, defer_background_maintenance());
        let before = journal_bytes(&f);
        let result = maintain(&f, |_| {
            Err(format!("reconciliation_required: relay refused: {refusal}"))
        });
        assert_eq!(
            result.unwrap_err(),
            crate::server::ring::STANDALONE_NOT_YET,
            "{refusal}"
        );
        assert_eq!(journal_bytes(&f), before, "{refusal}");
        assert!(!abandoned(&f), "{refusal}");
    }
    // The existing rule after expiry: not a member once the code expired ends it.
    let f = Fixture::pending(unix_now() - 1, defer_background_maintenance());
    let result = maintain(&f, |_| {
        Err("reconciliation_required: relay refused: not_member".into())
    });
    assert_eq!(result, Ok(true));
    assert!(!ring_dir(&f).join("standalone-adoption.json").exists());
    assert!(abandoned(&f));
}

#[test]
fn reconcile_uses_shared_observation_pin() {
    let f = Fixture::pending(unix_now() + 300, defer_background_maintenance());
    let store = Store::new(f.handle.d.cfg.paths.ring_dir.clone());
    let record = load_journal(&store).unwrap().unwrap();
    let predecessor = recorded_predecessor(&store, &record).unwrap();
    let expected = ChainPin {
        version: predecessor.head().version(),
        hash: predecessor.head().hash(),
    };
    let pin = standalone_pin(&store, &record).unwrap();
    assert_eq!(
        (pin.version, pin.hash.clone()),
        (expected.version, expected.hash.clone())
    );
    let seen = std::sync::Mutex::new(None);
    let _ = f.handle.reconcile_standalone_adoption_with(|_, keys, pin| {
        assert_eq!(keys.sign_key(), f.daemon.sign_key());
        *seen.lock().unwrap() = Some((pin.version, pin.hash.clone()));
        Err("reconciliation_required: observed".into())
    });
    assert_eq!(
        seen.into_inner().unwrap(),
        Some((expected.version, expected.hash))
    );
}

/// The command's post-consent observation on this Fixture's (unpaired, in-process) Daemon.
/// Its Relay (`ws://127.0.0.1:9`) refuses every connection, so nothing is ever accepted.
fn observe_after(
    f: &Fixture,
    until: Instant,
    cancel: &Arc<AtomicBool>,
    error: PairError,
    refusal_window: Duration,
) -> (Result<RosterChain, StandaloneCommandError>, Duration) {
    let store = Store::new(f.handle.d.cfg.paths.ring_dir.clone());
    let record = load_journal(&store).unwrap().unwrap();
    let keys = Arc::new(store.load_keys().unwrap().unwrap());
    let driver = StandaloneDriver {
        store,
        owner: StandaloneOwner::Runtime(&f.handle.d.ring),
        exiting: None,
    };
    let started = Instant::now();
    let result =
        driver.observe_after_consent(&record, &keys, until, cancel, &error, refusal_window, || {});
    (result, started.elapsed())
}
fn refused() -> PairError {
    PairError::Refused(ottiri_protocol::ring::pairing::PairRefusal::NotCommitted)
}

#[test]
fn typed_refusal_with_lifetime_left_ends_declined_after_its_window() {
    let f = Fixture::pending(unix_now() + 300, defer_background_maintenance());
    let cancel = Arc::new(AtomicBool::new(false));
    let (result, elapsed) = observe_after(
        &f,
        Instant::now() + Duration::from_secs(60),
        &cancel,
        refused(),
        Duration::from_millis(800),
    );
    assert!(
        matches!(&result, Err(StandaloneCommandError::Failed(m)) if m.contains("refused")),
        "declined: {result:?}"
    );
    assert!(
        elapsed >= Duration::from_millis(800) && elapsed < Duration::from_secs(5),
        "bounded by the refusal window: {elapsed:?}"
    );
}

#[test]
fn typed_refusal_near_expiry_ends_declined_at_the_deadline() {
    let f = Fixture::pending(unix_now() + 300, defer_background_maintenance());
    let cancel = Arc::new(AtomicBool::new(false));
    let (result, elapsed) = observe_after(
        &f,
        Instant::now() + Duration::from_millis(800),
        &cancel,
        refused(),
        OBSERVE_AFTER_REFUSAL,
    );
    assert!(
        matches!(&result, Err(StandaloneCommandError::Failed(m)) if m.contains("refused")),
        "declined, not unfinished, when the deadline ends the window: {result:?}"
    );
    assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
    // Already past the deadline when the refusal arrives: still declined.
    let (result, _) = observe_after(
        &f,
        Instant::now(),
        &cancel,
        refused(),
        OBSERVE_AFTER_REFUSAL,
    );
    assert!(
        matches!(result, Err(StandaloneCommandError::Failed(_))),
        "{result:?}"
    );
    // Not a refusal: the deadline leaves it unfinished.
    let (result, _) = observe_after(
        &f,
        Instant::now() + Duration::from_millis(300),
        &cancel,
        PairError::Relay("connection closed".into()),
        OBSERVE_AFTER_REFUSAL,
    );
    assert!(
        matches!(result, Err(StandaloneCommandError::Unfinished { .. })),
        "{result:?}"
    );
}

#[test]
fn ctrl_c_during_a_refusal_window_stays_cancelled() {
    let f = Fixture::pending(unix_now() + 300, defer_background_maintenance());
    let cancel = Arc::new(AtomicBool::new(false));
    let (result, elapsed) = std::thread::scope(|scope| {
        let setter = cancel.clone();
        scope.spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            setter.store(true, Ordering::Release);
        });
        observe_after(
            &f,
            Instant::now() + Duration::from_secs(60),
            &cancel,
            refused(),
            OBSERVE_AFTER_REFUSAL,
        )
    });
    assert!(
        matches!(result, Err(StandaloneCommandError::Unfinished { .. })),
        "{result:?}"
    );
    // Windows takes 2 s to say that nothing listens at an address of this computer.
    assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
}
