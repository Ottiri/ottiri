//! Protected counterpart ingress, separate from Host/Relay/Mobile protocols. Registration
//! survives endpoint/process loss. Only this Daemon's store and keys are ever written here.
use super::registry::Daemon;
use super::ring::{read_private, write_private, PrivateRingFile, Store};
use ottiri_protocol::ring::companion::*;
use ottiri_protocol::ring::pairing::adoption::PublicIdentity;
use ottiri_protocol::ring::{verify, DeviceKeys, RosterChain};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
pub(super) fn load(store: &Store) -> Result<Option<CompanionPolicy>, String> {
    read_private(
        &store.dir.join("companion.json"),
        PrivateRingFile::CompanionPolicy,
    )
    .map_err(|e| e.to_string())?
    .map(|bytes| {
        serde_json::from_slice(&bytes)
            .map_err(|e| format!("unreadable companion registration: {e}"))
    })
    .transpose()
}
pub(super) fn save(store: &Store, policy: &CompanionPolicy) -> Result<(), String> {
    write_private(
        &store.dir.join("companion.json"),
        &serde_json::to_vec(policy).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())
}
pub(super) fn trusted(store: &Store) -> Result<Option<RosterChain>, String> {
    let chain = store.read_chain()?;
    if chain.is_none()
        && std::fs::read_dir(&store.dir)
            .map_err(|e| e.to_string())?
            .filter_map(Result::ok)
            .any(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("roster.json.bad-")
            })
    {
        return Err("retained roster requires explicit recovery, not genesis".into());
    }
    Ok(chain)
}
fn validate_profile(
    store: &Store,
    profile: &CompanionProfile,
    keys: &DeviceKeys,
) -> Result<(), String> {
    profile.validate()?;
    let daemon_dir =
        ottiri_core::local_ipc::canonical_store(&store.dir).map_err(|e| e.to_string())?;
    if Path::new(&profile.daemon_store) != daemon_dir
        || Path::new(&profile.endpoint)
            != ottiri_core::local_ipc::companion_endpoint(&daemon_dir).map_err(|e| e.to_string())?
        || profile.daemon.sign_key != keys.sign_key()
        || profile.daemon.noise_key != keys.noise_key()
    {
        return Err("companion Daemon/profile/endpoint association mismatch".into());
    }
    ottiri_core::local_ipc::private_dir(Path::new(&profile.desktop_store))
        .map_err(|e| e.to_string())?;
    if profile.desktop_store == profile.daemon_store {
        return Err("counterpart stores must be distinct".into());
    }
    Ok(())
}
/// A Daemon sets its membership aside only while no counterpart or standalone operation is
/// open (the caller defers and retries).
pub(super) fn idle_for_set_aside(store: &Store, keys: &DeviceKeys) -> Result<(), String> {
    if let Some(policy) = load(store)? {
        validate_profile(store, policy.profile(), keys)?;
        if !policy.idle() {
            return Err("busy: a counterpart operation is still open".into());
        }
    }
    // A standalone pair command whose consent may have left and that never finished
    // installing is still open; an installed one (also one removed since) has ended.
    if super::standalone_journal::load_journal(store)?.is_some_and(|r| !r.installed) {
        return Err("busy: a standalone pairing is still unresolved".into());
    }
    Ok(())
}
/// Before the roster goes: a replayed accepted install of the departed Ring must find no
/// operation, also after a restart.
pub(super) fn retire_for_set_aside(store: &Store) -> Result<(), String> {
    if let Some(mut policy) = load(store)? {
        policy.reset();
        save(store, &policy)?;
    }
    Ok(())
}
pub(super) fn validate_install_locked(
    store: &Store,
    operation: &str,
    chain: &RosterChain,
) -> Result<(), String> {
    let mut policy = load(store)?.ok_or("companion is not registered")?;
    let keys = store.load_keys()?.ok_or("retained Daemon keys missing")?;
    validate_profile(store, policy.profile(), &keys)?;
    policy.accept_chain(operation, chain, trusted(store)?.as_ref())?;
    Ok(())
}
/// A profile's Host forms a Computer only with the Desktop store of that same profile,
/// and only after the user asked for a Ring there.
fn admit_profile(store: &Store, request: &CompanionRequest) -> Result<(), String> {
    const REFUSED: &str = "pair_required: this profile was not asked to join a Ring";
    // PROFILE/home/.ottiri/daemon/ring
    let dir = store.dir.canonicalize().map_err(|e| e.to_string())?;
    let root = dir.ancestors().nth(4).ok_or(REFUSED)?;
    let paths = ottiri_profile::inspect(root).map_err(|e| e.to_string())?;
    if !ottiri_profile::enrollment_permitted(&paths).map_err(|e| e.to_string())? {
        return Err(REFUSED.into());
    }
    match request {
        CompanionRequest::Descriptor => Ok(()),
        CompanionRequest::Register { profile, .. }
            if Path::new(&profile.desktop_store) == paths.desktop_ring() =>
        {
            Ok(())
        }
        _ => Err("desktop_refused: this Host belongs to its profile's Desktop".into()),
    }
}
/// Identity and registration. The caller holds ring.lock.
fn registration_locked(
    store: &Store,
    request: CompanionRequest,
    budget: &ottiri_core::local_ipc::RequestBudget,
) -> Result<CompanionResponse, String> {
    budget.check().map_err(|e| e.to_string())?;
    admit_profile(store, &request)?;
    if matches!(request, CompanionRequest::Descriptor) {
        trusted(store)?;
        let existing = load(store)?;
        budget.check().map_err(|e| e.to_string())?;
        let keys = match existing.as_ref() {
            Some(_) => store
                .load_keys()?
                .ok_or("registered counterpart has lost its retained keys")?,
            None => store.keys_locked()?,
        };
        if let Some(policy) = &existing {
            validate_profile(store, policy.profile(), &keys)?;
        }
        return Ok(CompanionResponse::Identity {
            identity: PublicIdentity {
                sign_key: keys.sign_key(),
                noise_key: keys.noise_key(),
                name: super::ring::host_name(),
            },
            profile: existing.map(|policy| policy.profile().clone()),
        });
    }
    let keys = store
        .load_keys()?
        .ok_or("request counterpart Descriptor before registration")?;
    let policy = load(store)?;
    if let CompanionRequest::Register { profile, proof } = request {
        validate_profile(store, &profile, &keys)?;
        if !verify(
            &profile.desktop.sign_key,
            &registration_message(&profile),
            &proof,
        ) {
            return Err("companion registration possession proof refused".into());
        }
        let replaceable = |existing: &CompanionPolicy| -> Result<bool, String> {
            // A registration whose Desktop is not a current member (it set its identity
            // aside, or was never paired) and that has no open operation is replaced by
            // a new identity of a Desktop. A current member's registration never is.
            let desktop = existing.profile().desktop.sign_key;
            let member = trusted(store)?.is_some_and(|c| c.member(&desktop).is_some());
            Ok(!member && existing.idle_or_expired(now()))
        };
        let replace = match &policy {
            Some(existing) if existing.profile() != &profile => {
                if !replaceable(existing)? {
                    return Err(
                        "conflicting companion registration; no downgrade or replacement".into(),
                    );
                }
                true
            }
            _ => false,
        };
        if replace {
            super::standalone_journal::refuse_unresolved_standalone(store)?;
            let registered = CompanionPolicy::new(profile.clone())?;
            budget.check().map_err(|e| e.to_string())?;
            save(store, &registered)?;
        } else if policy.is_none() {
            let _offer = store.registration_admission()?;
            super::standalone_journal::refuse_unresolved_standalone(store)?;
            let registered = CompanionPolicy::new(profile.clone())?;
            budget.check().map_err(|e| e.to_string())?;
            save(store, &registered)?;
        }
        sync_store_dir(&store.dir)?;
        return Ok(CompanionResponse::Descriptor {
            profile: Some(profile),
        });
    }
    Err("invalid counterpart operation".into())
}
/// Persist a directory entry change.
fn sync_store_dir(dir: &Path) -> Result<(), String> {
    std::fs::File::open(dir)
        .and_then(|f| f.sync_all())
        .map_err(|e| e.to_string())
}
fn dispatch(
    daemon: &Arc<Daemon>,
    request: CompanionRequest,
    budget: &ottiri_core::local_ipc::RequestBudget,
) -> Result<CompanionResponse, String> {
    let _operation = daemon.store_admission.admit()?;
    budget.check().map_err(|e| e.to_string())?;
    if daemon.exiting.load(Ordering::Acquire) || daemon.stopping.load(Ordering::Acquire) {
        return Err("Daemon is stopping; registration retained".into());
    }
    if let Some(hook) = &daemon.cfg.test_hook {
        (hook.0)(
            uuid::Uuid::nil(),
            super::TestPoint::CompanionRequestAdmitted,
        );
    }
    budget.check().map_err(|e| e.to_string())?;
    let store = Store::new(daemon.cfg.paths.ring_dir.clone());
    if matches!(
        request,
        CompanionRequest::Descriptor | CompanionRequest::Register { .. }
    ) {
        let _lock = store.lock_until(budget)?;
        return registration_locked(&store, request, budget);
    }
    if matches!(request, CompanionRequest::StandaloneCommandReady) {
        return daemon
            .ring
            .standalone_transaction(budget, |_| Ok(CompanionResponse::StandaloneCommandReady));
    }
    if let CompanionRequest::PrepareStandaloneCommand { intent, proposal } = request {
        let operation = intent.operation.clone();
        if let Some(hook) = &daemon.cfg.test_hook {
            (hook.0)(
                uuid::Uuid::nil(),
                super::TestPoint::StandaloneCommandBeforePrepare,
            );
        }
        super::adoption::prepare_standalone_command(&daemon.ring, intent, *proposal, budget)?;
        if let Some(hook) = &daemon.cfg.test_hook {
            (hook.0)(
                uuid::Uuid::nil(),
                super::TestPoint::StandaloneCommandPreparedBeforeReply,
            );
        }
        return Ok(CompanionResponse::StandalonePrepared { operation });
    }
    if matches!(request, CompanionRequest::PairDriverReady) {
        // No Descriptor fallback: readiness must not create keys or mutate registration.
        return daemon.ring.with_effective_chain_until(budget, |_| {
            let _lock = store.lock_until(budget)?;
            let policy = load(&store)?.ok_or("registered counterpart not ready")?;
            let keys = store.load_keys()?.ok_or("registered Daemon keys missing")?;
            validate_profile(&store, policy.profile(), &keys)?;
            Ok(CompanionResponse::Descriptor {
                profile: Some(policy.profile().clone()),
            })
        });
    }
    if matches!(request, CompanionRequest::MembershipSnapshot) {
        return daemon.ring.with_effective_chain_until(budget, |live| {
            let _lock = store.lock_until(budget)?;
            let policy = load(&store)?.ok_or("companion is not registered")?;
            let keys = store.load_keys()?.ok_or("retained Daemon keys missing")?;
            validate_profile(&store, policy.profile(), &keys)?;
            let durable = trusted(&store)?;
            let chain = match (live.as_ref(), durable) {
                (Some(live), Some(durable)) => {
                    durable
                        .extended(live.versions())
                        .map_err(|e| e.to_string())?
                        .0
                }
                (None, None) => {
                    return Ok(CompanionResponse::MembershipSnapshot { rosters: vec![] })
                }
                // A failed roster write can leave verified accepted membership in force.
                // Export evidence, not a durable receipt, so recovery may retry that write.
                (Some(live), None) => live.clone(),
                (None, Some(durable)) => durable,
            };
            Ok(CompanionResponse::MembershipSnapshot {
                rosters: chain.versions().iter().map(|r| r.token().into()).collect(),
            })
        });
    }
    if let CompanionRequest::LeaveRemoved { rosters } = request {
        let evidence = if rosters.is_empty() {
            None
        } else {
            Some(RosterChain::from_tokens(&rosters).map_err(|e| e.to_string())?)
        };
        daemon.ring.set_aside(
            budget,
            evidence.as_ref(),
            idle_for_set_aside,
            retire_for_set_aside,
        )?;
        return Ok(CompanionResponse::Left);
    }
    if let CompanionRequest::AbandonExpired { operation, rosters } = request {
        let evidence = if rosters.is_empty() {
            None
        } else {
            Some(RosterChain::from_tokens(&rosters).map_err(|e| e.to_string())?)
        };
        {
            let _lock = store.lock_until(budget)?;
            // No registration (set aside meanwhile): nothing of the operation is left.
            let mut policy = load(&store)?.ok_or("unknown: companion is not registered")?;
            let keys = store
                .load_keys()?
                .ok_or("unknown: retained Daemon keys missing")?;
            validate_profile(&store, policy.profile(), &keys)?;
            policy.abandon(&operation, now(), evidence.as_ref())?;
            budget.check().map_err(|e| e.to_string())?;
            save(&store, &policy)?;
        }
        // A partly written membership of the abandoned operation (accepted, written, then
        // removed before the install finished) goes too, on its own verified chain.
        let durable = {
            let _lock = store.lock_until(budget)?;
            trusted(&store)?
        };
        if let (Some(chain), Some(keys)) = (durable, store.load_keys()?) {
            if !super::ring::is_daemon_member(&chain, &keys) {
                daemon.ring.set_aside(
                    budget,
                    Some(&chain),
                    idle_for_set_aside,
                    retire_for_set_aside,
                )?;
            }
        }
        return Ok(CompanionResponse::Left);
    }
    if let CompanionRequest::InstallStandaloneAccepted { operation, rosters } = request {
        let handoff = || -> Result<CompanionResponse, String> {
            daemon
                .ring
                .join_accepted_standalone(&rosters, &operation, budget)?;
            if let Some(hook) = &daemon.cfg.test_hook {
                (hook.0)(
                    uuid::Uuid::nil(),
                    super::TestPoint::StandaloneHandoffInstalled,
                );
            }
            let accepted = RosterChain::from_tokens(&rosters).map_err(|e| e.to_string())?;
            super::adoption::finalize_standalone_install(
                &daemon.ring,
                &operation,
                &accepted,
                budget,
            )?;
            Ok(CompanionResponse::Installed {
                hash: accepted.head().hash(),
            })
        };
        let result = handoff();
        if let Some(hook) = &daemon.cfg.test_hook {
            (hook.0)(
                uuid::Uuid::nil(),
                super::TestPoint::StandaloneHandoffEnded {
                    installed: result.is_ok(),
                },
            );
        }
        return result;
    }
    if let CompanionRequest::InstallAccepted { operation, rosters } = request {
        let accepted = RosterChain::from_tokens(&rosters).map_err(|e| e.to_string())?;
        {
            let _lock = store.lock_until(budget)?;
            let mut policy = load(&store)?.ok_or("companion is not registered")?;
            let keys = store.load_keys()?.ok_or("retained Daemon keys missing")?;
            validate_profile(&store, policy.profile(), &keys)?;
            policy.accept_chain(&operation, &accepted, trusted(&store)?.as_ref())?;
            // Publication/acceptance is not a durable installation receipt.
            budget.check().map_err(|e| e.to_string())?;
            save(&store, &policy)?;
        }
        daemon
            .ring
            .join_accepted_companion(&rosters, &operation, budget)?;
        let _lock = store.lock_until(budget)?;
        let durable = trusted(&store)?.ok_or("accepted membership was not durably installed")?;
        let mut policy = load(&store)?.ok_or("registration disappeared")?;
        policy.installed(&operation, &durable)?;
        budget.check().map_err(|e| e.to_string())?;
        save(&store, &policy)?;
        return Ok(CompanionResponse::Installed {
            hash: durable.head().hash(),
        });
    }
    let _lock = store.lock_until(budget)?;
    let keys = store
        .load_keys()?
        .ok_or("request counterpart Descriptor before registration")?;
    let mut policy = load(&store)?;
    let policy = policy.as_mut().ok_or("companion is not registered")?;
    validate_profile(&store, policy.profile(), &keys)?;
    budget.check().map_err(|e| e.to_string())?;
    let response = match request {
        CompanionRequest::Start { intent } => {
            super::standalone_journal::refuse_unresolved_standalone(&store)?;
            // A standalone member may start a Join as a Computer: the approver removes its
            // standalone unit in the same approval (checked at Prepare). Any other retained
            // membership refuses.
            if let Some(chain) = trusted(&store)? {
                let standalone = chain
                    .head()
                    .roster()
                    .membership
                    .unit_for(&keys.sign_key())
                    .cloned()
                    .is_some_and(|u| {
                        u.kind == ottiri_protocol::ring::membership::EnrollmentKind::Daemon
                    });
                if !standalone {
                    return Err("already_member: this Host is already in a Ring".into());
                }
            }
            let operation = intent.operation.clone();
            policy.start(intent, now())?;
            CompanionResponse::Status {
                phase: policy.phase(&operation)?,
                operation,
            }
        }
        CompanionRequest::Status { operation } => {
            return Ok(CompanionResponse::Status {
                phase: policy.phase(&operation)?,
                operation,
            })
        }
        CompanionRequest::Cancel { operation } => {
            policy.cancel(&operation)?;
            CompanionResponse::Status {
                phase: policy.phase(&operation)?,
                operation,
            }
        }
        CompanionRequest::Prepare { proposal } => {
            let operation = proposal.operation.clone();
            super::ring::refuse_url(&proposal.proposal.relay_url)?;
            policy.prepare(*proposal, trusted(&store)?.as_ref(), now())?;
            CompanionResponse::Status {
                phase: policy.phase(&operation)?,
                operation,
            }
        }
        CompanionRequest::Possession {
            operation,
            handshake_hash,
        } => CompanionResponse::Possession {
            signature: policy.possession(
                &keys,
                &operation,
                ottiri_protocol::ring::b64::decode_array::<32>(&handshake_hash)
                    .map_err(|e| e.to_string())?,
                now(),
            )?,
        },
        CompanionRequest::Consent {
            operation,
            desktop_proof,
        } => CompanionResponse::Consent {
            proof: policy.consent(&keys, &operation, &desktop_proof, now())?,
        },
        _ => return Err("invalid counterpart operation".into()),
    };
    // No proof is returned to the socket unless the matching obligation is durable.
    budget.check().map_err(|e| e.to_string())?;
    save(&store, policy)?;
    Ok(response)
}
pub(super) fn serve(daemon: Weak<Daemon>) -> std::io::Result<ottiri_core::local_ipc::Server> {
    let live = daemon
        .upgrade()
        .ok_or_else(|| std::io::Error::other("Daemon disappeared"))?;
    let store = Store::new(live.cfg.paths.ring_dir.clone());
    store.ensure_dir()?;
    let directory = ottiri_core::local_ipc::canonical_store(&store.dir)?;
    ottiri_core::local_ipc::private_dir(&directory)?;
    // An interrupted identity reset is finished before the endpoint can hand out keys.
    super::ring::complete_pending_reset(&store).map_err(std::io::Error::other)?;
    let path = ottiri_core::local_ipc::companion_endpoint(&directory)?;
    ottiri_core::local_ipc::check_path(&path)?;
    drop(live);
    ottiri_core::local_ipc::serve(path, move |request, budget| {
        daemon
            .upgrade()
            .ok_or_else(|| "Daemon stopped; registration retained".to_string())
            .and_then(|daemon| dispatch(&daemon, request, &budget))
            .unwrap_or_else(|message| CompanionResponse::Error { message })
    })
}

/// Read-only classification for the actual CLI. Unreadable association is an error,
/// never standalone permission.
/// Used only by the `ottirid pair` command.
pub(crate) fn registered_desktop(
    store: &Store,
    budget: &ottiri_core::local_ipc::RequestBudget,
) -> Result<String, String> {
    let _lock = store.lock_until(budget)?;
    budget.check().map_err(|e| e.to_string())?;
    let policy = load(store)?.ok_or("registered Computer association is unreadable")?;
    let keys = store.load_keys()?.ok_or("registered Daemon keys missing")?;
    validate_profile(store, policy.profile(), &keys)?;
    budget.check().map_err(|e| e.to_string())?;
    Ok(policy.profile().desktop_store.clone())
}
